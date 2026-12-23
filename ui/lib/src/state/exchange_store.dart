import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:crypto/crypto.dart';
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:path_provider/path_provider.dart';

import '../common/secret_clipboard.dart';
import '../ffi/android_clipboard.dart';
import '../ffi/desktop_api.dart';
import '../ffi/mac_pasteboard.dart';
import '../ffi/openssh.dart';
import 'sharing_prefs.dart';

typedef SharedEntry = Map<String, dynamic>;

/// The files, messages, clipboard text and SSH one share carries, from this
/// device's side: what it offers as the [host], or what it joined.
///
/// A reconnect cannot move an automatic clipboard update to a different
/// exchange. Text is passed through unchanged, including whitespace.
class ExchangeStore extends ChangeNotifier {
  /// With [prefs] the clipboard follows the owner's choice by itself;
  /// without, only [setClipboard] starts it. [idle] says no viewer is
  /// there, so the exchange is read less often and copies stay here.
  ExchangeStore(
    this._api, {
    required this.host,
    this.android,
    this.prefs,
    this.idle,
  });
  final DesktopApiClient _api;
  final bool host;
  final AndroidClipboard? android;
  final SharingPrefs? prefs;
  final bool Function()? idle;
  late final List<ExchangeStore> others;
  String? _computer;
  String? computerName;

  /// Switch the agent panel explicitly. A delayed file picker or poll
  /// must never publish into the new selection.
  void selectComputer(String id, String name) {
    if (id != _computer) {
      reset();
      _computer = id;
    }
    computerName = name;
    _emit();
  }

  SharedEntry? _snapshot;
  String? get session => _snapshot?['session'] as String?;
  bool get active => session != null;
  bool get ssh => _snapshot?['ssh'] == true;
  List<SharedEntry> get files => _list('files');
  List<SharedEntry> get messages => _list('messages');
  SharedEntry? get clipboard => _snapshot?['clipboard'] as SharedEntry?;
  List<SharedEntry> _list(String key) =>
      (_snapshot?[key] as List? ?? const []).cast<SharedEntry>();

  /// Messages and files as they came, oldest first. The exchange orders
  /// each by itself; between them the order is this device's own.
  List<SharedEntry> timeline = const [];
  final _arrived = <Object, int>{};
  bool automatic = false;
  bool busy = false;
  bool choosingFile = false;
  bool open = false;
  int unread = 0;
  String? error;

  /// A controller's own login for the SSH command, for as long as it
  /// stays with this share.
  String? sshLogin;

  /// Whether this computer's SSH service answers; null until asked.
  bool? sshListening;
  SharedEntry? _sshMapping;
  SharedEntry? get sshMapping => _sshMapping;
  String? _transfer;
  String? transferName;
  double? progress;
  bool get transferring => _transfer != null;
  Timer? _timer, _joining;
  int? _pollingEpoch;

  /// The clipboard could not be read: left alone until asked for again.
  bool _clipboardHeld = false;
  int? _copies;
  bool _enabling = false;

  /// What the open exchange was asked to offer of SSH and the clipboard.
  bool _offersSsh = false, _offersClipboard = false;
  bool offers({required bool ssh, required bool clipboard}) =>
      _offersSsh == ssh && _offersClipboard == clipboard;

  /// The owner of the joined device takes clipboard text from this one.
  /// Unknown, and so false, with a host too old to say.
  bool _taken = false;
  bool _disposed = false;
  int _epoch = 0;
  int _clipGeneration = 0;
  int _remoteSeq = 0;
  String? _localDigest;
  int _lastMessage = 0;
  int _lastFiles = 0;
  bool get _mobile => android != null || Platform.isIOS;
  bool get _foreground =>
      !_mobile ||
      WidgetsBinding.instance.lifecycleState == AppLifecycleState.resumed;
  bool get _canReceive => _foreground || (automatic && android != null);

  void _emit() {
    if (!_disposed) notifyListeners();
  }

  Future<SharedEntry> _request(String action, SharedEntry arguments) =>
      _api.exchangeCall(action, {
        ...arguments,
        if (action != 'progress' && action != 'cancel') 'computer': ?_computer,
      });

  void _apply(SharedEntry snapshot) {
    final initial = !active;
    _snapshot = snapshot;
    if (initial) error = null;
    final newest = messages.lastOrNull?['seq'] as int? ?? 0;
    if (!initial && !open) {
      unread += messages.where((m) => (m['seq'] as int) > _lastMessage).length;
      if (files.length > _lastFiles) unread += files.length - _lastFiles;
    }
    _lastMessage = newest;
    _lastFiles = files.length;
    final entries = {
      for (final file in files) file['id'] as Object: file,
      for (final message in messages) message['seq'] as Object: message,
    };
    _arrived.removeWhere((key, _) => !entries.containsKey(key));
    var next = _arrived.values.fold(0, (last, at) => at > last ? at : last);
    for (final key in entries.keys) {
      _arrived[key] ??= ++next;
    }
    timeline = [
      for (final MapEntry(:key)
          in _arrived.entries.toList()
            ..sort((a, b) => a.value.compareTo(b.value)))
        entries[key]!,
    ];
    if (_timer == null) _schedule();
    _emit();
  }

  static const _pace = Duration(seconds: 1), _idlePace = Duration(seconds: 5);

  /// One read after another, slower while nobody is there to answer.
  void _schedule() {
    final quiet = !open && !transferring && (idle?.call() ?? false);
    _timer = Timer(quiet ? _idlePace : _pace, () async {
      final timer = _timer;
      await refresh();
      if (active && identical(timer, _timer)) _schedule();
    });
  }

  /// The next read comes at the full pace again.
  void _hurry() {
    if (_timer == null) return;
    _timer?.cancel();
    _schedule();
  }

  Future<void> enter() async {
    open = true;
    unread = 0;
    _hurry();
    _emit();
    await refresh(initial: true);
  }

  void leave() {
    open = false;
    unread = 0;
    _emit();
  }

  /// The login controllers are told of this computer.
  String get offeredLogin => prefs?.sshLogin ?? OpenSsh.currentLogin ?? '';

  /// Opens the exchange beside the share, or changes what the open one
  /// offers of [ssh] and takes of the others' [clipboard]. Whether it did;
  /// [error] says why not.
  Future<bool> enable({required bool ssh, required bool clipboard}) async {
    if (_disposed || _enabling) return active;
    _enabling = true;
    final epoch = _epoch;
    try {
      final dir = await getTemporaryDirectory();
      if (_disposed || epoch != _epoch) return false;
      final login = offeredLogin;
      final result = await _request('enable', {
        'directory': dir.path,
        'ssh': ssh,
        'clipboard': clipboard,
        if (ssh && login.isNotEmpty) 'login': login,
      });
      final snapshot = result['snapshot'] as SharedEntry?;
      if (_disposed || epoch != _epoch || snapshot == null) return false;
      _offersSsh = ssh;
      _offersClipboard = clipboard;
      _apply(snapshot);
      return true;
    } catch (e) {
      if (!_disposed && epoch == _epoch) {
        error = e.toString();
        _emit();
      }
      return false;
    } finally {
      _enabling = false;
    }
  }

  bool get enabling => _enabling;

  /// Closes the exchange; the screen stays shared.
  Future<void> disable() async {
    final id = session;
    if (id == null) return;
    reset();
    await _request('disable', {'session': id});
  }

  /// Joins what the controlled device shares, quietly: one that shares
  /// nothing, or is too old to, is no failure of the session. Its owner may
  /// open the share at any time, which nothing announces: it is asked again
  /// until [reset], soon at first and then now and then.
  void join([int attempt = 0]) {
    const again = [
      Duration(seconds: 3),
      Duration(seconds: 10),
      Duration(seconds: 30),
    ];
    final epoch = _epoch;
    unawaited(
      refresh(initial: true, quiet: true).then((_) {
        if (_disposed || epoch != _epoch || active) return;
        _joining = Timer(
          again[attempt.clamp(0, again.length - 1)],
          () => join(attempt + 1),
        );
      }),
    );
  }

  void reset() {
    _epoch++;
    _timer?.cancel();
    _timer = null;
    _joining?.cancel();
    _joining = null;
    _snapshot = null;
    timeline = const [];
    _arrived.clear();
    error = null;
    sshLogin = null;
    _sshMapping = null;
    _clipboardHeld = false;
    _taken = false;
    busy = false;
    choosingFile = false;
    unread = 0;
    if (transferring) unawaited(cancel());
    _transfer = null;
    transferName = null;
    progress = null;
    stopAuto();
  }

  Future<void> refresh({bool initial = false, bool quiet = false}) async {
    if (_disposed ||
        _pollingEpoch == _epoch ||
        !initial && !active ||
        !_canReceive) {
      return;
    }
    _pollingEpoch = _epoch;
    final epoch = _epoch;
    try {
      final shown = _sshMapping;
      final result = await _request('snapshot', {
        'host': host,
        'session': ?session,
        'since': ?_snapshot?['revision'],
        if (shown != null)
          'ssh': {'port': shown['port'], 'login': shown['login']},
      });
      if (epoch != _epoch) return;
      // A poll started before a manual port change cannot undo it.
      if (result.containsKey('ssh') && identical(shown, _sshMapping)) {
        _sshMapping = result['ssh'] as SharedEntry?;
        _emit();
      }
      final update = result['snapshot'] as SharedEntry?;
      if (update != null) _apply(update);
      final taken = result['takes_clipboard'] == true;
      // The owner stopped taking it: nothing copied from here on is sent.
      if (_taken && !taken && automatic) stopAuto();
      _taken = taken;
      if (transferring) {
        final token = _transfer;
        final p = await _request('progress', {'transfer': token});
        if (epoch != _epoch || _transfer != token) return;
        final total = p['total'] as int? ?? 0;
        progress = total > 0 ? (p['done'] as int) / total : null;
        _emit();
      }
      if (active && !busy && _canReceive) {
        final generation = _clipGeneration;
        try {
          if (automatic) {
            await _sync();
          } else if (_mayFollowClipboard) {
            await startAuto();
          }
        } catch (e) {
          // A local clipboard failure must not cancel a file transfer or
          // close the conversation. Leave manual sharing available.
          if (epoch == _epoch) {
            _clipboardHeld = true;
            error = e.toString();
            if (generation == _clipGeneration) stopAuto();
            _emit();
          }
        }
      }
    } catch (e) {
      if (epoch != _epoch) return;
      // An initial host lookup normally finds no room.
      if (quiet || (initial && host && !active)) return;
      final joined = active && !host && prefs != null;
      reset();
      error = e.toString();
      _emit();
      if (joined) join();
    } finally {
      if (_pollingEpoch == epoch) _pollingEpoch = null;
    }
  }

  Future<void> run(Future<void> Function() action, {bool file = false}) async {
    if (_disposed || (file ? choosingFile : busy)) return;
    error = null;
    if (file) {
      choosingFile = true;
    } else {
      busy = true;
    }
    _emit();
    final epoch = _epoch;
    try {
      await action();
      if (epoch == _epoch && active) await refresh();
    } catch (e) {
      if (epoch == _epoch) error = e.toString();
    } finally {
      if (epoch == _epoch) {
        if (file) {
          choosingFile = false;
        } else {
          busy = false;
        }
        _emit();
      }
    }
  }

  Future<void> message(String text) async {
    if (!active || text.trim().isEmpty) return;
    await _request('publish', {
      'host': host,
      'session': session,
      'clipboard': false,
      'text': text,
    });
  }

  Future<void> _publish(String text, String id) async {
    final generation = _clipGeneration;
    final data = await _request('publish', {
      'host': host,
      'session': id,
      'clipboard': true,
      'text': text,
    });
    if (session == id && generation == _clipGeneration) {
      _remoteSeq = data['seq'] as int;
      _localDigest = _digest(text);
    }
  }

  String _digest(String text) => sha256.convert(utf8.encode(text)).toString();
  Future<String?> _local() async =>
      (await Clipboard.getData(Clipboard.kTextPlain))?.text;

  /// The clipboard's text when something was copied since [_copies], and
  /// the count that goes with it, to be kept once the text was dealt with.
  Future<(int?, String?)> _copied() async {
    final copies = await MacPasteboard.changeCount();
    if (copies != null && copies == _copies) return (copies, null);
    return (copies, await _local());
  }

  bool get _wantsClipboard => switch (prefs) {
    final prefs? => host ? prefs.clipboard : prefs.clipboardOut,
    null => false,
  };

  /// The owner's choice may start it now; towards a device this one
  /// controls, only once that one's owner takes the text, which everyone who
  /// joined there can read. A device this one controls takes over from its
  /// own share, never the other way round, and neither takes over from an
  /// exchange its owner chose by hand.
  bool get _mayFollowClipboard =>
      _wantsClipboard &&
      (host || _taken) &&
      !_clipboardHeld &&
      _foreground &&
      others.every((o) => !o.automatic || (o.host && !host));

  /// The choice changed: stop at once, or start with the next read.
  void followPrefs() {
    _clipboardHeld = false;
    if (automatic && !_wantsClipboard) stopAuto();
  }

  /// Turns synchronization on or off, for good where it is remembered.
  Future<void> setClipboard(bool on) async {
    _clipboardHeld = false;
    await (host ? prefs?.set(clipboard: on) : prefs?.set(clipboardOut: on));
    on ? await startAuto() : stopAuto();
  }

  Future<void> sendClipboard() async {
    final id = session;
    if (id == null || !_foreground) return;
    final text = await _local();
    if (text != null && id == session && _foreground) await _publish(text, id);
  }

  Future<void> clearClipboard() async {
    final id = session;
    if (id == null) return;
    final baseline = _localDigest;
    await _publish('', id);
    if (session == id) _localDigest = baseline;
  }

  Future<void> copyClipboard() async {
    final value = clipboard;
    if (value == null || !_canReceive) return;
    final text = value['text'] as String;
    final generation = _clipGeneration;
    final phone = android;
    if (automatic && phone != null) {
      await phone.write(text);
    } else {
      await Clipboard.setData(ClipboardData(text: text));
    }
    if (generation == _clipGeneration) {
      _remoteSeq = value['seq'] as int;
      _localDigest = _digest(text);
    }
  }

  void stopAuto() {
    _clipGeneration++;
    if (automatic) android?.unbind();
    automatic = false;
    _localDigest = null;
    _remoteSeq = 0;
    _emit();
  }

  Future<void> startAuto() async {
    final id = session;
    if (id == null || !_foreground || automatic) return;
    final generation = ++_clipGeneration;
    _copies = null;
    final (copies, text) = await _copied();
    if (_disposed || generation != _clipGeneration || !_foreground) return;
    _copies = copies;
    for (final other in others) {
      other.stopAuto();
    }
    _localDigest = text == null ? null : _digest(text);
    _remoteSeq = clipboard?['seq'] as int? ?? 0;
    automatic = true;
    _emit();
    try {
      await android?.bind(
        host: host,
        send: (text) async {
          if (!automatic || generation != _clipGeneration || id != session) {
            return false;
          }
          var sent = false;
          await run(() async {
            await _publish(text, id);
            sent = true;
          });
          return sent;
        },
      );
    } catch (_) {
      if (generation == _clipGeneration) stopAuto();
      rethrow;
    }
  }

  Future<void> _sync() async {
    final generation = _clipGeneration;
    final id = session;
    // In the background Android may receive a new value but cannot
    // read the system clipboard. A user can send it from the system UI.
    final (copies, text) = _foreground ? await _copied() : (_copies, null);
    if (_disposed ||
        id == null ||
        !automatic ||
        busy ||
        generation != _clipGeneration ||
        id != session ||
        !_canReceive) {
      return;
    }
    _copies = copies;
    if (text != null && _foreground && _digest(text) != _localDigest) {
      // With nobody there a copy goes nowhere: kept for whoever joins
      // later, it could be a password long cleared from the clipboard.
      // An invitation or a token copied in this app stays here as well.
      if ((idle?.call() ?? false) || SecretClipboard.holds(text)) {
        _localDigest = _digest(text);
      } else {
        await _publish(text, id);
      }
    } else if ((clipboard?['seq'] as int? ?? 0) > _remoteSeq) {
      await copyClipboard();
    }
  }

  Future<void> cancel() async {
    final transfer = _transfer;
    if (transfer != null) {
      try {
        await _request('cancel', {'transfer': transfer});
      } catch (_) {
        /* The original call reports its result. */
      }
    }
  }

  Future<bool> transfer({
    required String path,
    required String displayName,
    String? id,
  }) async {
    if (!active || transferring) return false;
    final token =
        '${identityHashCode(this)}-${DateTime.now().microsecondsSinceEpoch}';
    _transfer = token;
    transferName = displayName;
    progress = null;
    _hurry();
    _emit();
    try {
      final result = await _request('transfer', {
        'session': session,
        'host': host,
        'transfer': token,
        'path': path,
        if (id == null) 'name': displayName else 'id': id,
      });
      return _transfer == token && result['file'] != null;
    } finally {
      if (_transfer == token) {
        _transfer = null;
        transferName = null;
        progress = null;
        _emit();
      }
    }
  }

  /// Asks whether this computer's own SSH service answers, and tells
  /// controllers [login] from now on when given.
  Future<void> checkSsh({String? login}) async {
    if (!host || _mobile) return;
    final epoch = _epoch;
    if (login != null) await prefs?.setSshLogin(login);
    final result = await _request('ssh_host', {
      if (ssh) 'session': ?session,
      if (ssh) 'login': ?login,
    });
    if (_disposed || epoch != _epoch) return;
    sshListening = result['listening'] == true;
    _emit();
  }

  /// The peer owns the listener. Closing this panel does not release it.
  Future<SharedEntry?> connectSsh({String? login, int? localPort}) async {
    final id = session;
    final epoch = _epoch;
    if (host || id == null || !ssh) return null;
    final reply = await _request('ssh', {
      'session': id,
      'login': ?login,
      'local_port': ?localPort,
    });
    if (_disposed || epoch != _epoch || session != id) return null;
    _sshMapping = reply['listening'] == false ? null : reply;
    if (_sshMapping != null) sshLogin = login;
    return reply;
  }

  @override
  void dispose() {
    _disposed = true;
    reset();
    super.dispose();
  }
}

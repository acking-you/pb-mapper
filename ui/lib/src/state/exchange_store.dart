import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:crypto/crypto.dart';
import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:path_provider/path_provider.dart';

import '../ffi/android_clipboard.dart';
import '../ffi/desktop_api.dart';

typedef SharedEntry = Map<String, dynamic>;

/// A reconnect cannot move an automatic clipboard update to a different
/// exchange. Text is passed through unchanged, including whitespace.
class ExchangeStore extends ChangeNotifier {
  ExchangeStore(this._api, {required this.host, this.android});
  final DesktopApiClient _api;
  final bool host;
  final AndroidClipboard? android;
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
  bool automatic = false;
  bool busy = false;
  bool choosingFile = false;
  bool open = false;
  int unread = 0;
  String? error;

  /// The host's optional suggestion, or a controller's local override.
  /// Neither survives a change of share or device.
  String? sshLogin;
  SharedEntry? _sshMapping;
  SharedEntry? get sshMapping => _sshMapping;
  String? _transfer;
  String? transferName;
  double? progress;
  bool get transferring => _transfer != null;
  Timer? _timer;
  int? _pollingEpoch;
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
    final newest = messages.lastOrNull?['seq'] as int? ?? 0;
    if (!initial && !open) {
      unread += messages.where((m) => (m['seq'] as int) > _lastMessage).length;
      if (files.length > _lastFiles) unread += files.length - _lastFiles;
    }
    _lastMessage = newest;
    _lastFiles = files.length;
    _timer ??= Timer.periodic(
      const Duration(seconds: 1),
      (_) => unawaited(refresh()),
    );
    _emit();
  }

  Future<void> enter() async {
    open = true;
    unread = 0;
    _emit();
    await refresh(initial: true);
  }

  void leave() {
    open = false;
    unread = 0;
    _emit();
  }

  Future<void> enable({required bool allowSsh}) async {
    final epoch = _epoch;
    final login = sshLogin;
    final dir = await getTemporaryDirectory();
    if (_disposed || epoch != _epoch) return;
    final result = await _request('enable', {
      'directory': dir.path,
      'ssh': allowSsh && !_mobile,
      if (allowSsh && !_mobile && (login?.isNotEmpty ?? false)) 'login': login,
    });
    if (epoch == _epoch) _apply(result['snapshot'] as SharedEntry);
  }

  Future<void> disable() async {
    final id = session;
    if (id == null) return;
    stopAuto();
    await _request('disable', {'session': id});
    if (session == id) reset();
  }

  void reset() {
    _epoch++;
    _timer?.cancel();
    _timer = null;
    _snapshot = null;
    error = null;
    sshLogin = null;
    _sshMapping = null;
    busy = false;
    choosingFile = false;
    unread = 0;
    if (transferring) unawaited(cancel());
    _transfer = null;
    transferName = null;
    progress = null;
    stopAuto();
  }

  Future<void> refresh({bool initial = false}) async {
    if (_disposed ||
        _pollingEpoch == _epoch ||
        !initial && !active ||
        !_canReceive) {
      return;
    }
    _pollingEpoch = _epoch;
    final epoch = _epoch;
    try {
      final shown = open ? _sshMapping : null;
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
      if (transferring) {
        final token = _transfer;
        final p = await _request('progress', {'transfer': token});
        if (epoch != _epoch || _transfer != token) return;
        final total = p['total'] as int? ?? 0;
        progress = total > 0 ? (p['done'] as int) / total : null;
        _emit();
      }
      if (automatic && active && !busy && _canReceive) {
        final generation = _clipGeneration;
        try {
          await _sync();
        } catch (e) {
          // A local clipboard failure must not cancel a file transfer or
          // close the conversation. Leave manual sharing available.
          if (epoch == _epoch && generation == _clipGeneration) {
            error = e.toString();
            stopAuto();
          }
        }
      }
    } catch (e) {
      if (epoch != _epoch) return;
      // An initial host lookup normally finds no room. Keep the account
      // choice and local SSH check made while that lookup was in flight.
      if (initial && host && !active) return;
      reset();
      error = e.toString();
      _emit();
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
    final text = await _local();
    if (_disposed || generation != _clipGeneration || !_foreground) return;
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
    final text = _foreground ? await _local() : null;
    if (_disposed ||
        id == null ||
        !automatic ||
        busy ||
        generation != _clipGeneration ||
        id != session ||
        !_canReceive) {
      return;
    }
    if (text != null && _foreground && _digest(text) != _localDigest) {
      await _publish(text, id);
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

  Future<SharedEntry?> checkSsh({String? login}) async {
    final epoch = _epoch;
    if (!host && (!active || !ssh)) return null;
    final id = session;
    final result = await _request(host ? 'ssh_host' : 'ssh_profile', {
      'session': ?id,
      'login': ?login,
    });
    if (_disposed || epoch != _epoch || session != id) return null;
    if (host && active) sshLogin = (result['login'] as String?) ?? '';
    return result;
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

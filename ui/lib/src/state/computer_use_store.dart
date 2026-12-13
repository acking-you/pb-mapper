import 'dart:async';
import 'dart:io' show Platform;

import 'package:flutter/foundation.dart';
import 'package:pb_mapper_ui/src/common/state_change.dart';
import 'package:pb_mapper_ui/src/ffi/desktop_api.dart';

/// What a control of the AI agents section waits on, for its spinner.
enum ComputerUseAction {
  host,
  shell,
  files,
  gateway,
  port,
  token,
  add,
  session,
}

/// Computer use, for the Remote desktop page's AI agents section: whether
/// agents may use this computer, the endpoint on this computer they connect
/// to, and the computers they can use.
///
/// Rust says when what it shows may have changed (the `computerUse` change
/// event), and so does this computer's desktop host, which the computer-use
/// host rides on (`desktopHost`, and the host view the page shows beside
/// it). While the page is on screen ([watch]) it is also read on a clock,
/// for whether agents are connected to each computer, which no event
/// announces. On Android agents may use the phone itself, through the app's
/// accessibility service, whether or not its screen is shared; on iOS there
/// is nothing for agents, and nothing is asked.
class ComputerUseStore extends ChangeNotifier {
  /// [unlockVault] runs before what agents were let use is restored: on
  /// Android it unlocks the vault whose key seals the phone's identity, so
  /// the phone's agent invitation stays the same across restarts.
  ComputerUseStore({
    required this.api,
    required Stream<StateChange> changes,
    required ValueListenable<DesktopHostView> hostView,
    this.interval = const Duration(seconds: 10),
    bool? platformSupported,
    Future<void> Function()? unlockVault,
  }) : _changes = changes,
       _hostView = hostView,
       _unlockVault = unlockVault,
       platformSupported = platformSupported ?? _platform();

  static bool _platform() =>
      !kIsWeb &&
      (Platform.isMacOS ||
          Platform.isWindows ||
          Platform.isLinux ||
          Platform.isAndroid);

  final ComputerUseApi api;
  final Stream<StateChange> _changes;
  final ValueListenable<DesktopHostView> _hostView;
  final Future<void> Function()? _unlockVault;

  /// How often the status is read while something shows it.
  final Duration interval;

  /// Whether this platform may do anything for agents: macOS, Windows,
  /// Linux and Android. Elsewhere Rust is never asked.
  final bool platformSupported;

  ComputerUseStatus _status = ComputerUseStatus.none;

  /// What Rust last said; [ComputerUseStatus.none] until it has.
  ComputerUseStatus get status => _status;
  ComputerUseHost get host => _status.host;
  ComputerUseGateway get gateway => _status.gateway;
  List<AgentComputer> get computers => _status.computers;

  final _busy = <Object, int>{};
  final _checks = <String, ComputerUseCheck>{};

  /// The viewer sessions whose computer was added here, by the key the page
  /// gave, each with the id Rust listed the computer under: their offer is
  /// done for as long as that computer stays listed. No id where it was
  /// listed already.
  final _sessionsAdded = <String, String?>{};

  /// The writes in flight, one queue for each thing they change, so a
  /// write takes what it does not change from what the write before it
  /// left rather than from what was shown when it was asked.
  final _lanes = <String, Future<void>>{};

  int _watchers = 0;
  Timer? _timer;
  ChangeSubscription? _subscription;
  Object? _hostKey;
  bool _started = false, _disposed = false, _reading = false, _again = false;

  /// Bumped whenever a change's answer is applied. A read that began before
  /// then speaks for a state that is gone, and is dropped.
  int _generation = 0;

  /// [action]'s control waits for Rust.
  bool isBusy(ComputerUseAction action) => _busy.containsKey(action);

  /// The computer [id] is being checked, or its picture taken.
  bool checking(String id) => _busy.containsKey(('check', id));
  bool previewing(String id) => _busy.containsKey(('preview', id));

  /// What the last check of the computer [id] found, while it is listed.
  ComputerUseCheck? lastCheck(String id) => _checks[id];

  /// The computer of the viewer session [session] was added, or was there
  /// already when asked.
  bool sessionAdded(String session) => _sessionsAdded.containsKey(session);

  /// Starts what the saved settings say, once, and follows Rust's changes.
  /// Safe to call more than once.
  Future<void> start() async {
    if (_started || _disposed) return;
    _started = true;
    if (!platformSupported) return;
    _subscription = ChangeSubscription.listen(_changes, {
      StateChangeKind.computerUse,
      StateChangeKind.desktopHost,
    }, (_) => unawaited(refresh()));
    _hostKey = _keyOf(_hostView.value);
    _hostView.addListener(_onHostView);
    try {
      await _unlockVault?.call();
    } catch (error) {
      // Restored under an identity of this run's, then.
      debugPrint('The vault did not unlock: $error');
    }
    if (_disposed) return;
    try {
      final restored = await api.computerUseRestore();
      if (_disposed) return;
      _generation++;
      _apply(restored);
      _notify();
    } catch (error) {
      if (_disposed) return;
      if (_isUnsupported(error)) {
        _unsupported();
        return;
      }
      debugPrint('Restoring computer use failed: $error');
      await refresh();
    }
  }

  /// Keep reading while something shows this; pair with [unwatch].
  void watch() {
    if (_watchers++ > 0 || !platformSupported) return;
    unawaited(refresh());
    _timer = Timer.periodic(interval, (_) => unawaited(refresh()));
  }

  void unwatch() {
    if (_watchers == 0 || --_watchers > 0) return;
    _timer?.cancel();
    _timer = null;
  }

  /// What the host view says of sharing changed: agents' use of this
  /// computer starts or stops with it.
  void _onHostView() {
    final key = _keyOf(_hostView.value);
    if (key == _hostKey) return;
    _hostKey = key;
    unawaited(refresh());
  }

  static Object _keyOf(DesktopHostView v) =>
      (v.sharing, v.controlAllowed, v.background, v.service);

  /// Read the status again. One read at a time; one asked for meanwhile
  /// runs after it.
  Future<void> refresh() async {
    if (_disposed || !platformSupported) return;
    if (_reading) {
      _again = true;
      return;
    }
    _reading = true;
    final generation = _generation;
    try {
      final read = await api.computerUseStatus();
      if (!_disposed && generation == _generation) _apply(read);
    } catch (error) {
      // Any other refusal leaves what was read last.
      if (!_disposed && generation == _generation && _isUnsupported(error)) {
        _unsupported();
      }
    } finally {
      _reading = false;
      _notify();
    }
    if (_again && !_disposed) {
      _again = false;
      await refresh();
    }
  }

  static bool _isUnsupported(Object error) =>
      error is DesktopCallException && error.code == 'UNSUPPORTED';

  void _unsupported() {
    _generation++;
    _apply(ComputerUseStatus.none);
    _notify();
  }

  void _apply(ComputerUseStatus next) {
    _status = next;
    _checks.removeWhere((id, _) => next.computer(id) == null);
    // A computer removed since is offered again while its session shows.
    _sessionsAdded.removeWhere(
      (_, id) => id != null && next.computer(id) == null,
    );
  }

  // --- Changes. Each throws a [DesktopCallException] for the caller to show,
  // and applies the status Rust answers.

  /// Whether agents may use this computer, and its commands and files: what
  /// is not given stays as it is.
  Future<void> setHost({bool? enabled, bool? shell, bool? files}) => _write(
    'host',
    enabled != null
        ? ComputerUseAction.host
        : shell != null
        ? ComputerUseAction.shell
        : ComputerUseAction.files,
    () {
      final host = _status.host;
      return api.computerUseSetHost(
        enabled: enabled ?? host.enabled,
        shell: shell ?? host.shell,
        files: files ?? host.files,
      );
    },
  );

  /// The endpoint on or off; [port], when given, is the one it listens on
  /// from now on.
  Future<void> setGateway({bool? enabled, int? port}) => _write(
    'gateway',
    enabled != null ? ComputerUseAction.gateway : ComputerUseAction.port,
    () => api.computerUseSetGateway(
      enabled: enabled ?? _status.gateway.enabled,
      port: port,
    ),
  );

  /// A new token: agents set up with the old one must be set up again.
  Future<void> resetToken() =>
      _write('gateway', ComputerUseAction.token, api.computerUseResetToken);

  Future<void> add(String invitation, {String? name}) => _write(
    'computers',
    ComputerUseAction.add,
    () => api.computerUseAdd(invitation, name: name),
  );

  /// Adds the computer the remote-desktop viewer shows now, the viewer
  /// session [session] as the page tells sessions apart.
  Future<void> addSession({required String session, String? name}) async {
    String? added;
    try {
      await _write('computers', ComputerUseAction.session, () async {
        final next = await api.computerUseAddSession(name: name);
        // Rust lists the added computers last, the new one after the rest:
        // read from its own answer, which no other read can have replaced.
        final last = next.computers.lastOrNull;
        if (last?.source == AgentComputerSource.added) added = last?.id;
        return next;
      });
      _sessionsAdded[session] = added;
    } on DesktopCallException catch (error) {
      // Listed already: there is nothing left to offer.
      if (error.code == 'ALREADY_EXISTS') _sessionsAdded[session] = null;
      rethrow;
    } finally {
      _notify();
    }
  }

  Future<void> remove(String id) {
    final key = ('remove', id);
    return _write('computers', key, () => api.computerUseRemove(id));
  }

  Future<void> rename(String id, String name) {
    final key = ('rename', id);
    return _write('computers', key, () => api.computerUseRename(id, name));
  }

  Future<void> legacyVideo(String id) async {
    await _write('computers', (
      'check',
      id,
    ), () => api.computerUseLegacyVideo(id));
    _checks.remove(id);
    if (!_disposed) notifyListeners();
  }

  /// Tries each way agents have to the computer [id], and keeps what it
  /// found for its row.
  Future<ComputerUseCheck> check(String id) =>
      _busyWhile(('check', id), () async {
        final found = await api.computerUseCheck(id);
        if (!_disposed && _status.computer(id) != null) _checks[id] = found;
        return found;
      });

  /// A screenshot of the computer [id], as an agent would get it.
  Future<ComputerUsePreview> preview(String id) {
    final key = ('preview', id);
    return _busyWhile(key, () => api.computerUsePreview(id, maxSize: 960));
  }

  Future<void> _write(
    String lane,
    Object action,
    Future<ComputerUseStatus> Function() call,
  ) => _busyWhile(action, () {
    final previous = _lanes[lane] ?? Future<void>.value();
    final write = previous.then((_) async {
      if (_disposed) return;
      try {
        final next = await call();
        if (_disposed) return;
        _generation++;
        _apply(next);
      } catch (_) {
        // Whatever the refusal left is read back.
        unawaited(refresh());
        rethrow;
      }
    });
    _lanes[lane] = write.then((_) {}, onError: (_) {});
    return write;
  });

  Future<T> _busyWhile<T>(Object key, Future<T> Function() run) async {
    _busy[key] = (_busy[key] ?? 0) + 1;
    _notify();
    try {
      return await run();
    } finally {
      final left = (_busy[key] ?? 1) - 1;
      if (left > 0) {
        _busy[key] = left;
      } else {
        _busy.remove(key);
      }
      _notify();
    }
  }

  void _notify() {
    if (!_disposed) notifyListeners();
  }

  @override
  void dispose() {
    _disposed = true;
    _timer?.cancel();
    _subscription?.cancel();
    _hostView.removeListener(_onHostView);
    super.dispose();
  }
}

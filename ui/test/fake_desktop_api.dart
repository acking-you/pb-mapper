import 'dart:async';
import 'dart:typed_data';

import 'package:pb_mapper_ui/src/ffi/desktop_api.dart';

import 'fake_computer_use.dart';

/// What a live viewer reports: streaming on a 1920×1080 display, with a
/// presented, fresh picture.
DesktopViewerStatus liveStatus({
  int generation = 1,
  String? reason,
  bool controlling = false,
  bool controlAllowed = true,
  bool fresh = true,
  DesktopStats stats = const DesktopStats(path: 'direct', codec: 'h264'),
  List<DesktopDisplay> displays = const [],
  List<String> capabilities = const [],
}) => DesktopViewerStatus(
  state: 'streaming',
  reason: reason,
  controlAllowed: controlAllowed,
  controlling: controlling,
  fresh: fresh,
  generation: generation,
  display: const DesktopDisplay(1, 'Display 1', 1920, 1080),
  codec: 'h264',
  videoWidth: 1920,
  videoHeight: 1080,
  presentedFrameId: 1,
  lastVideoAgeMs: 16,
  displays: displays,
  capabilities: capabilities,
  stats: stats,
);

/// What a viewer reports once its host closed the session for [reason].
DesktopViewerStatus stoppedStatus(String reason) =>
    DesktopViewerStatus(state: 'stopped', reason: reason, message: reason);

/// A scriptable desktop backend. Every call is logged in [calls] under its
/// FFI op name with the FFI's argument names; the host side keeps a small
/// consistent model (local host, background service, remembered trust), and
/// the viewer side returns whatever a test puts in [viewerStatusValue] and
/// [viewValue]. UI packages extend it by subclassing, never by editing it.
/// Computer use's ops answer from [FakeComputerUse.computerUse].
class FakeDesktopApi with FakeComputerUse implements DesktopApiClient {
  final List<(String op, Map<String, Object?> args)> calls = [];

  /// The exchange beside this device's own share, once opened, and what a
  /// viewed device shares; as Rust's snapshots.
  Map<String, dynamic>? hostExchange, viewerExchange;

  /// Whether this computer's SSH service answers.
  bool sshListening = false;

  /// An open exchange holding [messages] and [files], which its host may
  /// have offered SSH beside.
  static Map<String, dynamic> exchange({
    String session = 'share-1',
    bool ssh = false,
    List<Map<String, dynamic>> messages = const [],
    List<Map<String, dynamic>> files = const [],
  }) => {
    'session': session,
    'revision': 1,
    'messages': messages,
    'files': files,
    'clipboard': null,
    'ssh': ssh,
  };

  /// As Rust: the host's exchange is open until closed or until its share
  /// ends, and joining one that is not there is refused.
  @override
  Future<Map<String, dynamic>> exchangeCall(
    String action,
    Map<String, Object?> arguments,
  ) async {
    _log('exchange_$action', arguments);
    if (hostSnapshot.host?.controlAllowed != true) hostExchange = null;
    switch (action) {
      case 'enable':
        final open = hostExchange ??= exchange();
        open['ssh'] = arguments['ssh'];
        return {'snapshot': open};
      case 'disable':
        hostExchange = null;
      case 'snapshot':
        final open = arguments['host'] == true ? hostExchange : viewerExchange;
        if (open == null) {
          throw const DesktopCallException('NOT_FOUND', 'sharing is off');
        }
        return {'snapshot': open};
      case 'ssh_host':
        return {'listening': sshListening, 'login': arguments['login']};
      case 'ssh':
        final port = arguments['local_port'] ?? 52022;
        final login = arguments['login'] ?? 'alex';
        return {
          'host': '127.0.0.1',
          'port': port,
          'login': login,
          'command': 'ssh -p $port $login@127.0.0.1',
        };
    }
    return {};
  }

  /// What `capabilities` returns.
  DesktopCapabilities available = const DesktopCapabilities(
    host: true,
    displays: [DesktopDisplay(1, 'Display 1', 1920, 1080)],
  );

  /// What `host_status` returns.
  DesktopHostSnapshot hostSnapshot = const DesktopHostSnapshot();
  DesktopTrust trust = const DesktopTrust();

  /// What `viewer_status` and the view leaf return.
  DesktopViewerStatus? viewerStatusValue;
  DesktopView? viewValue;

  /// What `cursor_shape` resolves, by [DesktopView.cursorShape].
  final cursorShapes = <int, DesktopCursorShape>{};

  /// The codec a `connect` that offers a decoder reports; `h264` needs a
  /// texture factory.
  String codec = 'jpeg';

  /// What `decoders` answers.
  DesktopDecoders decodersValue = DesktopDecoders.h264Only;

  /// While set, `connect` waits for it. A `disconnect` meanwhile makes that
  /// connect fail as cancelled, as the FFI does.
  Completer<void>? connectGate;

  final _failures = <String, String>{};
  int _sources = 0, _epoch = 0;
  StreamController<DesktopJpegFrame>? _jpeg;
  int? _jpegSource;

  /// The next call of [op] throws `DesktopCallException(code)`.
  void failNext(String op, String code) => _failures[op] = code;

  /// Sends one encoded picture to the current JPEG consumer. Previews pass
  /// PNG bytes: they decode through the same path.
  void emitJpeg(
    Uint8List encoded, {
    required int generation,
    required int frameId,
  }) {
    final source = _jpegSource;
    if (source == null) return;
    _jpeg?.add(
      DesktopJpegFrame(
        consumer: source,
        generation: generation,
        frameId: frameId,
        bytes: encoded,
      ),
    );
  }

  /// The ops logged so far, in order.
  List<String> get ops => [for (final call in calls) call.$1];

  /// The arguments of every logged [op].
  List<Map<String, Object?>> argsOf(String op) => [
    for (final call in calls)
      if (call.$1 == op) call.$2,
  ];

  /// Every input event sent, flattened across batches.
  List<Map<String, Object?>> get inputs => [
    for (final args in argsOf('input'))
      for (final input in args['inputs']! as List)
        input as Map<String, Object?>,
  ];

  void _log(String op, [Map<String, Object?> args = const {}]) {
    calls.add((op, args));
    final code = _failures.remove(op);
    if (code != null) throw DesktopCallException(code, '$op failed: $code');
  }

  @override
  void logComputerUse(String op, [Map<String, Object?> args = const {}]) =>
      _log(op, args);

  @override
  DesktopHostSnapshot get computerUseDesktopHost => hostSnapshot;

  @override
  bool get computerUseViewerLive => viewerStatusValue != null;

  static const localInvitation = 'pbd1.fake-local-invitation';
  static const backgroundInvitation = 'pbd1.fake-background-invitation';

  /// The background service's invitation once it moved to the current relay.
  static const _movedInvitation = 'pbd1.fake-moved-invitation';

  // ---------------------------------------------------------------- host

  DesktopBackground get _background =>
      hostSnapshot.background ?? const DesktopBackground();

  /// As the FFI (`refuse_held_grant`): nothing is set up or resumed over a
  /// grant the service holds but this app cannot read.
  void _refuseHeld() {
    final b = _background;
    if (!b.held || !b.configured) return;
    throw DesktopCallException(
      available.helper?.updateRequired == true
          ? 'HELPER_OUTDATED'
          : 'HELPER_FOREIGN_APP',
      'the service holds a grant this app cannot read',
    );
  }

  void _set({
    DesktopHostStatus? Function()? host,
    DesktopBackground? Function()? background,
  }) => hostSnapshot = DesktopHostSnapshot(
    host: host == null ? hostSnapshot.host : host(),
    background: background == null ? hostSnapshot.background : background(),
  );

  DesktopBackground _backgroundWith({
    required bool enabled,
    required bool autoStart,
    DesktopHostStatus? host,
  }) {
    final b = _background;
    return DesktopBackground(
      configured: true,
      enabled: enabled,
      service: b.service,
      server: b.server,
      invitation: b.invitation,
      autoStart: autoStart,
      displayId: b.displayId,
      allowControl: b.allowControl,
      host: host,
      message: b.message,
      matchesRelay: b.matchesRelay,
    );
  }

  @override
  Future<DesktopCapabilities> capabilities() async {
    _log('capabilities');
    return available;
  }

  @override
  Future<bool> requestHostPermission(String permission) async {
    _log('host_request_permission', {'permission': permission});
    return false;
  }

  @override
  Future<DesktopHostSnapshot> hostStatus() async {
    _log('host_status');
    return hostSnapshot;
  }

  /// Nothing this fake does announces a change of the host by itself.
  @override
  Stream<void> get hostChanges => const Stream.empty();

  @override
  Future<DesktopHostEnable> enableHost(
    String service,
    int displayId, {
    required bool allowControl,
  }) async {
    _log('host_enable', {
      'service': service,
      'display_id': displayId,
      'allow_control': allowControl,
    });
    _refuseHeld();
    _configureBackground(service, displayId, allowControl, autoStart: true);
    return DesktopHostEnable(
      invitation: backgroundInvitation,
      background: hostSnapshot.background,
    );
  }

  /// The FFI stops a local host before the service takes over, and the
  /// remembered local grant is retired.
  void _configureBackground(
    String service,
    int displayId,
    bool allowControl, {
    required bool autoStart,
  }) {
    _set(
      host: () => null,
      background: () => DesktopBackground(
        configured: true,
        enabled: true,
        service: service,
        server: 'test',
        invitation: backgroundInvitation,
        autoStart: autoStart,
        displayId: displayId,
        allowControl: allowControl,
        host: DesktopHostStatus(controlAllowed: allowControl),
      ),
    );
    trust = DesktopTrust(supported: trust.supported);
  }

  @override
  Future<String> startHost({
    required String service,
    required int displayId,
    required bool allowControl,
    bool relayOnly = false,
    bool privileged = false,
    bool remember = false,
    bool autoStart = false,
    bool background = false,
    bool paired = false,
  }) async {
    _log('host_start', {
      'service': service,
      'display_id': displayId,
      'allow_control': allowControl,
      'relay_only': relayOnly,
      'privileged': privileged,
      'remember': remember,
      'auto_start': autoStart,
      'background': background,
      if (paired) 'paired': true,
    });
    if (background) {
      _configureBackground(
        service,
        displayId,
        allowControl,
        autoStart: autoStart,
      );
      return backgroundInvitation;
    }
    // As Rust: while the service holds a grant, stopped or not, this app
    // may not share the desktop itself.
    if (_background.configured) {
      throw const DesktopCallException(
        'INVALID_ARGUMENT',
        'this desktop belongs to the background service; enable it to reuse '
            'its invitation',
      );
    }
    paired = paired || (remember && trust.saved?.paired == true);
    _startLocal(service, displayId, allowControl, paired: paired);
    if (remember) {
      trust = DesktopTrust(
        supported: true,
        matchesRelay: true,
        saved: DesktopTrustedHost(
          relay: 'test',
          service: service,
          displayId: displayId,
          allowControl: allowControl,
          relayOnly: relayOnly,
          privileged: privileged,
          autoStart: autoStart,
          paired: paired,
          invitation: localInvitation,
        ),
      );
    }
    return localInvitation;
  }

  void _startLocal(
    String service,
    int displayId,
    bool allowControl, {
    bool paired = false,
  }) => _set(
    host: () => DesktopHostStatus(
      paired: paired,
      controlAllowed: allowControl,
      display: DesktopDisplay(displayId, 'Display $displayId', 1920, 1080),
      service: service,
      invitation: localInvitation,
    ),
  );

  @override
  Future<void> stopHost({bool onExit = false}) async {
    _log('host_stop', {'on_exit': onExit});
    if (_background.enabled && onExit) return;
    _set(host: () => null);
    if (_background.configured) {
      _set(background: () => _backgroundWith(enabled: false, autoStart: false));
    }
    if (trust.saved case final saved? when !onExit) {
      trust = DesktopTrust(
        supported: trust.supported,
        matchesRelay: trust.matchesRelay,
        saved: DesktopTrustedHost(
          relay: saved.relay,
          service: saved.service,
          displayId: saved.displayId,
          allowControl: saved.allowControl,
          relayOnly: saved.relayOnly,
          privileged: saved.privileged,
          background: saved.background,
          paired: saved.paired,
          invitation: saved.invitation,
        ),
      );
    }
  }

  @override
  Future<void> allowControl(bool allow) async {
    _log('host_permission', {'allow_control': allow});
    if (hostSnapshot.host case final host?) {
      _set(host: () => host.copyWith(controlAllowed: allow));
    } else if (_background.host case final host?) {
      _set(
        background: () => _backgroundWith(
          enabled: _background.enabled,
          autoStart: _background.autoStart,
          host: host.copyWith(controlAllowed: allow),
        ),
      );
    }
  }

  @override
  Future<bool> restoreHostDisplayMode() async {
    _log('host_restore_display_mode');
    return true;
  }

  @override
  Future<void> pairHost() async {}

  @override
  Future<DesktopGrant> issueInvitation(
    String role, {
    bool manager = false,
  }) async => throw const DesktopCallException('NOT_SHARED');

  DesktopOperators hostRoster = const DesktopOperators(
    limits: (total: 4, humans: 4, agents: 4),
    members: [],
  );

  @override
  Future<DesktopOperators> hostOperators({DesktopLimits? limits}) async {
    if (limits != null) {
      hostRoster = DesktopOperators(
        limits: limits,
        members: hostRoster.members,
        run: hostRoster.run,
      );
    }
    return hostRoster;
  }

  @override
  Future<String> revokeAgent(String run, int participant) async =>
      throw const DesktopCallException('NOT_SHARED');

  @override
  Future<DesktopControlReceipt> manageControl(
    DesktopTarget target,
    String action,
    int expected,
    int request,
  ) async => throw const DesktopCallException('ACCESS_DENIED');

  @override
  Future<void> endViewerSession() async {
    _log('host_end_session');
    if (hostSnapshot.host case final host?) {
      _set(host: () => host.copyWith(viewer: () => null));
    } else if (_background.host case final host?) {
      _set(
        background: () => _backgroundWith(
          enabled: _background.enabled,
          autoStart: _background.autoStart,
          host: host.copyWith(viewer: () => null),
        ),
      );
    }
  }

  @override
  Future<String> setHostDisplay(int displayId) async {
    _log('host_set_display', {'display_id': displayId});
    _refuseWhileBackground();
    final host = hostSnapshot.host;
    if (host == null) throw const DesktopCallException('IO', 'not shared');
    final invitation = '$localInvitation-$displayId';
    _set(
      host: () => host.copyWith(
        display: DesktopDisplay(displayId, 'Display $displayId', 1920, 1080),
        invitation: invitation,
      ),
    );
    return invitation;
  }

  @override
  Future<String> renameHostService(String service) async {
    _log('host_rename', {'service': service});
    _refuseWhileBackground();
    final host = hostSnapshot.host;
    if (host == null) throw const DesktopCallException('IO', 'not shared');
    final invitation = 'pbd1.$service';
    _set(
      host: () => host.copyWith(service: service, invitation: invitation),
    );
    return invitation;
  }

  void _refuseWhileBackground() {
    if (_background.configured) {
      throw const DesktopCallException(
        'INVALID_ARGUMENT',
        'stop the background host first',
      );
    }
  }

  @override
  Future<DesktopTrust> trustStatus() async {
    _log('trust_status');
    return trust;
  }

  @override
  Future<String?> restoreHost() async {
    _log('host_restore');
    final saved = trust.saved;
    if (saved == null) {
      throw const DesktopCallException('IO', 'nothing is remembered');
    }
    _startLocal(
      saved.service,
      saved.displayId,
      saved.allowControl,
      paired: saved.paired,
    );
    return localInvitation;
  }

  @override
  Future<void> revokeTrust() async {
    _log('trust_revoke');
    hostSnapshot = const DesktopHostSnapshot();
    trust = DesktopTrust(supported: trust.supported);
  }

  @override
  Future<bool> helperAction(String action) async {
    _log('helper_action', {'action': action});
    return false;
  }

  @override
  Future<DesktopBackground> backgroundStatus() async {
    _log('background_action', {'action': 'status'});
    return _background;
  }

  /// Resumes the service's host on the current relay, `test`, as the FFI
  /// configures it from the settings: from another relay only when asked,
  /// with a new invitation. A helper [available] says is not ready, or is
  /// another build, is installed first, and the app restarts into it.
  @override
  Future<DesktopHostEnable> resumeBackground({bool moveRelay = false}) async {
    _log('background_action', {'action': 'start', 'move_relay': moveRelay});
    _refuseHeld();
    final b = _background;
    if (!b.matchesRelay && !moveRelay) {
      throw const DesktopCallException('RELAY_CHANGED', 'on another relay');
    }
    if (available.helper case final helper?
        when helper.updateRequired ||
            helper.updateAvailable ||
            !helper.running ||
            !helper.authorized ||
            !helper.identityVerified) {
      return const DesktopHostEnable(restart: true);
    }
    _set(
      background: () => DesktopBackground(
        configured: true,
        enabled: true,
        service: b.service,
        server: 'test',
        invitation: b.matchesRelay ? b.invitation : _movedInvitation,
        autoStart: true,
        displayId: b.displayId,
        allowControl: b.allowControl,
        host: DesktopHostStatus(controlAllowed: b.allowControl),
      ),
    );
    return DesktopHostEnable(
      invitation: _background.invitation,
      background: _background,
    );
  }

  @override
  Future<DesktopInvitationInfo> inspectInvitation(String text) async {
    _log('inspect_invitation', {'invitation': text});
    final trimmed = text.trim();
    if (trimmed.startsWith('pbd1.')) {
      final segment = RegExp(r'^[a-z0-9-]*').stringMatch(trimmed.substring(5));
      final service = 'desktop:${segment ?? ''}';
      return DesktopInvitationInfo(
        service: service,
        name: service.substring('desktop:'.length),
        fingerprint: 'AB12-CD34-EF56-7890',
        format: DesktopInvitationFormat.pbd1,
      );
    }
    if (trimmed.startsWith('pbmt1_') || _setupJson(trimmed)) {
      throw const DesktopCallException(
        'SETUP_STRING',
        'this is a pb-mapper setup string, not a desktop invitation',
      );
    }
    throw const DesktopCallException(
      'INVALID_INVITATION',
      'not a desktop invitation',
    );
  }

  /// A base64 pb-mapper setup string is JSON: it starts with `{"` encoded.
  static bool _setupJson(String text) =>
      text.startsWith('eyJ') || text.startsWith('{');

  // -------------------------------------------------------------- viewer

  /// A scripted failure ([failNext]) comes after [connectGate], as the FFI's
  /// does after the network: a stage seen meanwhile stays visible.
  @override
  Future<DesktopSession> connect(
    String? invitation, {
    String? computerId,
    required bool relayOnly,
    required DesktopQuality quality,
    required double refreshHz,
    required DesktopDecoders decoders,
    DesktopResolution? resolution,
    required int maxFps,
  }) async {
    final epoch = _epoch;
    final h265 = decoders.h265 != null;
    calls.add((
      'connect',
      {
        if (invitation != null)
          'invitation': invitation
        else
          'computer_id': computerId,
        'relay_only': relayOnly,
        'quality': quality.name,
        'refresh_hz': refreshHz,
        // Offered, and the limits Rust would ask for with this offer.
        'h265': h265,
        'limits': decoders.limitsFor(resolution),
        'resolution': ?resolution?.wire,
        'max_fps': maxFps,
      },
    ));
    final failure = _failures.remove('connect');
    final gate = connectGate;
    if (gate != null) {
      connectGate = null;
      await gate.future;
    }
    if (epoch != _epoch) {
      throw const DesktopCallException('IO', 'connection cancelled');
    }
    if (failure != null) {
      throw DesktopCallException(failure, 'connect failed: $failure');
    }
    viewerStatusValue = DesktopViewerStatus(quality: quality);
    viewValue = null;
    return DesktopSession(
      videoSource: ++_sources,
      // As Rust's offer: JPEG wherever this device offers no decoder.
      codec: decoders.h264 == null && !h265 ? 'jpeg' : codec,
    );
  }

  @override
  Future<DesktopDecoders> decoders() async => decodersValue;

  @override
  Future<void> disconnect() async {
    _epoch++;
    _log('disconnect');
    viewerStatusValue = null;
    viewValue = null;
    _closeJpeg();
  }

  /// The source closes; its consumer may already have cancelled, and then
  /// the close never completes, so nothing waits for it.
  void _closeJpeg() {
    final jpeg = _jpeg;
    _jpeg = null;
    _jpegSource = null;
    unawaited(jpeg?.close());
  }

  @override
  DesktopViewerStatus? viewerStatus({DisplayMode? local}) {
    _log('viewer_status', {'local': ?local});
    return viewerStatusValue;
  }

  @override
  DesktopView? view() {
    _log('view');
    return viewValue;
  }

  @override
  void control(bool enabled) {
    _log('control', {'enabled': enabled});
    final status = viewerStatusValue;
    if (status == null) return;
    final controlling = enabled && status.controlAllowed;
    viewerStatusValue = status.copyWith(controlling: controlling);
    final view = viewValue;
    if (view != null) {
      viewValue = DesktopView(
        generation: view.generation,
        presentedFrameId: view.presentedFrameId,
        presentedAgeMs: view.presentedAgeMs,
        cursorSeq: view.cursorSeq,
        displayWidth: view.displayWidth,
        displayHeight: view.displayHeight,
        videoWidth: view.videoWidth,
        videoHeight: view.videoHeight,
        cursorX: view.cursorX,
        cursorY: view.cursorY,
        cursorShape: view.cursorShape,
        state: view.state,
        cursorVisible: view.cursorVisible,
        controlling: controlling,
        controlAllowed: view.controlAllowed,
        secureDesktop: view.secureDesktop,
        fresh: view.fresh,
        paused: view.paused,
      );
    }
  }

  @override
  void release() => _log('release');

  @override
  void input(int generation, List<Map<String, Object?>> inputs) =>
      _log('input', {'generation': generation, 'inputs': inputs});

  @override
  bool requestKeyframe() {
    _log('keyframe');
    return true;
  }

  /// Answers what Rust would ask for, as long as the status lists modes;
  /// the host's answer, a new status, is the test's to give.
  @override
  DisplayMode setDisplayMode(DisplayModeTarget target) {
    _log('display_mode', {'target': target.toJson()});
    final modes = viewerStatusValue?.modes;
    if (modes == null) {
      throw const DesktopCallException('DISPLAY_MODE_NOT_OFFERED');
    }
    return switch (target.toJson()) {
      {'fit_local': _} => modes.fitLocal ?? modes.current,
      {'size': {'width': final int w, 'height': final int h}} => DisplayMode(
        w,
        h,
      ),
      _ => modes.original,
    };
  }

  /// The host's answer, a new status, is the test's to give.
  @override
  void selectDisplay(int id) => _log('select_display', {'id': id});

  @override
  void setQuality(DesktopQuality quality) {
    _log('quality', {'preset': quality.name});
    viewerStatusValue = viewerStatusValue?.copyWith(quality: quality);
  }

  /// Refuses what Rust refuses: a rate that is not a positive number.
  @override
  void setDisplayRefresh(double hz) {
    _log('display_refresh', {'hz': hz});
    if (!hz.isFinite || hz <= 0) {
      throw const DesktopCallException('INVALID_ARGUMENT');
    }
  }

  @override
  void pause() {
    _log('pause');
    viewerStatusValue = viewerStatusValue?.copyWith(
      paused: true,
      controlling: false,
    );
  }

  @override
  void resume() {
    _log('resume');
    viewerStatusValue = viewerStatusValue?.copyWith(paused: false);
  }

  @override
  void unlock(String password) {
    _log('unlock', {'password': password});
    if (password.isEmpty) {
      throw const DesktopCallException('INVALID_ARGUMENT');
    }
    final status = viewerStatusValue;
    if (status == null) {
      throw const DesktopCallException('IO');
    }
    if (!status.capabilities.contains('unlock')) {
      throw const DesktopCallException('INVALID_ARGUMENT');
    }
    if (!status.controlAllowed) {
      throw const DesktopCallException('NOT_CONTROLLING');
    }
  }

  DesktopOperators? viewerRoster;

  @override
  DesktopOperators? operators(int generation, int seq) =>
      viewerRoster?.generation == generation && viewerRoster?.seq == seq
      ? viewerRoster
      : null;

  DesktopAgentActivity? activity;

  @override
  DesktopAgentActivity? agentActivity(int generation, int seq) =>
      activity?.generation == generation && activity?.seq == seq
      ? activity
      : null;

  @override
  DesktopCursorShape? cursorShape(int shape) {
    _log('cursor_shape', {'shape': shape});
    return cursorShapes[shape];
  }

  @override
  int instanceToken() => 1;

  @override
  Stream<DesktopJpegFrame> jpegFrames(int videoSource) {
    _log('jpeg_frames', {'source': videoSource});
    unawaited(_jpeg?.close());
    final jpeg = StreamController<DesktopJpegFrame>();
    _jpeg = jpeg;
    _jpegSource = videoSource;
    return jpeg.stream;
  }

  @override
  bool presentedJpeg(int consumer, int generation, int frameId) {
    _log('presented', {
      'consumer': consumer,
      'generation': generation,
      'frame_id': frameId,
    });
    return true;
  }
}

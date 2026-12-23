import 'dart:async';
import 'dart:io';
import 'dart:math' as math;
import 'dart:ui' as ui;

import 'package:flutter/foundation.dart';
import 'package:flutter/scheduler.dart';
import 'package:flutter/widgets.dart';

import '../common/permission_card.dart';
import '../ffi/android_clipboard.dart';
import '../ffi/desktop_api.dart';
import '../ffi/desktop_video.dart';
import '../ffi/display_refresh.dart';
import '../ffi/phone_channel.dart';
import 'desktop_input.dart';
import 'exchange_store.dart';
import 'sharing_prefs.dart';

export '../ffi/desktop_api.dart'
    show DesktopCallException, DesktopInvitationFormat, DesktopInvitationInfo;
export '../ffi/phone_channel.dart';
export 'desktop_input.dart';
export 'desktop_models.dart';

/// The most events one [DesktopStore.sendSequence] carries (`INPUT_BATCH_MAX`).
const kSequenceMax = 16;

const _backoffSeconds = [1, 2, 4, 8, 15];

/// A failed call as the views show it: the FFI's code, or `INTERNAL`.
DesktopFailure _failureOf(Object error) => error is DesktopCallException
    ? DesktopFailure(error.code, error.message)
    : DesktopFailure('INTERNAL', error.toString());

/// How long a run of failed attempts goes on before the session ends as
/// [DesktopEndReason.unreachable]: a host that is off or not sharing, a
/// hand-off (`restarting`) that never completes, a host that stays busy.
/// What comes back by itself does so well inside it: a host that lost the
/// relay tries to register again at least every 2 s, and a refused
/// registration after at most 80 s
/// (`PB_MAPPER_REGISTRATION_REJECT_BACKOFF_MAX`), so with one 15 s backoff
/// step and an attempt's setup budget it is found again in under two minutes.
const _retryWindow = Duration(minutes: 2);
const _protocolRetryLimit = 3;
const _noVideoReconnectMs = 5000;
const _statusVisible = Duration(milliseconds: 500);
const _statusHidden = Duration(seconds: 1);

/// The host read on a clock, while what it shows moves on its own (a
/// viewer's session) or comes with no event (the Windows service's host):
/// with the Remote page, and without it while sharing.
const _hostWithPage = Duration(seconds: 1);
const _hostWhileSharing = Duration(seconds: 2);

/// The host read on a clock otherwise, with the page or this app's own host
/// up: only a backstop. That host sends a change event when a viewer comes
/// or goes, and its watch keeps the last change, so none is lost while the
/// event path works; this bounds what a broken one would cost.
const _hostFallback = Duration(seconds: 30);

/// A change event whose read found the host held by a lifecycle call is read
/// again after this, until a read is not.
const _hostChangeBusyRetry = Duration(seconds: 1);

/// The capabilities while the Remote page shows a permission still missing
/// or no display, so a grant made beside a visible window, or a display
/// attached, shows within this. While the owner is actively granting a
/// permission (`_capabilityActive`), we check faster so the drag-and-switch
/// grant reflects almost immediately without restarting.
const _capabilityFallback = Duration(seconds: 10);
const _capabilityActive = Duration(milliseconds: 500);
const _permissionGrantWindow = Duration(seconds: 60);

/// The view leaf's read when no frame, no move and no moving peer pointer
/// reads it (see `DesktopStore._acceptView`).
const _viewTick = Duration(milliseconds: 16);
const _moveInterval = Duration(milliseconds: 4);
const _snapshotBound = Duration(milliseconds: 300);
const _controlRetry = Duration(seconds: 1);
const _statsInterval = Duration(seconds: 1);

/// The host's 1 s `STOP_WRITE_TIMEOUT`, plus a worker isolate's spawn.
const _shutdownBound = Duration(milliseconds: 1500);

/// How long a connect waits for the decoder probe (I4), which enumerates
/// in driver code and may never answer.
const _decoderProbeBound = Duration(seconds: 2);

/// Stop reasons that reconnect with backoff; `protocol` does too, a bounded
/// number of times in a row.
const _retryableStops = {
  'transport',
  'timeout',
  'capture_failed',
  'restarting',
};

/// How asking to share a phone's screen ended ([DesktopStore.sharePhone]).
enum PhoneShare {
  /// The screen is shared.
  shared,

  /// The owner declined in Android's dialog, or the phone cannot share:
  /// nothing started, and nothing failed.
  declined,

  /// The host did not start, or another host action was running; the host
  /// view's `error` says why where there was a failure.
  failed,
}

/// Held while its owner needs the store's timers; [dispose] gives it back.
final class DesktopDemandHandle {
  DesktopDemandHandle._(this._release);
  void Function()? _release;

  void dispose() {
    final release = _release;
    _release = null;
    release?.call();
  }
}

/// A notifier that tells its owner when it gains its first listener or loses
/// its last, so sampling runs only while something shows the value.
///
/// A widget that rebuilds around a fresh `Listenable.merge` takes its
/// listener out and puts it back in the same frame; that is not a loss, so
/// the last listener counts as gone only if none is back by the next
/// microtask.
class _SampledNotifier<T> extends ValueNotifier<T> {
  _SampledNotifier(super.value, this._listenersChanged);
  final void Function() _listenersChanged;
  bool _leaving = false;

  bool get listened => hasListeners;

  @override
  void addListener(VoidCallback listener) {
    final first = !hasListeners;
    super.addListener(listener);
    if (first) _listenersChanged();
  }

  @override
  void removeListener(VoidCallback listener) {
    super.removeListener(listener);
    if (hasListeners || _leaving) return;
    _leaving = true;
    scheduleMicrotask(() {
      _leaving = false;
      if (!hasListeners) _listenersChanged();
    });
  }
}

/// The remote cursor as this viewer knows it (D12): its own, which strokes,
/// taps and the mouse move, and which the cursor layer draws. The store
/// owns it for the session, not the viewer on screen, so a viewer opened
/// again after Back resumes it where the last one left it.
///
/// The host's reports never take it back on a timer. One is followed only
/// where it tells this viewer something its own cursor cannot know: the
/// first of a connection or a display, every one while viewing only, and
/// else a new report more than a pixel from this cursor — the remote user,
/// a program or a clamp moved it. The host never reports a position it
/// injected for this viewer, so a report already seen is old news, however
/// late a viewer comes to it; and while this viewer controls, Rust sets
/// aside a report the host sampled before taking this viewer's newest move,
/// which crossed that move on the way.
final class DesktopCursor extends ChangeNotifier {
  Offset _position = const Offset(0.5, 0.5);

  /// The arrow is drawn: the host showed its cursor, or this viewer moved
  /// it since the host last said it is hidden.
  bool _shown = false;

  /// The position is this viewer's last move, not a host report's.
  bool _local = false;

  /// The last host report seen, and the geometry epoch of the last one
  /// that was not hidden.
  Offset? _report;
  int? _reportEpoch;

  DesktopPointerShape? _shape;

  /// Where taps click and strokes start, normalised to the display.
  Offset get position => _position;

  /// Where the arrow is drawn; null while the host hides its cursor and
  /// this viewer has not moved it since.
  Offset? get shown => _shown ? _position : null;

  /// The cursor is where this viewer's own move put it, so under the
  /// local pointer while that hovers the picture: no host report moved it
  /// since.
  bool get followsLocal => _local;

  /// The host's pointer shape; null from a host that sends none (before
  /// 0.12), or before it named one, which is drawn as the generic arrow.
  DesktopPointerShape? get shape => _shape;

  /// A local move: the arrow shows here.
  void moveTo(Offset normalized) {
    if (normalized == _position && _shown && _local) return;
    _position = normalized;
    _shown = true;
    _local = true;
    notifyListeners();
  }

  void _setShape(DesktopPointerShape? shape) {
    if (identical(shape, _shape)) return;
    _shape = shape;
    notifyListeners();
  }

  /// [shape]'s bitmap was decoded.
  void _decoded(DesktopPointerShape shape) {
    if (identical(shape, _shape)) notifyListeners();
  }

  /// The host's cursor as the store last read it, null while hidden or
  /// unknown, read against [g]. True when what is drawn changed.
  bool _onReport(
    Offset? report,
    DesktopGeometry? g, {
    required bool controlling,
  }) {
    if (report == _report) return false;
    _report = report;
    if (report == null) {
      // Hidden, off the shared display, or not reported yet.
      if (!_shown) return false;
      _shown = false;
      notifyListeners();
      return true;
    }
    final first = g == null || g.epoch != _reportEpoch;
    _reportEpoch = g?.epoch;
    final follow = first || !controlling || _apart(report, g);
    if (!follow && _shown) return false;
    if (follow) {
      _position = report;
      _local = false;
    }
    _shown = true;
    notifyListeners();
    return true;
  }

  /// More than a display pixel from the pixel this cursor is sent as: the
  /// host reports whole pixels, and this cursor keeps the fraction.
  bool _apart(Offset report, DesktopGeometry? g) {
    if (g == null) return true;
    bool far(double reported, double local, int size) =>
        ((reported * size).round() - (local * size).floor()).abs() > 1;
    return far(report.dx, _position.dx, g.displayWidth) ||
        far(report.dy, _position.dy, g.displayHeight);
  }

  /// Another computer: nothing of the last one's cursor carries over.
  void _reset() {
    _position = const Offset(0.5, 0.5);
    _report = null;
    _reportEpoch = null;
    _local = false;
    if (!_shown) return;
    _shown = false;
    notifyListeners();
  }
}

/// One definition of the host's pointer shape, and its bitmap as an image
/// to paint once decoded.
final class DesktopPointerShape {
  DesktopPointerShape(this.definition);

  final DesktopCursorShape definition;

  /// Null until decoded: a painter draws the generic arrow meanwhile.
  ui.Image? get image => _image;
  ui.Image? _image;
}

/// Owns the desktop host and the viewer session, independently of
/// navigation. It is not a `ChangeNotifier`: each concern is its own
/// [ValueListenable], which changes only when its value does (D14). Nothing
/// polls while nothing needs it.
class DesktopStore {
  /// [now] dates the scheduled retry ([DesktopSessionView.retryAt]);
  /// [onRestartReady] is called once the helper's hand-off is ready and the
  /// app must restart into it. [displayRefresh] reads the window's display
  /// rate, this platform's by default. [phone] is the app's Android side,
  /// and [unlockVault] unlocks the remembered computers' vault, whose key
  /// seals a phone's identity, before the phone shares its screen.
  DesktopStore(
    this._api, {
    DesktopTextureFactory? textures,
    DateTime Function()? now,
    void Function()? onRestartReady,
    DisplayRefresh? displayRefresh,
    this.phone = const PhoneChannel(),
    Future<void> Function()? unlockVault,
    SharingPrefs? sharing,
  }) : sharing = sharing ?? SharingPrefs(persist: false),
       _textures = textures ?? createDesktopVideoTexture,
       _now = now ?? DateTime.now,
       _onRestartReady = onRestartReady,
       _unlockVault = unlockVault,
       _displayRefresh = displayRefresh ?? DisplayRefresh.platform() {
    final clipboard = Platform.isAndroid ? AndroidClipboard() : null;
    hostExchange = ExchangeStore(
      _api,
      host: true,
      android: clipboard,
      prefs: this.sharing,
      // An agent on its own invitation is no viewer: it waits a little, and
      // is sent nothing by itself.
      idle: () => _hostView.value.viewers.isEmpty,
    );
    viewerExchange = ExchangeStore(
      _api,
      host: false,
      android: clipboard,
      prefs: this.sharing,
    );
    agentExchange = ExchangeStore(_api, host: false, android: clipboard);
    hostExchange.others = [viewerExchange, agentExchange];
    viewerExchange.others = [hostExchange, agentExchange];
    agentExchange.others = [hostExchange, viewerExchange];
    this.sharing.addListener(_onSharingPrefs);
    _hostView.addListener(_followShare);
    // A host started again (another display, another name) ends its
    // exchange: the next one follows.
    hostExchange.addListener(_followShare);
    _session.addListener(_followSession);
    _geometry.addListener(_publishCursor);
    _hostChanges = _api.hostChanges.listen((_) => _onHostChanged());
  }

  final DesktopApiClient _api;

  /// What goes with this device's shared screen, as its owner chose.
  final SharingPrefs sharing;
  late final ExchangeStore hostExchange, viewerExchange, agentExchange;
  Timer? _exchangeRetry;
  int _exchangeFailures = 0;
  bool _viewerJoined = false;

  void _onSharingPrefs() {
    hostExchange.followPrefs();
    viewerExchange.followPrefs();
    _exchangeRetry?.cancel();
    _exchangeRetry = null;
    _exchangeFailures = 0;
    _followShare();
  }

  /// Keeps the host's exchange as the share and the owner's choice have it:
  /// open while this app shares the screen with control allowed, and
  /// offering SSH and taking the clipboard or not. The background service
  /// carries none.
  void _followShare() {
    if (_disposed) return;
    final v = _hostView.value;
    if (!v.sharing || !v.controlAllowed || v.background) {
      _exchangeRetry?.cancel();
      _exchangeRetry = null;
      _exchangeFailures = 0;
      if (hostExchange.active) hostExchange.reset();
      return;
    }
    if (!sharing.files) {
      if (hostExchange.active) {
        unawaited(hostExchange.disable().catchError((Object _) {}));
      }
      return;
    }
    if (hostExchange.enabling || _exchangeRetry != null) return;
    // A phone serves no SSH.
    final ssh = sharing.ssh && !v.phone;
    final clipboard = sharing.clipboard;
    if (hostExchange.active &&
        hostExchange.offers(ssh: ssh, clipboard: clipboard)) {
      return;
    }
    unawaited(_openExchange(ssh: ssh, clipboard: clipboard));
  }

  Future<void> _openExchange({
    required bool ssh,
    required bool clipboard,
  }) async {
    if (await hostExchange.enable(ssh: ssh, clipboard: clipboard)) {
      _exchangeFailures = 0;
      // What was chosen while it opened.
      _followShare();
      return;
    }
    if (_disposed || _exchangeRetry != null) return;
    final wait = Duration(seconds: 5 << _exchangeFailures.clamp(0, 4));
    _exchangeFailures++;
    _exchangeRetry = Timer(wait, () {
      _exchangeRetry = null;
      _followShare();
    });
  }

  /// A viewer that may control joins what the host shares, and leaves it
  /// with the session.
  void _followSession() {
    final v = _session.value;
    final may = v.connected && v.controlAllowed;
    if (may == _viewerJoined) return;
    _viewerJoined = may;
    may ? viewerExchange.join() : viewerExchange.reset();
  }

  final DesktopTextureFactory _textures;
  final DisplayRefresh _displayRefresh;
  final DateTime Function() _now;
  final void Function()? _onRestartReady;
  final Future<void> Function()? _unlockVault;

  /// The app's Android side: Android's consent to share the screen, and the
  /// settings a shared phone needs. Nothing answers it elsewhere.
  final PhoneChannel phone;

  bool _disposed = false;

  // ---------------------------------------------------------------- slices

  final _hostView = ValueNotifier(const DesktopHostView());
  final _session = ValueNotifier(const DesktopSessionView());
  final _geometry = ValueNotifier<DesktopGeometry?>(null);
  final _picture = ValueNotifier<DesktopPicture?>(null);
  final _jpegImage = ValueNotifier<ui.Image?>(null);
  late final _stats = _SampledNotifier(DesktopStats.none, _schedulePolling);
  late final _decoder = _SampledNotifier<DesktopDecoderStats?>(
    null,
    _schedulePolling,
  );
  final _quality = ValueNotifier(DesktopQuality.balanced);
  final _cursor = DesktopCursor();
  final _agent = ValueNotifier<DesktopAgentActivity?>(null);
  final _operators = ValueNotifier<DesktopOperators?>(null);
  final _peerCursors = ValueNotifier<List<PeerCursorPoint>>(const []);
  final _decoders = ValueNotifier<DesktopDecoders?>(null);

  ValueListenable<DesktopHostView> get hostView => _hostView;
  ValueListenable<DesktopSessionView> get session => _session;

  /// Generation, display and video size; never per frame.
  ValueListenable<DesktopGeometry?> get geometry => _geometry;

  /// The native texture, which survives reconnects, or the JPEG picture.
  ValueListenable<DesktopPicture?> get picture => _picture;

  /// The current picture on platforms without a native decoder.
  ValueListenable<ui.Image?> get jpegImage => _jpegImage;

  /// At most once a second, and only while something listens.
  ValueListenable<DesktopStats> get stats => _stats;

  /// The native decoder's own figures, read once a second only while
  /// something shows them (the quality panel); null without a native
  /// decoder, and until its second read.
  ValueListenable<DesktopDecoderStats?> get decoderStats => _decoder;
  ValueListenable<DesktopQuality> get quality => _quality;

  /// The remote cursor, the session's: what the viewer moves, and the
  /// host's reports where they say something new. The view leaf reports
  /// them, read every rendered frame, every 16 ms, and every 4 ms while
  /// this viewer moves the pointer (D11).
  DesktopCursor get cursor => _cursor;

  /// Other controlling viewers' pointers on the active display (`[0, 1]`);
  /// empty when this viewer is the sole controller or on an older host.
  ValueListenable<List<PeerCursorPoint>> get peerCursors => _peerCursors;
  ValueListenable<DesktopAgentActivity?> get agentActivity => _agent;
  ValueListenable<DesktopOperators?> get operators => _operators;

  /// What this device decodes natively, probed once, at the first connect
  /// (I4); null until the probe answers. H.265 leaves it for the rest of the
  /// run once a picture failed to decode as H.265 (D5).
  ValueListenable<DesktopDecoders?> get decoders => _decoders;

  /// The highest frame rate this display shows: what the probe reported,
  /// else its current refresh rate.
  double get displayMaxHz => _decoders.value?.displayMaxHz ?? _refreshHz();

  // ---------------------------------------------------------------- demand

  int _pageDemand = 0, _viewerDemand = 0;
  AppLifecycleListener? _lifecycle;
  AppLifecycleState? _lifecycleState;
  bool _wasVisible = false;

  /// The stores that read the view leaf every rendered frame. Persistent
  /// frame callbacks cannot be removed, so one serves them all.
  static final _framed = <DesktopStore>{};
  static bool _frameHooked = false;

  /// [DesktopDemand.page] keeps the host card current where this device can
  /// host: the host is read at once, then every second while a viewer is
  /// connected or the Windows service hosts, else every 30 s, since this
  /// app's own host announces a viewer; the capabilities are read every 10 s
  /// while the card asks for a permission or a display;
  /// [DesktopDemand.viewer] is a viewer on screen: the session resumes while
  /// it is held and the app is visible, and pauses otherwise (D13).
  ///
  /// Widgets take and give back demand in `initState` and `dispose`, inside
  /// a frame, so the session's change is published after that frame.
  DesktopDemandHandle demand(DesktopDemand demand) {
    if (_disposed) return DesktopDemandHandle._(null);
    _observeLifecycle();
    switch (demand) {
      case DesktopDemand.page:
        _pageDemand++;
        if (_appVisible) unawaited(_onPageDemand());
      case DesktopDemand.viewer:
        _viewerDemand++;
    }
    scheduleMicrotask(_visibilityChanged);
    return DesktopDemandHandle._(() {
      if (_disposed) return;
      switch (demand) {
        case DesktopDemand.page:
          _pageDemand--;
        case DesktopDemand.viewer:
          _viewerDemand--;
      }
      scheduleMicrotask(_visibilityChanged);
    });
  }

  void _observeLifecycle() {
    if (_lifecycle == null) {
      _lifecycleState = WidgetsBinding.instance.lifecycleState;
      _lifecycle = AppLifecycleListener(
        onStateChange: (state) {
          final wasVisible = _appVisible;
          _lifecycleState = state;
          _visibilityChanged();
          if (_hostPageVisible) {
            if (!wasVisible && !_hostView.value.loaded) {
              unawaited(_onPageDemand());
            } else if (state == AppLifecycleState.resumed &&
                _hostView.value.loaded &&
                (_capabilities?.permissions != null ||
                    _capabilities?.reason == 'no_display')) {
              unawaited(_readHost(refreshCapabilities: true));
            }
          }
        },
      );
    }
  }

  static void _onFrame(Duration _) {
    for (final store in _framed.toList()) {
      store._acceptView(store._readLeaf(), inFrame: true);
    }
  }

  bool get _appVisible => switch (_lifecycleState) {
    null || AppLifecycleState.resumed || AppLifecycleState.inactive => true,
    _ => false,
  };
  bool get _visible => _viewerDemand > 0 && _appVisible;
  bool get _hostPageVisible => _pageDemand > 0 && _appVisible;

  void _visibilityChanged() {
    if (_disposed) return;
    final visible = _visible;
    if (visible != _wasVisible) {
      _wasVisible = visible;
      visible ? _onVisible() : _onHidden();
    }
    _schedulePolling();
    _publishSession();
  }

  // ---------------------------------------------------------------- timers

  Timer? _hostTimer, _capabilityTimer, _statusTimer, _viewTimer;
  Timer? _statsTimer, _decoderTimer;
  Duration? _hostEvery, _capabilityEvery, _statusEvery;

  bool get _sessionActive =>
      _target != null && _end == null && !_identityChanged;
  bool get _viewPolling => _visible && _sessionActive;

  void _schedulePolling() {
    final host = _hostView.value;
    // A viewer's session (how long, which path, what quality) moves on its
    // own, and the Windows service's host sends no change event: those are
    // read on the clock. This app's own host says when a viewer comes, goes
    // or changes, so without one only the fallback runs.
    final clocked = host.viewer != null || host.background;
    final hostEvery =
        _disposed ||
            _restarting ||
            _cannotHost ||
            (!_hostPageVisible && !host.sharing)
        ? null
        : !clocked
        ? _hostFallback
        : _hostPageVisible
        ? _hostWithPage
        : _hostWhileSharing;
    if (hostEvery != _hostEvery) {
      _hostEvery = hostEvery;
      _hostTimer?.cancel();
      _hostTimer = hostEvery == null
          ? null
          : Timer.periodic(hostEvery, (_) => unawaited(_readHost()));
    }
    // What the owner may fix outside the app, while the card asks for it: a
    // permission (macOS) or a display. Coming back to the app reads them at
    // once; this follows a change made beside a visible window. A phone's
    // accessibility service is turned on in Settings, away from the app,
    // and its screen is shared from the app: coming back is enough.
    final capabilities = _capabilities;
    final awaitsOwner =
        capabilities != null &&
        !capabilities.phone &&
        (capabilities.reason == 'no_display' ||
            capabilities.permissions?.complete == false);
    final activeGrant =
        _permissionPollUntil != null && _now().isBefore(_permissionPollUntil!);
    final capabilityEvery =
        !_disposed &&
            !_restarting &&
            !_cannotHost &&
            _hostPageVisible &&
            awaitsOwner
        ? (activeGrant ? _capabilityActive : _capabilityFallback)
        : null;
    if (capabilityEvery != _capabilityEvery) {
      _capabilityEvery = capabilityEvery;
      _capabilityTimer?.cancel();
      _capabilityTimer = capabilityEvery == null
          ? null
          : Timer.periodic(
              capabilityEvery,
              (_) => unawaited(_recheckCapabilities()),
            );
    }
    final statusEvery = _disposed || !_sessionActive
        ? null
        : _visible
        ? _statusVisible
        : _statusHidden;
    if (statusEvery != _statusEvery) {
      _statusEvery = statusEvery;
      _statusTimer?.cancel();
      _statusTimer = statusEvery == null
          ? null
          : Timer.periodic(statusEvery, (_) => _pollStatus());
    }
    final viewOn = !_disposed && _viewPolling;
    if (viewOn != (_viewTimer != null)) {
      _viewTimer?.cancel();
      _viewTimer = viewOn
          ? Timer.periodic(
              _viewTick,
              (_) => _acceptView(_readLeaf(), inFrame: false),
            )
          : null;
      if (viewOn) {
        _framed.add(this);
        if (!_frameHooked) {
          _frameHooked = true;
          SchedulerBinding.instance.addPersistentFrameCallback(_onFrame);
        }
      } else {
        _framed.remove(this);
      }
    }
    final statsOn = !_disposed && _sessionActive && _stats.listened;
    if (statsOn != (_statsTimer != null)) {
      _statsTimer?.cancel();
      _statsTimer = statsOn
          ? Timer.periodic(_statsInterval, (_) => _statsDue = true)
          : null;
      // A new listener sees the next status read, not a second later.
      _statsDue = statsOn;
    }
    final decoderOn = !_disposed && _sessionActive && _decoder.listened;
    if (decoderOn != (_decoderTimer != null)) {
      _decoderTimer?.cancel();
      _decoderRead = null;
      if (decoderOn) {
        _decoderTimer = Timer.periodic(
          _statsInterval,
          (_) => unawaited(_readDecoder()),
        );
        unawaited(_readDecoder());
      } else {
        _decoderTimer = null;
        if (!_disposed) _decoder.value = null;
        // The decoder stops timing until the next look.
        unawaited(
          _texture?.stats(timings: false).then((_) {}, onError: (Object _) {}),
        );
      }
    }
  }

  // ================================================================= host

  DesktopCapabilities? _capabilities;
  int _capabilityReads = 0, _capabilityApplied = 0;
  DateTime? _permissionPollUntil;

  /// Re-reads host capabilities immediately (for example when the native
  /// macOS permission card observes a fresh grant).
  Future<void> recheckHostPermissions() => _recheckCapabilities();

  /// The capabilities read again, and shown when they changed.
  Future<void> _recheckCapabilities() async {
    try {
      await _readCapabilities();
    } catch (_) {
      return; // Keep the last answer.
    }
    _publishHost();
  }

  // A permission request can finish while an older monitor poll is in flight.
  Future<void> _readCapabilities() async {
    final read = ++_capabilityReads;
    final capabilities = await _api.capabilities();
    if (!_disposed && read > _capabilityApplied) {
      _capabilityApplied = read;
      _capabilities = capabilities;
    }
  }

  DesktopTrust? _trust;

  /// Why the remembered grant could not be read. It stays until a read
  /// succeeds, which for a grant Windows cannot unlock only Revoke brings.
  DesktopFailure? _trustError;
  DesktopHostSnapshot? _host;
  bool _hostStatusRead = false, _hostBusy = false;

  /// The last host read applied found the host held by a lifecycle call.
  bool _hostReadBusy = false;

  StreamSubscription<void>? _hostChanges;
  bool _hostChangeReading = false, _hostChangeAgain = false;
  Timer? _hostChangeRetry;
  bool _enabling = false, _restarting = false, _startupRestored = false;
  DesktopFailure? _hostError;
  int _hostSerial = 0, _hostResumeAttempt = 0;
  int _hostReads = 0, _hostApplied = 0;
  Timer? _hostResumeTimer;
  Future<void>? _hostLoading;

  bool _hostCurrent(int serial) => !_disposed && serial == _hostSerial;

  /// The page already says this device cannot host. The capability is
  /// fixed at build time. The owner can still grant permission or attach
  /// a display.
  bool get _cannotHost =>
      _hostView.value.loaded &&
      !_hostView.value.supported &&
      !_hostView.value.needsPermission &&
      _hostView.value.unsupportedReason != 'no_display';

  Future<void> _onPageDemand() async {
    if (_cannotHost) return;
    // An unreadable grant is read again on each visit, never on a timer.
    if (_hostView.value.loaded && _trustError == null) {
      await _readHost(refreshCapabilities: true);
    } else {
      await _loadHost();
    }
  }

  Future<void> _loadHost() => _hostLoading ??= () async {
    try {
      await _readCapabilities();
      await _readTrust(_hostSerial);
      await _discoverBackground();
      await _readHost();
    } catch (e) {
      if (!_disposed) _hostError = _failureOf(e);
      _publishHost();
    } finally {
      _hostLoading = null;
    }
  }();

  /// Reads the remembered grant; null when it cannot be read as one.
  /// Only `PROTOCOL` says that (Windows cannot unlock the grant, or it is
  /// invalid), and it is kept, not thrown: reading again does not mend it,
  /// and the card must still load to offer the Revoke its message asks
  /// for. Any other failure is thrown, for the caller to retry.
  Future<DesktopTrust?> _readTrust(int serial) async {
    DesktopTrust? trust;
    DesktopFailure? error;
    try {
      trust = await _api.trustStatus();
    } on DesktopCallException catch (e) {
      if (e.code != 'PROTOCOL') rethrow;
      error = _failureOf(e);
    }
    if (_hostCurrent(serial)) {
      _trust = trust;
      _trustError = error;
    }
    return trust;
  }

  /// `host_status` reads the cached background state; this asks the
  /// service itself, which only the startup and explicit actions do.
  Future<void> _discoverBackground() async {
    final background = await _api.backgroundStatus();
    if (_disposed) return;
    _host = DesktopHostSnapshot(host: _host?.host, background: background);
  }

  Future<void> _readHost({bool refreshCapabilities = false}) async {
    if (_disposed) return;
    if (refreshCapabilities) {
      try {
        await _readCapabilities();
      } catch (_) {
        // Keep the last answer.
      }
    }
    if (_disposed) return;
    final read = ++_hostReads;
    try {
      final snapshot = await _api.hostStatus();
      if (_disposed || read <= _hostApplied) return;
      _hostApplied = read;
      _hostReadBusy = snapshot.busy;
      // A lifecycle call holds the host, so it is unknown, not gone: keep
      // the one this store has until a read that is not busy.
      _host = snapshot.busy
          ? DesktopHostSnapshot(
              host: _host?.host,
              background: snapshot.background,
            )
          : snapshot;
      _hostStatusRead = true;
    } catch (_) {
      // A failed poll keeps the last state; actions report their own errors.
    }
    _publishHost();
  }

  /// Rust says this app's own host changed: a viewer came or went, or its
  /// session or the host's policy changed. Read it now, so a viewer's
  /// arrival brings the window back and shows in the tray at once. Changes
  /// during a read are one more read after it.
  void _onHostChanged() {
    if (_disposed) return;
    if (_hostChangeReading) {
      _hostChangeAgain = true;
      return;
    }
    unawaited(_readHostChange());
  }

  Future<void> _readHostChange() async {
    _hostChangeRetry?.cancel();
    _hostChangeRetry = null;
    _hostChangeReading = true;
    try {
      do {
        _hostChangeAgain = false;
        await _readHost();
      } while (_hostChangeAgain && !_disposed);
    } finally {
      _hostChangeReading = false;
    }
    // A lifecycle call held the host, so the change is still unread.
    if (_hostReadBusy && !_disposed) {
      _hostChangeRetry = Timer(_hostChangeBusyRetry, _onHostChanged);
    }
  }

  Future<void> _readTrustAndHost(int serial) async {
    await _readTrust(serial);
    if (!_hostCurrent(serial)) return;
    await _readHost();
  }

  void _publishHost() {
    if (_disposed) return;
    final capabilities = _capabilities;
    // Before the first answer, as the device is.
    final onPhone = capabilities?.phone ?? (!kIsWeb && Platform.isAndroid);
    final trust = _trust;
    final host = _host?.host;
    final background = _host?.background;
    final backgroundHost = background?.host;
    final configuredBackground = background?.configured == true;
    final saved = trust?.saved;
    final matches = trust?.matchesRelay == true;
    final trustError = _trustError;
    final primaryViewer = host?.viewer ?? backgroundHost?.viewer;
    final rawViewers = host != null
        ? host.viewers
        : (backgroundHost?.viewers ?? const []);
    final viewers = rawViewers.isNotEmpty
        ? rawViewers
        : (primaryViewer != null
              ? [primaryViewer]
              : const <DesktopHostViewer>[]);
    _hostView.value = DesktopHostView(
      loaded:
          capabilities != null &&
          (trust != null || trustError != null) &&
          _hostStatusRead,
      supported: capabilities?.host == true,
      sharing: host != null || background?.enabled == true,
      configured: (saved != null && matches) || configuredBackground,
      enabling: _enabling,
      restarting: _restarting,
      paired:
          host?.paired ??
          (configuredBackground ? background!.paired : saved?.paired ?? false),
      background: configuredBackground,
      held: configuredBackground && background!.held,
      backgroundControl:
          configuredBackground &&
              background!.enabled &&
              !background.held &&
              background.matchesRelay &&
              host == null
          ? backgroundHost?.controlAllowed
          : null,
      controlAllowed:
          host?.controlAllowed ??
          backgroundHost?.controlAllowed ??
          (configuredBackground
              ? background!.allowControl
              : saved?.allowControl) ??
          false,
      service:
          host?.service ??
          (configuredBackground ? background!.service : null) ??
          saved?.service,
      // No invitation of the store's own: the running host's, else the
      // background service's, else the remembered grant for this relay.
      invitation:
          host?.invitation ??
          (configuredBackground ? background!.invitation : null) ??
          (matches ? saved?.invitation : null),
      trustUnreadable: trustError != null,
      error: _hostError ?? trustError,
      displays: capabilities?.displays ?? const [],
      displayId:
          host?.display?.id ??
          backgroundHost?.display?.id ??
          (configuredBackground ? background!.displayId : null) ??
          saved?.displayId,
      helper: _helperState(capabilities?.helper),
      viewer: primaryViewer,
      viewers: viewers,
      unsupportedReason: capabilities?.reason,
      displayMode: host?.displayMode ?? backgroundHost?.displayMode,
      // A phone has no service, whatever an older library says.
      backgroundService: !onPhone && (capabilities?.backgroundService ?? true),
      permissions: capabilities?.permissions,
      phone: onPhone,
      defaultService: capabilities?.defaultService,
      // The running host's relay, else the background service's, when the
      // settings name another one. A remembered grant for another relay is
      // not configured at all.
      otherRelay: host != null
          ? (host.matchesRelay ? null : host.server)
          : configuredBackground && !background!.matchesRelay
          ? background.server
          : null,
    );
    final perms = capabilities?.permissions;
    if (perms != null) {
      final shown = PermissionCard.shownPermission;
      if (perms.complete ||
          (shown == 'screen_capture' && perms.screenCapture) ||
          (shown == 'input' && perms.input)) {
        unawaited(PermissionCard.hide());
      }
      if (perms.complete) _permissionPollUntil = null;
    }
    _schedulePolling();
  }

  static DesktopHelperState _helperState(DesktopHelper? helper) {
    if (helper == null || !helper.installed) return DesktopHelperState.none;
    // Another build still works, but hosts in the background with its own
    // code: Update installs this one.
    if (helper.updateRequired || helper.updateAvailable) {
      return DesktopHelperState.outdated;
    }
    if (!helper.running) return DesktopHelperState.stopped;
    if (!helper.authorized || !helper.identityVerified) {
      return DesktopHelperState.unverified;
    }
    return DesktopHelperState.ready;
  }

  /// One host action at a time; a second one while it runs is ignored.
  Future<bool> _hostAction(
    Future<void> Function() action, {
    bool enabling = false,
  }) async {
    if (_hostBusy || _disposed) return false;
    _hostBusy = true;
    _enabling = enabling;
    _hostError = null;
    _publishHost();
    try {
      await action();
      return true;
    } catch (e) {
      if (_disposed) return false;
      final failure = _hostError = _failureOf(e);
      // A helper refusal means the service changed since the page read it,
      // and a missing permission that the owner withdrew it: read them
      // again, so the card offers what the failure names.
      if (failure.code.startsWith('HELPER_') ||
          failure.code == 'PERMISSION_MISSING') {
        try {
          await _readCapabilities();
        } catch (_) {
          // Keep the last answer.
        }
      }
      return false;
    } finally {
      _hostBusy = false;
      _enabling = false;
      _publishHost();
    }
  }

  void _restart() {
    final restart = _onRestartReady;
    if (restart == null) {
      throw StateError('Application restart is unavailable');
    }
    _restarting = true;
    _publishHost();
    restart();
  }

  Future<void> restoreOnStartup() async {
    if (_startupRestored || _disposed) return;
    _startupRestored = true;
    await _restoreStartupHost(_hostSerial);
  }

  Future<void> _restoreStartupHost(int serial) async {
    if (!_hostCurrent(serial)) return;
    try {
      // A restarting helper must not prevent discovering the durable
      // hand-off that asks us to retry it. Read the local intent before
      // service IPC. A grant that cannot be read as one restores nothing
      // and is not retried in the background: the card offers Revoke, and
      // each page visit reads it again. A failed read is retried.
      final trust = await _readTrust(serial) ?? const DesktopTrust();
      if (!_hostCurrent(serial)) return;
      // A computer that cannot share (Windows without Media Foundation)
      // restores nothing and retries nothing: the grant stays for a start
      // where it can, and the Remote page says why. Local, no service IPC.
      await _readCapabilities();
      if (!_hostCurrent(serial)) return;
      if (_capabilities?.host != true) {
        _publishHost();
        return;
      }
      if (trust.saved?.background == true &&
          trust.saved?.autoStart == true &&
          trust.matchesRelay) {
        await _resumePendingHost(serial);
        return;
      }
      await _discoverBackground();
      await _readHost();
      if (!_hostCurrent(serial)) return;
      if (_host?.background?.configured != true &&
          trust.saved?.autoStart == true &&
          trust.matchesRelay) {
        await _hostAction(() async {
          await _api.restoreHost();
          await _readTrustAndHost(serial);
        });
      }
    } catch (e) {
      if (!_hostCurrent(serial)) return;
      _hostError = _failureOf(e);
      _scheduleHostResume(serial, _restoreStartupHost);
    }
    _publishHost();
  }

  Future<void> _resumePendingHost(int serial) async {
    if (!_hostCurrent(serial)) return;
    try {
      final trust = await _readTrust(serial) ?? const DesktopTrust();
      if (!_hostCurrent(serial)) return;
      if (trust.saved?.background != true ||
          trust.saved?.autoStart != true ||
          !trust.matchesRelay) {
        // A previous attempt may have configured the service and then lost
        // its reply. Discover that owner without enabling again.
        await _restoreStartupHost(serial);
        return;
      }
      await _api.restoreHost();
      if (!_hostCurrent(serial)) return;
      _hostResumeAttempt = 0;
      _hostError = null;
      await _readCapabilities();
      await _discoverBackground();
      if (!_hostCurrent(serial)) return;
      await _readTrustAndHost(serial);
    } catch (e) {
      if (!_hostCurrent(serial)) return;
      _hostError = _failureOf(e);
      _scheduleHostResume(serial, _resumePendingHost);
    }
    _publishHost();
  }

  void _scheduleHostResume(int serial, Future<void> Function(int) retry) {
    if (!_hostCurrent(serial)) return;
    _hostResumeTimer?.cancel();
    _hostResumeTimer = Timer(
      Duration(seconds: (1 << _hostResumeAttempt.clamp(0, 4)).clamp(1, 15)),
      () {
        _hostResumeTimer = null;
        _hostResumeAttempt++;
        unawaited(retry(serial));
      },
    );
  }

  void _cancelHostResume() {
    _hostSerial++;
    _hostResumeTimer?.cancel();
    _hostResumeTimer = null;
    _hostResumeAttempt = 0;
  }

  /// Shares this desktop. By default through the Windows helper, so UAC and
  /// the lock screen work and sharing survives the app; [ordinaryOnly], and
  /// every platform without the helper (macOS), shares the ordinary desktop
  /// from this app alone. Whether it did: a failure is the host view's
  /// `error`.
  Future<bool> enableHost({
    required int displayId,
    required bool allowControl,
    String? service,
    bool ordinaryOnly = false,
  }) {
    final name = service ?? _hostView.value.service ?? 'desktop:computer';
    final appOnly = ordinaryOnly || !_hostView.value.backgroundService;
    return _hostAction(enabling: true, () async {
      _cancelHostResume();
      final serial = _hostSerial;
      if (appOnly) {
        await _api.startHost(
          service: name,
          displayId: displayId,
          allowControl: allowControl,
          remember: true,
          autoStart: true,
        );
      } else {
        final result = await _setUp(
          serial,
          () => _api.enableHost(name, displayId, allowControl: allowControl),
        );
        if (!_hostCurrent(serial)) return;
        if (result.restart) {
          _restart();
          return;
        }
      }
      if (!_hostCurrent(serial)) return;
      await _readTrustAndHost(serial);
    });
  }

  /// Revoke the confirmed Windows service grant before allowing app input.
  /// Start with the same role policy. Pairing afterwards would briefly give
  /// the ordinary desktop invitation control and access to native tools.
  Future<bool> shareFromApp(DesktopHostView confirmed) {
    return _hostAction(enabling: true, () async {
      _cancelHostResume();
      final serial = _hostSerial;
      await _discoverBackground();
      if (!_hostCurrent(serial)) return;
      final grant = _host?.background;
      if (grant == null ||
          !grant.configured ||
          grant.held ||
          !grant.matchesRelay ||
          grant.service != confirmed.service ||
          grant.invitation != confirmed.invitation ||
          grant.paired != confirmed.paired) {
        throw const DesktopCallException(
          'INVALID_ARGUMENT',
          'Background sharing changed',
        );
      }
      final display =
          grant.host?.display?.id ??
          grant.displayId ??
          _capabilities?.displays.firstOrNull?.id;
      final service = grant.service;
      if (display == null || service == null) {
        throw const DesktopCallException(
          'INVALID_ARGUMENT',
          'No display to share',
        );
      }
      try {
        await _api.revokeTrust();
        if (!_hostCurrent(serial)) return;
        await _api.startHost(
          service: service,
          displayId: display,
          allowControl: true,
          paired: grant.paired,
          remember: true,
          autoStart: true,
        );
      } finally {
        if (_hostCurrent(serial)) await _readTrustAndHost(serial);
      }
    });
  }

  /// Shares this phone's screen (Android), view-only or with control:
  /// Android's consent first, asked each time, then the host, on the
  /// phone's one display. Nothing is remembered and nothing starts by
  /// itself. The vault is unlocked first, since its key seals the phone's
  /// identity; if it stays locked the host still starts, under an identity
  /// of this run's. The host is started under no name, which Rust takes as
  /// the phone's own: that name comes from the identity the host starts
  /// with, and one read before the vault was unlocked may be another's.
  /// Declined, nothing starts and nothing is an error; a host that fails
  /// after the consent gives the consent back, and the failure is the host
  /// view's `error`. Once shared, a phone that may not post notifications
  /// is asked to, once a run: the notification that shows while the screen
  /// is shared carries Stop.
  Future<PhoneShare> sharePhone({required bool allowControl}) async {
    var outcome = PhoneShare.failed;
    await _hostAction(enabling: true, () async {
      _cancelHostResume();
      final serial = _hostSerial;
      try {
        await _unlockVault?.call();
      } catch (_) {
        // A per-run identity, then.
      }
      if (!await phone.startSharing()) {
        outcome = PhoneShare.declined;
        return;
      }
      try {
        await _api.startHost(
          service: '',
          displayId: 0,
          allowControl: allowControl,
        );
      } catch (_) {
        await phone.stopSharing();
        rethrow;
      }
      outcome = PhoneShare.shared;
      if (!_hostCurrent(serial)) return;
      try {
        // The phone's display, and that its screen is shared now.
        await _readCapabilities();
      } catch (_) {
        // Keep the last answer.
      }
      await _readTrustAndHost(serial);
    });
    if (outcome == PhoneShare.shared) unawaited(_askForNotifications());
    return outcome;
  }

  bool _notificationsAsked = false;

  Future<void> _askForNotifications() async {
    if (_notificationsAsked || _disposed) return;
    final status = await phone.status();
    if (status == null || status.notifications || _notificationsAsked) return;
    _notificationsAsked = true;
    await phone.requestNotifications();
  }

  /// The phone's battery hint was dismissed: it stays away for this run of
  /// the app.
  bool batteryHintDismissed = false;

  /// [call], which may set up the helper. A failed IPC reply can leave
  /// durable setup waiting for the helper: that intent resumes through
  /// HostRestore, which never installs or asks for UAC. A cancelled
  /// installation has already retired it.
  Future<DesktopHostEnable> _setUp(
    int serial,
    Future<DesktopHostEnable> Function() call,
  ) async {
    try {
      return await call();
    } catch (_) {
      try {
        final pending = await _api.trustStatus();
        if (_hostCurrent(serial) &&
            pending.saved?.background == true &&
            pending.saved?.autoStart == true &&
            pending.matchesRelay) {
          _trust = pending;
          _scheduleHostResume(serial, _resumePendingHost);
        }
      } catch (_) {
        // Keep the original setup error when local trust cannot be read.
      }
      rethrow;
    }
  }

  /// Starts the remembered or configured host again. The background
  /// service's is configured again from the settings; on another relay that
  /// gives it a new invitation, so the card asks first
  /// ([DesktopHostView.otherRelay], [shareOnCurrentRelay]), and Rust refuses
  /// a move it was not asked for.
  Future<bool> resumeHost() => _resumeHost(moveRelay: false);

  Future<bool> _resumeHost({required bool moveRelay}) {
    return _hostAction(enabling: true, () async {
      _cancelHostResume();
      final serial = _hostSerial;
      if (_host?.background?.configured == true) {
        // A helper that is not ready, or another build, is set up first, as
        // turning remote control on does, and may restart the app into it.
        final DesktopHostEnable result;
        try {
          result = await _setUp(
            serial,
            () => _api.resumeBackground(moveRelay: moveRelay),
          );
        } on DesktopCallException catch (e) {
          if (e.code != 'RELAY_CHANGED') rethrow;
          // The settings name another relay than the card knew: read again,
          // and it says so and asks.
          if (_hostCurrent(serial)) await _readHost();
          return;
        }
        if (!_hostCurrent(serial)) return;
        if (result.restart) {
          _restart();
          return;
        }
        _host = DesktopHostSnapshot(
          host: _host?.host,
          background: result.background,
        );
      } else {
        await _api.restoreHost();
      }
      if (!_hostCurrent(serial)) return;
      await _readTrustAndHost(serial);
    });
  }

  /// Shares on the relay the settings name now what is shared, or paused,
  /// on another one ([DesktopHostView.otherRelay]), with a new invitation:
  /// the background service's host resumes there, and a running local host
  /// starts again there with its settings.
  Future<void> shareOnCurrentRelay() async {
    final local = _host?.host;
    if (local == null) {
      await _resumeHost(moveRelay: true);
      return;
    }
    final saved = _trust?.saved;
    await _hostAction(enabling: true, () async {
      _cancelHostResume();
      final serial = _hostSerial;
      final display =
          local.display?.id ??
          saved?.displayId ??
          _capabilities?.displays.firstOrNull?.id;
      if (display == null) throw StateError('No display to share');
      await _api.stopHost();
      if (!_hostCurrent(serial)) return;
      await _api.startHost(
        service: local.service ?? saved?.service ?? 'desktop:computer',
        displayId: display,
        allowControl: local.controlAllowed,
        paired: local.paired,
        relayOnly: saved?.relayOnly ?? false,
        privileged: saved?.privileged ?? false,
        remember: true,
        autoStart: saved?.autoStart ?? true,
      );
      if (!_hostCurrent(serial)) return;
      await _readTrustAndHost(serial);
    });
  }

  /// Asks the owner for [permission], `screen_capture` or `input` (macOS);
  /// whether it is granted now. Not granted, the card opens System
  /// Settings, where the owner grants it.
  Future<bool> requestHostPermission(String permission) async {
    if (_disposed) return false;
    var granted = false;
    try {
      granted = await _api.requestHostPermission(permission);
      if (!granted) {
        _permissionPollUntil = _now().add(_permissionGrantWindow);
      }
      await _readCapabilities();
    } catch (e) {
      if (!_disposed) _hostError = _failureOf(e);
    }
    _publishHost();
    return granted;
  }

  /// Never waits for another host action: a local stop always works.
  Future<void> stopHost() async {
    if (_disposed) return;
    _cancelHostResume();
    final serial = _hostSerial;
    try {
      await _api.stopHost();
      if (!_hostCurrent(serial)) return;
      await _readTrustAndHost(serial);
    } catch (e) {
      if (_hostCurrent(serial)) _hostError = _failureOf(e);
    }
    _publishHost();
  }

  /// Allowing control waits its turn; making the session view-only never
  /// does (D24).
  Future<bool> allowControl(bool allow) async {
    if (allow) {
      return _hostAction(() async {
        await _api.allowControl(true);
        await _readHost();
      });
    }
    await _immediate(() => _api.allowControl(false));
    return true;
  }

  /// Disconnects the viewer; hosting continues (D15). Never waits.
  Future<void> endViewerSession() => _immediate(_api.endViewerSession);

  Future<bool> pairHost() => _hostAction(() async {
    final serial = _hostSerial;
    await _api.pairHost();
    if (_hostCurrent(serial)) await _readTrustAndHost(serial);
  }, enabling: true);

  Future<DesktopGrant?> issueInvitation(
    String role, {
    bool manager = false,
  }) async {
    DesktopGrant? invitation;
    await _hostAction(() async {
      final serial = _hostSerial;
      final value = await _api.issueInvitation(role, manager: manager);
      if (_hostCurrent(serial)) invitation = value;
    });
    return invitation;
  }

  /// The local application can set these before sharing or on the live
  /// host. A read does not start or refresh a viewer connection.
  Future<DesktopOperators?> hostOperators({DesktopLimits? limits}) async {
    final serial = _hostSerial;
    if (_disposed) return null;
    if (limits == null) {
      try {
        final result = await _api.hostOperators();
        if (_hostCurrent(serial)) return result;
      } catch (_) {
        // A failed refresh must never leave an old revocation target live.
      }
      return null;
    }
    DesktopOperators? result;
    await _hostAction(() async {
      final updated = await _api.hostOperators(limits: limits);
      if (_hostCurrent(serial)) result = updated;
    });
    return result;
  }

  Future<String?> revokeAgent(String run, int participant) async {
    final serial = _hostSerial;
    String? result;
    await _hostAction(() async {
      final outcome = await _api.revokeAgent(run, participant);
      if (_hostCurrent(serial)) result = outcome;
    });
    return result;
  }

  /// Puts this computer's display mode back, which a viewer changed (Q3).
  /// Never waits.
  Future<void> restoreHostDisplayMode() =>
      _immediate(_api.restoreHostDisplayMode);

  Future<void> _immediate(Future<void> Function() action) async {
    if (_disposed) return;
    try {
      await action();
    } catch (e) {
      if (!_disposed) _hostError = _failureOf(e);
    }
    await _readHost();
  }

  Future<void> setHostDisplay(int displayId) async {
    await _hostAction(() async {
      final serial = _hostSerial;
      await _api.setHostDisplay(displayId);
      if (_hostCurrent(serial)) await _readTrustAndHost(serial);
    });
  }

  Future<void> renameHostService(String service) async {
    await _hostAction(() async {
      final serial = _hostSerial;
      await _api.renameHostService(service);
      if (_hostCurrent(serial)) await _readTrustAndHost(serial);
    });
  }

  Future<void> revokeTrust() async {
    if (_disposed) return;
    _cancelHostResume();
    final serial = _hostSerial;
    try {
      // Native revocation serialises with pending setup and checks the
      // actual service owner.
      await _api.revokeTrust();
      if (!_hostCurrent(serial)) return;
      _hostError = null;
      await _readTrustAndHost(serial);
    } catch (e) {
      if (_hostCurrent(serial)) _hostError = _failureOf(e);
    }
    _publishHost();
  }

  /// `install`, `disable` or `uninstall`. True when the app restarts into
  /// the installed helper's hand-off.
  Future<bool> helperAction(String action) async {
    var restart = false;
    await _hostAction(() async {
      if (await _api.helperAction(action)) {
        restart = true;
        _restart();
        return;
      }
      await _readCapabilities();
      await _discoverBackground();
      await _readHost();
    });
    return restart;
  }

  // ================================================================ viewer

  DesktopTarget? _target;
  DesktopAccess? _confirmed;
  String? _management;
  int? _takeControlAt;
  bool _managing = false;

  void _resetManagement() {
    _confirmed = null;
    _management = null;
    _takeControlAt = null;
    _managing = false;
  }

  /// An owner can reach this endpoint even with no free video seat. Never
  /// replay an uncertain write. A fresh status query is the recovery path.
  Future<void> manageControl(String action) async {
    final target = _target;
    if (target == null || !target.ownerInvitation || _managing || _disposed) {
      return;
    }
    final serial = _serial;
    bool active() => !_disposed && _serial == serial && _target == target;
    final request = math.Random.secure().nextInt(1 << 32) + 1;
    _managing = true;
    _management = action == 'take_over' ? 'stopping' : 'checking';
    if (action == 'release' || action == 'hand_over') control(false);
    _publishSession();
    try {
      final old = _session.value.access;
      final expected = action == 'status'
          ? 0
          : old?.revision ??
                (await _api.manageControl(
                  target,
                  'status',
                  0,
                  0,
                )).access.revision;
      if (!active()) return;
      final receipt = await _api.manageControl(
        target,
        action == 'status' &&
                _session.value.capabilities.contains('shared_control')
            ? 'shared_status'
            : action,
        expected,
        request,
      );
      if (!active()) return;
      final access = receipt.access;
      _confirmed = access;
      _management = switch (receipt.outcome) {
        'current' || 'applied' => null,
        'pending' => 'pending',
        'conflict' => 'conflict',
        _ => 'unconfirmed',
      };
      if (access.holdsControl &&
          _management == null &&
          (action == 'take_over' ||
              action == 'status' ||
              action == 'share' ||
              action == 'pause' ||
              action == 'resume')) {
        _takeControlAt = access.revision;
        if (_media == null && _retryTimer != null) {
          _cancelRetry();
          unawaited(_attempt(serial));
        } else {
          _pollStatus();
        }
      } else if (access.owner != access.participant) {
        _takeControlAt = null;
      }
    } catch (_) {
      if (active()) _management = 'unconfirmed';
    } finally {
      if (active()) {
        _managing = false;
        _publishSession();
      }
    }
  }

  /// A connect or a disconnect supersedes everything older.
  int _serial = 0;
  int? _attemptSerial;

  /// The connected Rust viewer's video; null while none is connected.
  DesktopSession? _media;
  DesktopViewerStatus? _status;
  DesktopView? _view;
  DesktopSetupStep? _setup;
  DesktopEndReason? _end;
  DesktopFailure? _failure;
  bool _identityChanged = false, _hasPicture = false, _stopHandled = false;
  bool _controlWanted = false,
      _controlSuppressed = false,
      _nativePaused = false;
  bool _statsDue = false;

  /// The latest attempt offered H.265.
  bool _offeredH265 = false;

  /// This computer answered an offer of H.265 with H.264 (an older build,
  /// no encoder, or one that failed): its sessions are H.264 from then on.
  bool _h265Declined = false;

  /// Control is not held: a kept Fit local is due at the next gain (R19).
  bool _fitLocalDue = true;
  Future<DesktopDecoders>? _probing;
  int _reconnectAttempt = 0, _protocolStops = 0;
  Timer? _retryTimer;
  DateTime? _retryAt;

  /// When the current run of failed attempts began; null between runs.
  DateTime? _failingSince;

  /// A visible, authenticated viewer waiting for this path's first
  /// presentation. The old picture can still be on screen after a switch.
  /// Repeated switches without a picture must not restart the wait.
  DateTime? _firstPictureSince;

  /// Running for a second after control was asked for; no second request
  /// goes out meanwhile.
  Timer? _controlCooldown;
  // Each new host decision advances the generation. Repeated polls of
  // the same refusal must neither flood the host nor postpone the retry.
  (int, String?)? _lastRefusal;

  /// A stop seen while hidden, acted on when the viewer is visible again.
  String? _stoppedWhileHidden;
  Future<void>? _closing, _nativeDisconnect;

  Future<DesktopInvitationInfo> inspectInvitation(String text) =>
      _api.inspectInvitation(text);

  /// Connects [target], superseding whatever runs: an attempt in flight is
  /// cancelled, a pending retry cleared, and a disconnect already running is
  /// awaited first. Never gated by the host side.
  Future<void> connect(DesktopTarget target) async {
    if (_disposed) return;
    final serial = ++_serial;
    final previous = _target;
    final sameComputer =
        previous != null &&
        previous.invitation == target.invitation &&
        previous.computerId == target.computerId;
    _cancelRetry();
    _target = target;
    _resetManagement();
    _resetRetries();
    _end = null;
    _failure = null;
    _identityChanged = false;
    _stoppedWhileHidden = null;
    // Quality or codec changes may reconnect this viewer. Preserve an
    // explicit View choice until it leaves this computer.
    if (!sameComputer) _controlWanted = true;
    _cancelControlCooldown();
    _quality.value = target.quality;
    if (!sameComputer) {
      // Another computer's last picture, cursor and codec answer must not
      // carry over to this one.
      _hasPicture = false;
      _releaseMedia();
      _cursor._reset();
      _resetPeerCursors();
      _h265Declined = false;
    }
    _attemptSerial = serial;
    _setup = DesktopSetupStep.finding;
    _publishSession();
    _schedulePolling();
    final closing = _closing;
    if (closing != null) await closing;
    if (serial != _serial) return;
    await _attempt(serial);
  }

  Future<void> _attempt(int serial) async {
    if (_disposed || _target == null || serial != _serial) return;
    // Automatic retries keep the same target serial. A slow texture
    // creation or attach from the timed-out attempt can finish after a
    // retry has started, even while the new connect is pending.
    final media = ++_mediaSerial;
    bool current() => !_disposed && serial == _serial && media == _mediaSerial;
    _attemptSerial = serial;
    _setup = DesktopSetupStep.finding;
    // A direct tunnel can authenticate but stall on video. Try a fresh
    // relay session once, leaving the target's path preference intact.
    final relayRecovery =
        _failure?.code == 'timeout' && _status?.stats.path == 'direct';
    _firstPictureSince = null;
    _status = null;
    _media = null;
    _invalidateInput();
    _publishSession();
    _schedulePolling();
    try {
      _cancelJpeg();
      // The FFI refuses a second viewer; this also cancels an older
      // attempt still waiting on the network.
      await _disconnectNative();
      if (!current()) return;
      final decoders = _decoders.value ?? await _probeDecoders();
      // The window's display is the runner's to read where it said so.
      // Watched from before the read on, so that a change during it or the
      // connect is seen; only the runner's rate is waited for.
      final runner = _displayRefresh.follows && decoders.windowRefresh;
      _watchRefresh(runner: runner);
      _refreshMissed = false;
      final windowHz = runner
          ? await _displayRefresh.read(runner: true)
          : _refreshHz();
      // Read after the waits: a change meanwhile applies to this attempt.
      final target = _target;
      if (target == null || !current()) return;
      final h265 = _offeredH265 = _offersH265(decoders, target);
      // Rust fits the limits inside the decoder offered first: never a
      // size it cannot take.
      final offer = h265 ? decoders : decoders.withoutH265();
      // A viewer that follows its window's display connects at the fastest
      // display's rate, so that moving to it raises the frame rate without
      // a reconnect; the window's own rate follows the connect.
      final connectHz = _displayRefresh.follows
          ? math.max(windowHz, decoders.displayMaxHz ?? windowHz)
          : windowHz;
      final session = await _api.connect(
        target.invitation,
        computerId: target.computerId,
        relayOnly: target.relayOnly || relayRecovery,
        quality: _quality.value,
        refreshHz: connectHz,
        decoders: offer,
        resolution: target.resolution,
        maxFps: target.maxFps,
      );
      if (!current()) return;
      if (h265 && session.codec == 'h264') {
        _h265Declined = true;
        final (width, height) = offer.limitsFor(target.resolution);
        if (!(decoders.h264?.takes(width, height) ?? true)) {
          // Only H.265 decodes these limits here: again at once, within
          // H.264's. The computer keeps the choice.
          _reconnectNow();
          return;
        }
      }
      _attemptSerial = null;
      _media = session;
      // The connect told Rust its rate; the window's display, as it is now,
      // goes if it differs: Flutter's read again, or the runner's read
      // before the connect, and read again if the display may have changed
      // while the connect ran.
      _sentRefreshHz = connectHz;
      if (runner) {
        _offerRefresh(windowHz);
        if (_refreshMissed) unawaited(_followRefresh());
      } else if (_displayRefresh.follows) {
        _offerRefresh(_refreshHz());
      }
      _stopHandled = false;
      _nativePaused = false;
      _controlSuppressed = false;
      _cancelControlCooldown();
      _setup = DesktopSetupStep.firstPicture;
      // A new Rust viewer: new sequences, so nothing older may be sent, and
      // no cursor is known until it reports one.
      _invalidateInput();
      _view = null;
      _publishCursor();
      _forgetShapes();
      _bumpGeometry();
      if (!_visible) _pauseNative();
      try {
        await _attachMedia(session, media);
      } catch (e) {
        throw DesktopCallException('DECODER', e.toString());
      }
      if (!current()) return;
      _pollStatus();
    } catch (e) {
      if (!current()) return;
      _attemptSerial = null;
      _connectFailed(_failureOf(e));
    } finally {
      if (current()) {
        _attemptSerial = null;
        _publishSession();
        _schedulePolling();
      }
    }
  }

  void _connectFailed(DesktopFailure failure) {
    if (failure.code == 'DECODER' && _fallBackFromH265()) return;
    switch (failure.code) {
      case 'IO' || 'HOST_BUSY' || 'ROOM_RESTARTING' || 'ROOM_FULL':
        _scheduleReconnect(failure);
      case 'IDENTITY_CHANGED':
        // The pinned identity is kept; only a deliberate new invitation
        // replaces it.
        _identityChanged = true;
        _endSession(null, failure);
      default:
        _endSession(_endReason(failure.code), failure);
    }
  }

  static DesktopEndReason _endReason(String code) => switch (code) {
    'host_stopped' => DesktopEndReason.hostStopped,
    'host_ended' => DesktopEndReason.disconnectedByHost,
    'revoked' => DesktopEndReason.revoked,
    'VERSION_MISMATCH' => DesktopEndReason.versionMismatch,
    'ACCESS_DENIED' => DesktopEndReason.denied,
    'INVALID_INVITATION' ||
    'SETUP_STRING' => DesktopEndReason.invalidInvitation,
    'decoder_failed' || 'DECODER' => DesktopEndReason.decoderFailed,
    _ => DesktopEndReason.failed,
  };

  /// Terminal: no automatic retry. The picture stays until a disconnect or
  /// a new connect.
  void _endSession(DesktopEndReason? reason, DesktopFailure failure) {
    _cancelRetry();
    _end = reason ?? (_identityChanged ? null : DesktopEndReason.failed);
    _failure = failure;
    _mediaSerial++;
    _media = null;
    _stoppedWhileHidden = null;
    _invalidateInput();
    _cancelJpeg();
    unawaited(_disconnectNative());
    _publishSession();
    _schedulePolling();
  }

  void _scheduleReconnect(DesktopFailure failure, {bool immediate = false}) {
    if (_disposed || !_sessionActive) return;
    if (_retryTimer != null || _attemptSerial != null) return;
    // Ignore a late attach failure even during the backoff.
    _mediaSerial++;
    _failure = failure;
    _invalidateInput();
    if (!_visible) {
      // Never reconnect a hidden viewer; resuming acts on this.
      _stoppedWhileHidden = failure.code;
      _publishSession();
      return;
    }
    final now = _now();
    if (now.difference(_failingSince ??= now) >= _retryWindow) {
      // Nothing came back by itself: say why, and leave the next try to
      // the user.
      _endSession(DesktopEndReason.unreachable, failure);
      return;
    }
    _reconnectAttempt++;
    final serial = _serial;
    if (immediate) {
      unawaited(_attempt(serial));
      return;
    }
    final delay = Duration(
      seconds: _backoffSeconds[math.min(_reconnectAttempt - 1, 4)],
    );
    _retryAt = now.add(delay);
    _retryTimer = Timer(delay, () {
      _retryTimer = null;
      _retryAt = null;
      unawaited(_attempt(serial));
    });
    _publishSession();
    _schedulePolling();
  }

  void _cancelRetry() {
    _retryTimer?.cancel();
    _retryTimer = null;
    _retryAt = null;
  }

  /// A new run: on a connect, a live picture, a disconnect, or a retry after
  /// the end.
  void _resetRetries() {
    _reconnectAttempt = 0;
    _protocolStops = 0;
    _failingSince = null;
  }

  void _handleStop(String code, String message, {bool resumed = false}) {
    if (_stopHandled) return;
    _stopHandled = true;
    final failure = DesktopFailure(code, message);
    if (code == 'protocol' && ++_protocolStops > _protocolRetryLimit) {
      // A deterministic parse failure must not loop.
      _endSession(DesktopEndReason.failed, DesktopFailure('PROTOCOL', message));
    } else if (code == 'protocol' || _retryableStops.contains(code)) {
      // A frozen app finds its session closed by the host: reconnect at
      // once rather than after a backoff (R13).
      _scheduleReconnect(
        failure,
        immediate: resumed && (code == 'transport' || code == 'timeout'),
      );
    } else if (code != 'decoder_failed' || !_fallBackFromH265()) {
      _endSession(_endReason(code), failure);
    }
  }

  /// D5: this device failed to decode the session's H.265. H.265 is not
  /// offered again this run, and the session connects again at once, on
  /// H.264; only a failure there reaches the user. False for any other
  /// codec.
  bool _fallBackFromH265() {
    if (_media?.codec != 'h265') return false;
    _decoders.value = (_decoders.value ?? unprobedDesktopDecoders)
        .withoutH265();
    _reconnectNow();
    return true;
  }

  /// Connects the session's computer again at once, keeping its picture,
  /// the control choice and the preset: for what only a new session
  /// carries (resolution, frame rate, codec), or a codec that failed. A run
  /// of failures starts over. An ended session takes the change at its
  /// next connect.
  void _reconnectNow() {
    if (_disposed || !_sessionActive) return;
    _cancelRetry();
    _resetRetries();
    _failure = null;
    _stoppedWhileHidden = null;
    unawaited(_attempt(++_serial));
  }

  /// The decoders the first connect probes; later ones reuse the answer
  /// ([decoders]) without waiting. Until a probe that has not answered
  /// within [_decoderProbeBound] (a wedged driver) does, attempts offer what
  /// an unanswered probe stands for ([unprobedDesktopDecoders]: H.264 alone
  /// on Android, no native decoder elsewhere) and none waits again; the
  /// platform is asked once, and its answer, however late, is kept.
  Future<DesktopDecoders> _probeDecoders() => _probing ??= _api
      .decoders()
      .catchError((Object _) => unprobedDesktopDecoders)
      .then((probed) {
        if (_disposed) return probed;
        return _decoders.value ??= probed;
      })
      .timeout(_decoderProbeBound, onTimeout: () => unprobedDesktopDecoders);

  /// D6, and what this computer answered: H.265 is offered when the device
  /// would offer it and the computer has not declined it.
  bool _offersH265(DesktopDecoders? decoders, DesktopTarget target) =>
      !_h265Declined && (decoders?.offersH265(target) ?? false);

  /// D7: a session at [r] (null: the default) would decode here at its own
  /// size, judged by the codec it would carry — H.265 where it would be
  /// offered, else H.264 — and by the remote display once it is known.
  /// Before the probe has answered, every size.
  bool decodes(DesktopResolution? r) {
    final decoders = _decoders.value;
    if (decoders == null) return true;
    return decoders.decodes(
      r,
      _target?.codec ?? DesktopCodecPreference.auto,
      h265Declined: _h265Declined,
      display: _remoteDisplay(),
    );
  }

  /// The largest picture of the decoder a session here is fitted inside
  /// (D7): what the default is limited to where [decodes] says it does not
  /// fit. Null for JPEG.
  DesktopDecoderLimit? decoderLimit() => _decoders.value?.limitFor(
    _target?.codec ?? DesktopCodecPreference.auto,
    h265Declined: _h265Declined,
  );

  (int, int)? _remoteDisplay() {
    final geometry = _geometry.value;
    return geometry == null
        ? null
        : (geometry.displayWidth, geometry.displayHeight);
  }

  void _pollStatus({bool resumed = false}) {
    if (_disposed || !_sessionActive) return;
    DesktopViewerStatus? status;
    try {
      status = _api.viewerStatus(local: _localDisplay());
    } catch (_) {
      return;
    }
    if (_attemptSerial != null) {
      if (status?.state == 'connecting') _setup = _setupFor(status!.stage);
      _publishSession();
      return;
    }
    if (_retryTimer != null || _media == null) {
      _publishSession();
      return;
    }
    _status = status;
    if (status == null) {
      _handleStop('transport', 'The viewer closed', resumed: resumed);
      _publishSession();
      return;
    }
    if (status.access case final access?) {
      if (access.revision >= (_confirmed?.revision ?? 0)) _confirmed = access;
      if (_takeControlAt case final revision?
          when access.revision >= revision) {
        if (access.revision == revision &&
            access.holdsControl &&
            status.controlAllowed) {
          _controlWanted = true;
          _controlSuppressed = false;
          _cancelControlCooldown();
          _takeControlAt = null;
        } else if (access.revision > revision ||
            access.owner != access.participant) {
          _takeControlAt = null;
        }
      }
    }
    if (!status.controlling) _controlSuppressed = false;
    _applyGeometry(status);
    _quality.value = status.quality;
    if (_pictureStalled(status)) {
      _scheduleReconnect(DesktopFailure('timeout', 'No picture for 5 s'));
      return;
    }
    switch (status.state) {
      case 'stopped':
        _handleStop(
          status.reason ?? 'transport',
          status.message,
          resumed: resumed,
        );
      case 'connecting':
        _setup = _setupFor(status.stage);
      case 'streaming':
        if (status.presentedFrameId == null) {
          _setup = DesktopSetupStep.firstPicture;
        } else {
          _hasPicture = true;
        }
        if (_phase() == DesktopPhase.live) {
          _resetRetries();
          _failure = null;
          _setup = null;
        }
        _maybeRequestControl(status);
        _reapplyFitLocal(status);
    }
    _sampleStats(status);
    _publishSession();
  }

  /// Called only after connect succeeded. Until a frame is shown, video
  /// age can be absent or stay near zero while the decoder drops every unit.
  bool _pictureStalled(DesktopViewerStatus status) {
    if (!_visible ||
        status.paused ||
        status.decoderState == 'failed' ||
        (status.state != 'streaming' && status.state != 'connecting')) {
      _firstPictureSince = null;
      return false;
    }
    if (status.presentedFrameId == null) {
      final now = _now();
      return now.difference(_firstPictureSince ??= now).inMilliseconds >=
          _noVideoReconnectMs;
    }
    _firstPictureSince = null;
    return status.state == 'streaming' &&
        (status.lastVideoAgeMs ?? 0) >= _noVideoReconnectMs;
  }

  /// R19: a computer that keeps Fit local gets it again each time this
  /// viewer gains control, once the host's modes say what fits. Each gain
  /// is answered once, whatever the computer keeps: a choice made since is
  /// the user's ([setDisplayMode]), never sent again from here, even while
  /// the host has not yet shown it.
  void _reapplyFitLocal(DesktopViewerStatus status) {
    if (!_controlWanted ||
        !status.controlling ||
        status.access?.collaboration != null) {
      _fitLocalDue = true;
      return;
    }
    final modes = status.modes;
    if (!_fitLocalDue || modes == null) return;
    _fitLocalDue = false;
    if (_target?.fitLocal != true) return;
    final local = _localDisplay();
    final fit = modes.fitLocal;
    if (local == null || fit == null || fit == modes.current) return;
    try {
      _api.setDisplayMode(DisplayModeTarget.fitLocal(local));
    } on DesktopCallException {
      // Refused or not offered now: the next gain tries again.
    }
  }

  static DesktopSetupStep _setupFor(String? stage) => switch (stage) {
    'identity' => DesktopSetupStep.verifying,
    'authorizing' => DesktopSetupStep.authorizing,
    _ => DesktopSetupStep.finding,
  };

  /// Only ask on an authorized, visible presentation. An observer's
  /// explicit request to the owner is a separate operation ([askOwner]).
  void _maybeRequestControl(DesktopViewerStatus status) {
    if (!_visible ||
        !_controlWanted ||
        !status.controlAllowed ||
        status.paused ||
        status.controlling ||
        _controlSuppressed ||
        !status.fresh) {
      return;
    }
    final issue = _controlIssue(status);
    if (issue != null && _lastRefusal != (status.generation, status.reason)) {
      _lastRefusal = (status.generation, status.reason);
      _invalidateInput();
      _startControlCooldown(const Duration(seconds: 3));
      return;
    }
    if (_controlCooldown != null) return;
    _startControlCooldown(
      issue == null ? _controlRetry : const Duration(seconds: 3),
    );
    try {
      _api.control(true);
    } catch (_) {
      // Asked again after the cooldown.
    }
  }

  DesktopControlIssue? _controlIssue(DesktopViewerStatus? status) {
    if (!_controlWanted ||
        status == null ||
        !status.controlAllowed ||
        status.controlling) {
      return null;
    }
    return switch (status.reason) {
      'input_failed' => DesktopControlIssue.inputFailed,
      'control_denied' => DesktopControlIssue.unavailable,
      _ => null,
    };
  }

  void _startControlCooldown(Duration delay) {
    _controlCooldown?.cancel();
    _controlCooldown = Timer(delay, () => _controlCooldown = null);
  }

  void _cancelControlCooldown() {
    _controlCooldown?.cancel();
    _controlCooldown = null;
    _lastRefusal = null;
  }

  /// At most once a second, while [stats] has listeners (D14).
  void _sampleStats(DesktopViewerStatus status) {
    if (!_statsDue || !_stats.listened) return;
    _statsDue = false;
    _stats.value = status.stats;
  }

  DesktopPhase _phase() {
    if (_target == null) return DesktopPhase.idle;
    if (_identityChanged) return DesktopPhase.identityChanged;
    if (_end != null) return DesktopPhase.ended;
    if (_retryTimer != null) return DesktopPhase.reconnecting;
    if (_attemptSerial != null) return DesktopPhase.connecting;
    if (!_visible) return DesktopPhase.paused;
    final status = _status;
    if (status == null || _media == null) return DesktopPhase.connecting;
    return switch (status.state) {
      'connecting' => DesktopPhase.connecting,
      'capture_unavailable' => DesktopPhase.waitingForDesktop,
      'paused' => DesktopPhase.paused,
      'stopped' => DesktopPhase.reconnecting,
      _ when status.presentedFrameId == null => DesktopPhase.connecting,
      _
          when status.decoderState == 'recovering' ||
              (!status.fresh &&
                  status.lastVideoAgeMs != null &&
                  status.lastVideoAgeMs! < 1000) =>
        DesktopPhase.recovering,
      _ => DesktopPhase.live,
    };
  }

  void _publishSession() {
    if (_disposed) return;
    final phase = _phase();
    final connected =
        _media != null && _attemptSerial == null && _retryTimer == null;
    final status = connected ? _status : null;
    final path = status?.stats.path;
    _session.value = DesktopSessionView(
      target: _target,
      access: _confirmed ?? status?.access,
      management: _management,
      phase: phase,
      setup: switch (phase) {
        DesktopPhase.connecting => _setup,
        DesktopPhase.ended ||
        DesktopPhase.identityChanged when !_hasPicture => _setup,
        _ => null,
      },
      reconnectAttempt: _reconnectAttempt,
      retryAt: _retryAt,
      end: _end,
      failure: _failure,
      controlAllowed: status?.controlAllowed ?? false,
      controlWanted: _controlWanted && (status?.controlAllowed ?? false),
      controlIssue: _controlIssue(status),
      controlling:
          _controlWanted &&
          (status?.controlAllowed ?? false) &&
          (status?.controlling ?? false) &&
          !_controlSuppressed,
      fresh: status?.fresh ?? false,
      secureDesktop: status?.secureDesktop ?? false,
      hasPicture: _hasPicture,
      paused: _target != null && (_nativePaused || !_visible),
      path: path == null || path.isEmpty ? null : path,
      hostOs: status?.hostOs,
      notice: status?.notice,
      capabilities: status?.capabilities ?? const [],
      displayModes: status?.modes,
      displays: status?.displays ?? const [],
      display: status?.display,
    );
    final session = _session.value;
    if (session.inputLive != _wasLive) {
      _wasLive = session.inputLive;
      final geometry = _geometry.value;
      if (_wasLive) {
        _resendKept();
      } else if (session.controlling && geometry != null) {
        // Only the picture went stale: the newest move waits for the next
        // fresh one.
        final move = _takeMove()?.single;
        _invalidateInput();
        if (move is DesktopMove) _keep(move, geometry.epoch);
      } else {
        _invalidateInput();
      }
    }
  }

  bool _wasLive = false;

  // ---------------------------------------------------------------- view

  DesktopView? _readLeaf() {
    try {
      return _api.view();
    } catch (_) {
      return null;
    }
  }

  /// The leaf runs every rendered frame, from a 16 ms timer, and as the
  /// move gate closes, at most every 4 ms while this viewer moves the
  /// pointer: a hover draws no frame where the cursor layer paints nothing,
  /// and the shape the host gives the pointer for the move must not wait
  /// for the timer. A report that moves [cursor] repaints it, and asks for
  /// the frame that draws it. Peer pointers are read at the display's rate
  /// while they move: a read that finds them moved, the timer's too, asks
  /// for a frame, whose read asks for the next while they keep moving, and
  /// one that finds them still asks for none. A change of generation,
  /// state or flags re-reads the status, which publishes it.
  void _acceptView(DesktopView? view, {required bool inFrame}) {
    final previous = _view;
    _view = view;
    _publishActivity(view);
    final cursor = _publishCursor();
    final peers = _publishPeerCursors();
    final shape = _publishShape(view);
    // After paint a repaint asks for no frame: ask for the one that draws
    // the new cursor.
    if (peers || (inFrame && (cursor || shape))) {
      SchedulerBinding.instance.scheduleFrame();
    }
    if (view == null) return;
    if (_keptMove != null &&
        view.fresh &&
        view.presentedFrameId != _keptAtFrame) {
      _resendKept();
    }
    final structural =
        previous == null ||
        previous.generation != view.generation ||
        previous.state != view.state ||
        previous.controlling != view.controlling ||
        previous.controlAllowed != view.controlAllowed ||
        previous.secureDesktop != view.secureDesktop ||
        previous.fresh != view.fresh ||
        previous.paused != view.paused ||
        previous.displayWidth != view.displayWidth ||
        previous.displayHeight != view.displayHeight ||
        previous.videoWidth != view.videoWidth ||
        previous.videoHeight != view.videoHeight ||
        (previous.presentedFrameId == 0) != (view.presentedFrameId == 0);
    if (structural) {
      if (inFrame) {
        SchedulerBinding.instance.addPostFrameCallback((_) => _pollStatus());
      } else {
        _pollStatus();
      }
    }
  }

  /// Normalises the last leaf read against [geometry], the one place the
  /// host's cursor meets the display it moves on, and reports it to
  /// [cursor]: null while hidden, unknown, of another generation than
  /// [geometry], or not yet reported by this connection. True when what
  /// [cursor] draws changed.
  bool _publishCursor() {
    final view = _view, g = _geometry.value;
    final agent = _agent.value?.point;
    // Draw a single arrow at the shared system cursor. Never suppress
    // local control or hide a pointer that has since moved elsewhere.
    var covered = false;
    if (!_session.value.controlling && view != null) {
      covered =
          agent != null && agent.x == view.cursorX && agent.y == view.cursorY;
      final members = _operators.value?.members;
      if (members != null) {
        for (final member in members) {
          final point = member.point;
          if (point != null &&
              point.x == view.cursorX &&
              point.y == view.cursorY) {
            covered = true;
            break;
          }
        }
      }
    }
    final report =
        view == null ||
            covered ||
            g == null ||
            !view.cursorVisible ||
            view.generation != g.generation ||
            g.displayWidth <= 0 ||
            g.displayHeight <= 0
        ? null
        : Offset(
            (view.cursorX / g.displayWidth).clamp(0.0, 1.0),
            (view.cursorY / g.displayHeight).clamp(0.0, 1.0),
          );
    return _cursor._onReport(
      report,
      g,
      controlling: _session.value.controlling,
    );
  }

  static bool _onDisplay(AgentPoint? point, DesktopGeometry geometry) =>
      point == null ||
      (point.width == geometry.displayWidth &&
          point.height == geometry.displayHeight &&
          point.x >= 0 &&
          point.x < point.width &&
          point.y >= 0 &&
          point.y < point.height);

  void _publishActivity(DesktopView? view) {
    final geometry = _geometry.value;
    if (view == null ||
        geometry == null ||
        view.agentSeq == 0 ||
        view.generation != geometry.generation ||
        view.secureDesktop ||
        !view.fresh ||
        view.paused ||
        _nativePaused) {
      _agent.value = null;
      _operators.value = null;
      return;
    }
    // The top bit marks a complete list. The lower bits identify one
    // local delivery, including changes to our own participant number.
    if (view.agentSeq & 0x80000000 != 0) {
      _agent.value = null;
      if (_operators.value?.seq == view.agentSeq &&
          _operators.value?.generation == view.generation) {
        return;
      }
      try {
        final next = _api.operators(view.generation, view.agentSeq);
        if (next != null) {
          for (final member in next.members) {
            if (!_onDisplay(member.point, geometry) ||
                !_onDisplay(member.activity?.point, geometry)) {
              _operators.value = null;
              return;
            }
          }
        }
        _operators.value = next;
      } catch (_) {
        _operators.value = null;
      }
      return;
    }
    _operators.value = null;
    if (_agent.value?.seq == view.agentSeq &&
        _agent.value?.generation == view.generation) {
      return;
    }
    try {
      final activity = _api.agentActivity(view.generation, view.agentSeq);
      _agent.value = _onDisplay(activity?.point, geometry) ? activity : null;
    } catch (_) {
      // A new sample can supersede the leaf before this read.
      _agent.value = null;
    }
  }

  int _peerCursorSeq = -1;
  int _peerCursorGen = -1;
  int _peerCursorW = 0;
  int _peerCursorH = 0;

  void _resetPeerCursors() {
    _agent.value = null;
    _operators.value = null;
    _peerCursorSeq = -1;
    _peerCursorGen = -1;
    _peerCursorW = 0;
    _peerCursorH = 0;
    if (_peerCursors.value.isNotEmpty) {
      _peerCursors.value = const [];
    }
  }

  bool _publishPeerCursors() {
    final view = _view, g = _geometry.value;
    if (view == null ||
        g == null ||
        view.paused ||
        view.secureDesktop ||
        view.agentSeq & 0x80000000 != 0 ||
        view.peerCursors.isEmpty ||
        view.generation != g.generation ||
        g.displayWidth <= 0 ||
        g.displayHeight <= 0) {
      _peerCursorSeq = -1;
      if (_peerCursors.value.isEmpty) return false;
      _peerCursors.value = const [];
      return true;
    }
    if (view.peerCursorSeq == _peerCursorSeq &&
        g.generation == _peerCursorGen &&
        g.displayWidth == _peerCursorW &&
        g.displayHeight == _peerCursorH) {
      return false;
    }
    _peerCursorSeq = view.peerCursorSeq;
    _peerCursorGen = g.generation;
    _peerCursorW = g.displayWidth;
    _peerCursorH = g.displayHeight;
    final next = <PeerCursorPoint>[
      for (final peer in view.peerCursors)
        PeerCursorPoint(
          color: peer.color & 3,
          position: Offset(
            (peer.x / g.displayWidth).clamp(0.0, 1.0),
            (peer.y / g.displayHeight).clamp(0.0, 1.0),
          ),
        ),
    ];
    if (listEquals(_peerCursors.value, next)) return false;
    _peerCursors.value = next;
    return true;
  }

  /// The shapes the view named, the latest last, at most [_shapeCache]: a
  /// pointer that goes back and forth between shapes the host defined
  /// decodes each once. They are kept by content, never by number: once the
  /// Rust viewer's counter has gone round, a number names another
  /// definition. Only [_shapeNumber], the number last asked for, keeps its
  /// definition until the next is asked for.
  final _shapes = <DesktopPointerShape>[];
  int _shapeNumber = 0;
  static const _shapeCache = 16;

  /// Gives [cursor] the shape [view] names, fetching its definition when
  /// the number changes. True when [cursor]'s shape changed.
  bool _publishShape(DesktopView? view) {
    if (view == null || view.cursorShape == _shapeNumber) return false;
    final number = _shapeNumber = view.cursorShape;
    if (number == 0) {
      final changed = _cursor.shape != null;
      _cursor._setShape(null);
      return changed;
    }
    DesktopCursorShape? fetched;
    try {
      fetched = _api.cursorShape(number);
    } catch (_) {
      fetched = null;
    }
    // Replaced since: a later view names its successor.
    final definition = fetched;
    if (definition == null) return false;
    final at = _shapes.indexWhere((held) => held.definition.sameAs(definition));
    final DesktopPointerShape shape;
    if (at >= 0) {
      shape = _shapes.removeAt(at);
    } else {
      shape = DesktopPointerShape(definition);
      unawaited(_decodeShape(shape));
    }
    _shapes.add(shape);
    while (_shapes.length > _shapeCache) {
      _disposeImageLater(_shapes.removeAt(0)._image);
    }
    _cursor._setShape(shape);
    return true;
  }

  /// A new Rust viewer: its numbers name other definitions.
  void _forgetShapes() {
    for (final shape in _shapes) {
      _disposeImageLater(shape._image);
    }
    _shapes.clear();
    _shapeNumber = 0;
    _cursor._setShape(null);
  }

  /// [shape]'s bitmap as an image: premultiplied, as the engine takes it.
  Future<void> _decodeShape(DesktopPointerShape shape) async {
    final d = shape.definition;
    final pixels = Uint8List.fromList(d.rgba);
    for (var i = 0; i + 3 < pixels.length; i += 4) {
      final alpha = pixels[i + 3];
      if (alpha == 255) continue;
      for (var c = i; c < i + 3; c++) {
        pixels[c] = pixels[c] * alpha ~/ 255;
      }
    }
    final decoded = Completer<ui.Image>();
    ui.decodeImageFromPixels(
      pixels,
      d.width,
      d.height,
      ui.PixelFormat.rgba8888,
      decoded.complete,
    );
    final image = await decoded.future;
    if (_disposed || !_shapes.any((held) => identical(held, shape))) {
      image.dispose();
      return;
    }
    shape._image = image;
    _cursor._decoded(shape);
  }

  int _geometryEpoch = 0;

  void _applyGeometry(DesktopViewerStatus status) {
    final display = status.display;
    if (status.generation <= 0 || display == null) return;
    final current = _geometry.value;
    final moved =
        current == null ||
        current.generation != status.generation ||
        current.displayWidth != display.width ||
        current.displayHeight != display.height;
    final next = DesktopGeometry(
      epoch: moved ? ++_geometryEpoch : current.epoch,
      generation: status.generation,
      displayWidth: display.width,
      displayHeight: display.height,
      videoWidth: status.videoWidth > 0
          ? status.videoWidth
          : current?.videoWidth ?? display.width,
      videoHeight: status.videoHeight > 0
          ? status.videoHeight
          : current?.videoHeight ?? display.height,
    );
    if (next == current) return;
    if (moved) _invalidateInput();
    _geometry.value = next;
    _publishCursor();
    _publishPeerCursors();
    _publishPicture();
  }

  /// A reconnect keeps the picture's size but no input from before it.
  void _bumpGeometry() {
    final current = _geometry.value;
    if (current == null) return;
    _geometry.value = DesktopGeometry(
      epoch: ++_geometryEpoch,
      generation: current.generation,
      displayWidth: current.displayWidth,
      displayHeight: current.displayHeight,
      videoWidth: current.videoWidth,
      videoHeight: current.videoHeight,
    );
  }

  // ------------------------------------------------------- pause, resume

  void _pauseNative() {
    _agent.value = null;
    _operators.value = null;
    if (_media == null || _nativePaused) return;
    _nativePaused = true;
    try {
      _api.pause();
    } catch (_) {
      // A stopped viewer needs no pause.
    }
  }

  void _onHidden() {
    _firstPictureSince = null;
    _pauseNative();
    // The host revoked control when it paused; nothing queued survives.
    if (_media != null) _controlSuppressed = true;
    _invalidateInput();
    if (_retryTimer != null) {
      _cancelRetry();
      _stoppedWhileHidden = _failure?.code ?? 'transport';
    }
    // Nothing retries while hidden: a run's window starts again when the
    // viewer shows.
    _failingSince = null;
  }

  void _onVisible() {
    if (_media != null && _nativePaused) {
      _nativePaused = false;
      try {
        _api.resume();
      } catch (_) {
        // The status read below finds out why.
      }
    }
    final stopped = _stoppedWhileHidden;
    _stoppedWhileHidden = null;
    if (stopped != null) {
      _scheduleReconnect(
        _failure ?? DesktopFailure(stopped, ''),
        immediate: stopped == 'transport' || stopped == 'timeout',
      );
    } else {
      _pollStatus(resumed: true);
    }
  }

  // --------------------------------------------------------------- media

  DesktopVideoTexture? _texture;
  int _mediaSerial = 0;
  StreamSubscription<DesktopJpegFrame>? _jpeg;

  /// The decoder's last read, which the next one is measured against.
  ({DesktopVideoTexture texture, Map<String, Object?> stats, DateTime at})?
  _decoderRead;

  Future<void> _readDecoder() async {
    final texture = _texture;
    // A read belongs to the timer that made it: one that answers after its
    // timer stopped, even if another has started since, is not measured
    // against the new timer's reads.
    final timer = _decoderTimer;
    if (texture == null || timer == null) return;
    final Map<String, Object?> stats;
    try {
      stats = await texture.stats();
    } catch (_) {
      return;
    }
    if (_disposed || !identical(_decoderTimer, timer)) return;
    final at = _now();
    final last = _decoderRead;
    _decoderRead = (texture: texture, stats: stats, at: at);
    if (last == null || !identical(last.texture, texture)) return;
    _decoder.value = DesktopDecoderStats.between(
      last.stats,
      stats,
      at.difference(last.at),
    );
  }

  Future<void> _attachMedia(DesktopSession session, int media) async {
    if (session.codec == 'jpeg') {
      _jpeg = _api
          .jpegFrames(session.videoSource)
          .listen(_onJpeg, onError: (Object _) {});
      return;
    }
    var texture = _texture;
    if (texture == null) {
      final created = await _textures(instanceToken: _api.instanceToken());
      if (_disposed || media != _mediaSerial) {
        // Disconnected or retried while the texture was created.
        unawaited(created.dispose().catchError((Object _) {}));
        return;
      }
      _texture = texture = created;
    }
    await texture.attach(session.videoSource);
    if (_disposed || media != _mediaSerial) return;
    _publishPicture();
  }

  /// Stops consuming JPEG pictures. Nothing waits for the cancellation: the
  /// worker detaches once its source closes.
  void _cancelJpeg() {
    final jpeg = _jpeg;
    _jpeg = null;
    unawaited(jpeg?.cancel());
  }

  /// Greys the picture where the runner presents it itself
  /// ([DesktopPicture.platformViewType], [DesktopPicture.plane]), which no
  /// Flutter filter reaches: the viewer's grey still asks. Nothing for a
  /// texture, a JPEG picture or none.
  Future<void> greyPicture(bool on) async {
    final texture = _texture;
    if (texture == null ||
        (texture.platformViewType == null && !texture.plane)) {
      return;
    }
    try {
      await texture.grey(on);
    } catch (_) {
      // A disposed or failed presenter has no picture to grey.
    }
  }

  /// Places the runner's plane ([DesktopPicture.plane]) where the viewer
  /// left the hole for texture [textureId]'s picture; nothing once that
  /// texture is gone, or for any other.
  Future<void> placePicture(int textureId, VideoPlacement placement) async {
    final texture = _texture;
    if (texture == null || !texture.plane || texture.textureId != textureId) {
      return;
    }
    try {
      await texture.place(placement);
    } catch (_) {
      // A disposed or failed plane has nothing to place.
    }
  }

  /// How much the runner sharpens texture [textureId]'s picture while it
  /// shows it enlarged ([DesktopPicture.enhances]); nothing once that
  /// texture is gone, for any other, or where the runner cannot.
  Future<void> enhancePicture(int textureId, PictureEnhancement level) async {
    final texture = _texture;
    if (texture == null ||
        !texture.enhances ||
        texture.textureId != textureId) {
      return;
    }
    try {
      await texture.enhance(level);
    } catch (_) {
      // A disposed or failed presenter keeps its picture as it is.
    }
  }

  /// Drops the texture and picture: the next picture is another target's.
  void _releaseMedia() {
    _mediaSerial++;
    final texture = _texture;
    _texture = null;
    if (texture != null) {
      unawaited(texture.dispose().catchError((Object _) {}));
    }
    _disposeImageLater(_jpegImage.value);
    _jpegImage.value = null;
    _picture.value = null;
    _geometry.value = null;
  }

  void _publishPicture() {
    if (_disposed) return;
    final geometry = _geometry.value;
    final texture = _texture;
    final image = _jpegImage.value;
    if (texture != null) {
      final width = geometry?.videoWidth ?? 16;
      final height = geometry?.videoHeight ?? 9;
      _picture.value = DesktopPicture(
        textureId: texture.textureId,
        platformViewType: texture.platformViewType,
        plane: texture.plane,
        enhances: texture.enhances,
        aspectRatio: width > 1 && height > 1 ? width / height : 16 / 9,
        // Between sessions, the last one's.
        codec: _media?.codec ?? _picture.value?.codec ?? 'h264',
      );
    } else if (image != null) {
      _picture.value = DesktopPicture(
        aspectRatio: image.width / image.height,
        codec: 'jpeg',
      );
    }
  }

  void _onJpeg(DesktopJpegFrame frame) {
    final subscription = _jpeg;
    if (subscription == null) return;
    // One picture at a time: the next is taken after this one is presented.
    subscription.pause();
    unawaited(_presentJpeg(frame, subscription, _serial));
  }

  Future<void> _presentJpeg(
    DesktopJpegFrame frame,
    StreamSubscription<DesktopJpegFrame> subscription,
    int serial,
  ) async {
    ui.Image? image;
    try {
      final buffer = await ui.ImmutableBuffer.fromUint8List(frame.bytes);
      final codec = await ui.instantiateImageCodecWithSize(
        buffer,
        getTargetSize: (width, height) {
          final scale = math.min(1.0, math.min(1600 / width, 1000 / height));
          return ui.TargetImageSize(
            width: math.max(1, (width * scale).round()),
            height: math.max(1, (height * scale).round()),
          );
        },
      );
      final info = await codec.getNextFrame();
      codec.dispose();
      image = info.image;
    } catch (_) {
      // A picture that does not decode is skipped; Rust's recovery asks the
      // host for a keyframe.
    }
    final current =
        !_disposed && serial == _serial && identical(_jpeg, subscription);
    if (!current || image == null) {
      image?.dispose();
      if (current) subscription.resume();
      return;
    }
    _disposeImageLater(_jpegImage.value);
    _jpegImage.value = image;
    _publishPicture();
    SchedulerBinding.instance.addPostFrameCallback((_) {
      if (_disposed || serial != _serial || !identical(_jpeg, subscription)) {
        return;
      }
      try {
        _api.presentedJpeg(frame.consumer, frame.generation, frame.frameId);
      } catch (_) {
        // A closed consumer ends with its session.
      }
      _hasPicture = true;
      _publishSession();
      subscription.resume();
    });
    SchedulerBinding.instance.scheduleFrame();
  }

  void _disposeImageLater(ui.Image? image) {
    if (image == null) return;
    // RawImage holds its own clone; this handle can go after the frame.
    SchedulerBinding.instance.addPostFrameCallback((_) => image.dispose());
  }

  // ----------------------------------------------------------- lifecycle

  Future<void> _disconnectNative() {
    final running = _nativeDisconnect;
    if (running != null) return running;
    late final Future<void> disconnecting;
    disconnecting = _api.disconnect().catchError((Object _) {}).whenComplete(
      () {
        if (identical(_nativeDisconnect, disconnecting)) {
          _nativeDisconnect = null;
        }
      },
    );
    return _nativeDisconnect = disconnecting;
  }

  /// Ends the session. With [snapshotPath] and a fresh picture, it first
  /// writes a thumbnail, bounded to 300 ms; it never blocks on it.
  Future<void> disconnect({String? snapshotPath}) {
    if (_disposed) return Future.value();
    viewerExchange.reset();
    final fresh = _session.value.fresh;
    final texture = _texture;
    final image = _jpegImage.value;
    _serial++;
    _target = null;
    _resetManagement();
    _attemptSerial = null;
    _cancelRetry();
    _media = null;
    _status = null;
    _view = null;
    _setup = null;
    _end = null;
    _failure = null;
    _identityChanged = false;
    _hasPicture = false;
    _stopHandled = false;
    _resetRetries();
    _controlWanted = false;
    _controlSuppressed = false;
    _cancelControlCooldown();
    _nativePaused = false;
    _stoppedWhileHidden = null;
    _invalidateInput();
    _mediaSerial++;
    _texture = null;
    _jpegImage.value = null;
    _picture.value = null;
    _geometry.value = null;
    _resetPeerCursors();
    _stats.value = DesktopStats.none;
    _publishSession();
    _schedulePolling();
    _cancelJpeg();
    final previous = _closing;
    late final Future<void> closing;
    closing =
        () async {
          await previous;
          if (snapshotPath != null && fresh) {
            await _capture(texture, image, snapshotPath);
          }
          await _disconnectNative();
          try {
            await texture?.dispose();
          } catch (_) {
            // The texture is gone either way.
          }
          _disposeImageLater(image);
        }().whenComplete(() {
          if (identical(_closing, closing)) _closing = null;
        });
    return _closing = closing;
  }

  /// Writes the current picture to [path] (D23): the native snapshot, or the
  /// JPEG picture as PNG. False when there is none or it took over 300 ms.
  Future<bool> capturePicture(String path) =>
      _capture(_texture, _jpegImage.value, path);

  Future<bool> _capture(
    DesktopVideoTexture? texture,
    ui.Image? image,
    String path,
  ) async {
    try {
      if (texture != null) {
        return await texture
            .snapshot(path)
            .timeout(_snapshotBound, onTimeout: () => false);
      }
      if (image != null) {
        return await _writePng(
          image.clone(),
          path,
        ).timeout(_snapshotBound, onTimeout: () => false);
      }
    } catch (_) {
      // Best effort.
    }
    return false;
  }

  static Future<bool> _writePng(ui.Image image, String path) async {
    try {
      final data = await image.toByteData(format: ui.ImageByteFormat.png);
      if (data == null) return false;
      final temporary = File('$path.tmp');
      await temporary.writeAsBytes(data.buffer.asUint8List(), flush: true);
      await temporary.rename(path);
      return true;
    } catch (_) {
      return false;
    } finally {
      image.dispose();
    }
  }

  /// Retries now: a scheduled reconnect, or an ended session's target.
  /// An identity change never retries.
  void retryNow() {
    if (_disposed || _target == null || _identityChanged) return;
    if (_attemptSerial != null) return;
    if (_retryTimer != null) {
      _cancelRetry();
      unawaited(_attempt(_serial));
    } else if (_end != null) {
      _end = null;
      _failure = null;
      _resetRetries();
      unawaited(_attempt(_serial));
    }
  }

  double _refreshHz() => DisplayRefresh.flutterHz();

  // ------------------------------------------------- the window's display

  /// Stops following the window's display; null until the first connect.
  VoidCallback? _unwatchRefresh;

  /// The display rate the current Rust viewer was told last, the connect's
  /// included.
  double? _sentRefreshHz;
  bool _refreshReading = false, _refreshAgain = false;

  /// The window's display may have changed while no session could be told,
  /// during a connect: the connect reads it again once one can.
  bool _refreshMissed = false;

  /// The runner reads the window's display ([DesktopDecoders.windowRefresh]).
  bool _refreshFromRunner = false;

  /// From the first connect on, where the viewer follows its window's
  /// display: whenever that may have changed, it is read again, from the
  /// runner once a probe said it reads it.
  void _watchRefresh({required bool runner}) {
    if (!_displayRefresh.follows) return;
    if (_unwatchRefresh != null && runner == _refreshFromRunner) return;
    _unwatchRefresh?.call();
    _refreshFromRunner = runner;
    _unwatchRefresh = _displayRefresh.watch(
      () => unawaited(_followRefresh()),
      runner: runner,
    );
  }

  /// Reads the window's display rate, one read at a time, and offers it to
  /// the session; a change during a read reads again after it.
  Future<void> _followRefresh() async {
    if (_refreshReading) {
      _refreshAgain = true;
      return;
    }
    _refreshReading = true;
    try {
      do {
        _refreshAgain = false;
        if (_disposed) return;
        if (_media == null) {
          _refreshMissed = true;
          return;
        }
        _offerRefresh(await _displayRefresh.read(runner: _refreshFromRunner));
      } while (_refreshAgain);
    } finally {
      _refreshReading = false;
    }
  }

  /// Tells the session's viewer [hz] when that is not what it was told
  /// last (`display_refresh`).
  void _offerRefresh(double hz) {
    if (_disposed) return;
    if (_media == null) {
      _refreshMissed = true;
      return;
    }
    if (hz == _sentRefreshHz) return;
    try {
      _api.setDisplayRefresh(hz);
      _sentRefreshHz = hz;
    } catch (_) {
      // A stopped viewer needs no rate; the next connect reads it again.
    }
  }

  /// This computer's display in physical pixels, as Fit local fits it (R8);
  /// null where it cannot be read.
  DisplayMode? _localDisplay() {
    try {
      final views = ui.PlatformDispatcher.instance.views;
      if (views.isEmpty) return null;
      final size = views.first.display.size;
      return size.isEmpty
          ? null
          : DisplayMode(size.width.round(), size.height.round());
    } catch (_) {
      return null;
    }
  }

  // --------------------------------------------------------------- input

  int _inputEpoch = 0;

  /// The newest move not yet sent, with the input epoch it was sent in.
  (DesktopMove, int)? _pendingMove;

  /// The newest move refused because the picture was not fresh, or held
  /// back as it went stale, with the geometry epoch it belongs to. It goes
  /// with the next fresh picture, so the last position always reaches the
  /// host (D12). The release after a refused sequence keeps it; whatever
  /// else ends input drops it.
  (DesktopMove, int)? _keptMove;

  /// The presented frame the kept move was refused at: only a newer fresh
  /// one sends it again.
  int _keptAtFrame = 0;

  /// Running for 4 ms after a move went out; moves meanwhile coalesce.
  Timer? _moveGate;

  void _invalidateInput() {
    _inputEpoch++;
    _pendingMove = null;
    _keptMove = null;
    _moveGate?.cancel();
    _moveGate = null;
  }

  void _keep(DesktopMove move, int geometryEpoch) {
    _keptMove = (move, geometryEpoch);
    _keptAtFrame = _view?.presentedFrameId ?? 0;
  }

  /// The kept move goes, now that the picture is fresh again.
  void _resendKept() {
    final kept = _keptMove;
    // An open gate sends it with whatever waits behind it.
    if (kept == null || _moveGate != null || !_accepts(kept.$2)) return;
    _keptMove = null;
    if (_deliver([kept.$1])) _moveGate = Timer(_moveInterval, _flushMove);
  }

  /// Signal the request to the host without selecting control locally.
  void askOwner() {
    if (_disposed || _media == null || _status?.access?.role != 'observer') {
      return;
    }
    try {
      _api.control(true);
      _management = 'requested';
      _publishSession();
    } on DesktopCallException {
      _management = null;
    }
  }

  /// The user's choice between viewing and controlling. Control is asked
  /// for once the picture is fresh; ending it is immediate and local first.
  void control(bool enabled) {
    if (_disposed || _target == null) return;
    if (!enabled) _takeControlAt = null;
    _cancelControlCooldown();
    _controlWanted = enabled;
    _controlSuppressed = !enabled;
    if (!enabled) _invalidateInput();
    if (_media == null) {
      // Applied once connected.
      _publishSession();
      return;
    }
    if (!enabled) {
      try {
        _api.control(false);
      } catch (_) {
        // Ending control fails closed locally.
      }
    } else if (_status case final status?) {
      // An explicit retry need not wait for the previous refusal's timer.
      _lastRefusal = (status.generation, status.reason);
    }
    _pollStatus();
  }

  /// Releases every key and button held on the host.
  void release() {
    if (_disposed || _media == null) return;
    _invalidateInput();
    try {
      _api.release();
    } catch (_) {
      // Losing the session releases them anyway.
    }
  }

  void requestKeyframe() {
    if (_disposed || _media == null || !_visible) return;
    try {
      _api.requestKeyframe();
    } catch (_) {
      // Rate-limited or closed; the next request may pass.
    }
  }

  /// Locks the host (D17), as input: only while controlling.
  void lockRemote() {
    final geometry = _geometry.value;
    if (geometry == null) return;
    send(const DesktopInput.lock(), geometryEpoch: geometry.epoch);
  }

  /// Wakes a locked remote Mac display and enters its login password without
  /// needing a live video frame. Once unlocked, control is requested as soon
  /// as the first fresh frame arrives.
  bool unlockRemote(String password) {
    if (_disposed || _media == null || !_controlWanted || password.isEmpty) {
      return false;
    }
    try {
      _api.unlock(password);
      _controlWanted = true;
      _controlSuppressed = false;
      _publishSession();
      return true;
    } on DesktopCallException {
      return false;
    }
  }

  /// A live change: never reconnects (D12).
  void setQuality(DesktopQuality quality) {
    if (_disposed) return;
    _quality.value = quality;
    final target = _target;
    if (target != null) _target = target.copyWith(quality: quality);
    if (_media != null) {
      try {
        _api.setQuality(quality);
      } catch (_) {
        // The next connect applies it.
      }
    }
    _publishSession();
  }

  /// The encoded size's bound (D7), null for the default, fixed for a
  /// session: a change connects again at once.
  void setResolution(DesktopResolution? resolution) =>
      _setLimits(_target?.copyWith(resolution: (to: resolution)));

  /// The remote display's real mode (R8), live: never a reconnect, never
  /// the session's limits. The picture comes back at the new size; a host
  /// that refuses says so in a notice. A Fit local choice is asked for again
  /// whenever control is gained (R19); any other choice ends that. The mode
  /// asked for, or null when nothing was sent.
  DisplayMode? setDisplayMode(DisplayModeTarget target) {
    final current = _target;
    if (_disposed || !_sessionActive || current == null) return null;
    _target = current.copyWith(fitLocal: target.fitsLocal);
    // The user's choice answers this gain of control.
    _fitLocalDue = false;
    _publishSession();
    try {
      return _api.setDisplayMode(target);
    } on DesktopCallException {
      return null;
    }
  }

  /// Shares another of the remote computer's displays, by its id in
  /// [DesktopSessionView.displays], live: never a reconnect, never the
  /// session's limits. The picture comes back from that display, for every
  /// viewer of the computer; a host that refuses says so in a notice. False
  /// when nothing was sent.
  bool selectDisplay(int id) {
    if (_disposed || !_sessionActive) return false;
    try {
      _api.selectDisplay(id);
      return true;
    } on DesktopCallException {
      return false;
    }
  }

  /// This computer's display, which Fit local fits; null where unknown.
  DisplayMode? get localDisplay => _localDisplay();

  /// The frame rate's ceiling (D8), 0 for Auto, fixed for a session: a
  /// change connects again at once.
  void setMaxFps(int fps) => _setLimits(_target?.copyWith(maxFps: fps));

  void _setLimits(DesktopTarget? next) {
    if (_disposed || next == null || next == _target) return;
    _target = next;
    _publishSession();
    _reconnectNow();
  }

  /// The device's codec preference (D6), which a session takes at connect.
  /// It connects again at once only where the session would differ: H.265
  /// is offered now, or the session decodes H.265 and is not to.
  void setCodec(DesktopCodecPreference codec) {
    final target = _target;
    if (_disposed || target == null || target.codec == codec) return;
    final next = _target = target.copyWith(codec: codec);
    _publishSession();
    final offer = _offersH265(_decoders.value, next);
    if (offer == _offeredH265) return;
    // Offered and not taken (the host cannot encode it): nothing changes.
    if (!offer && _media?.codec == 'h264') return;
    _reconnectNow();
  }

  bool _accepts(int geometryEpoch) =>
      !_disposed &&
      _session.value.inputLive &&
      _geometry.value?.epoch == geometryEpoch;

  /// False when dropped: not live, or [geometryEpoch] is not the current
  /// one. Moves are coalesced to one per 4 ms; a pending or kept move goes
  /// before any other input.
  bool send(DesktopInput input, {required int geometryEpoch}) {
    if (!_accepts(geometryEpoch)) return false;
    if (input is DesktopMove) {
      if (_moveGate != null) {
        _pendingMove = (input, _inputEpoch);
        return true;
      }
      // Newer than any kept move.
      _keptMove = null;
      if (!_deliver([input])) return false;
      _moveGate = Timer(_moveInterval, _flushMove);
      return true;
    }
    return _deliver([...?_takeMove(), input]);
  }

  /// [inputs] go in one atomic, ordered batch, or not at all: on a refusal
  /// everything held is released, so no key stays down on the host (D16).
  /// A pending or kept move goes first, unless [inputs] start with a move.
  bool sendSequence(List<DesktopInput> inputs, {required int geometryEpoch}) {
    assert(inputs.isNotEmpty && inputs.length <= kSequenceMax);
    if (inputs.isEmpty || inputs.length > kSequenceMax) return false;
    if (!_accepts(geometryEpoch)) return false;
    final unsent = _takeMove();
    // A sequence that puts the pointer somewhere is newer than any move not
    // sent yet.
    final move = inputs.first is DesktopMove ? null : unsent;
    if (move != null && inputs.length == kSequenceMax) {
      if (!_deliver(move)) return false;
    }
    final batch = [
      if (move != null && inputs.length < kSequenceMax) ...move,
      ...inputs,
    ];
    if (_deliver(batch)) return true;
    // A refusal releases what the batch would have held, but the position it
    // carried is not held input: a move kept as not fresh still goes with
    // the next fresh picture (D12).
    final kept = _keptMove;
    release();
    if (kept != null) _keep(kept.$1, kept.$2);
    return false;
  }

  /// The newest move not sent yet: the pending one, else the kept one.
  List<DesktopInput>? _takeMove() {
    final pending = _pendingMove, kept = _keptMove;
    _pendingMove = null;
    _keptMove = null;
    if (pending != null && pending.$2 == _inputEpoch) return [pending.$1];
    return kept != null && kept.$2 == _geometry.value?.epoch ? [kept.$1] : null;
  }

  /// The gate closes: the newest move waiting behind it goes, and opens the
  /// gate again. The view leaf is read then too, once the move went (see
  /// [_acceptView]).
  void _flushMove() {
    _moveGate = null;
    final geometry = _geometry.value;
    final move = _takeMove();
    if (move != null &&
        geometry != null &&
        _accepts(geometry.epoch) &&
        _deliver(move)) {
      _moveGate = Timer(_moveInterval, _flushMove);
    }
    if (_viewPolling) _acceptView(_readLeaf(), inFrame: false);
  }

  /// Rust stamps the frame id and sequence; Dart names only the generation.
  /// `NOT_FRESH` drops the batch, but keeps its move for the next fresh
  /// picture; any other refusal ends control.
  bool _deliver(List<DesktopInput> inputs) {
    final geometry = _geometry.value;
    if (geometry == null) return false;
    try {
      _api.input(geometry.generation, [for (final i in inputs) i.toJson()]);
      return true;
    } on DesktopCallException catch (e) {
      if (e.code != 'NOT_FRESH') {
        _interruptInput();
      } else if (inputs.whereType<DesktopMove>().lastOrNull case final move?) {
        _keep(move, geometry.epoch);
      }
      return false;
    } catch (_) {
      _interruptInput();
      return false;
    }
  }

  /// Control is lost or congested: end it locally; queued input is never
  /// replayed.
  void _interruptInput() {
    _controlSuppressed = true;
    _invalidateInput();
    try {
      _api.control(false);
    } catch (_) {
      // Transport loss already released remote input.
    }
    _publishSession();
  }

  // ------------------------------------------------------------- dispose

  /// Quitting: ends this app's sessions so each far side hears why — a
  /// viewer of the in-app host is told `host_stopped`, and the host this app
  /// views sees a clean close. The service's background host is not this
  /// app's to stop. Bounded, so a wedged native call cannot hold the exit.
  Future<void> shutdown() async {
    // The session ends here, as on dispose: no status read may take the
    // closing viewer for a lost one, and no retry may connect again.
    _serial++;
    _target = null;
    _cancelRetry();
    _schedulePolling();
    try {
      await Future.wait([
        _disconnectNative(),
        _api.stopHost(onExit: true).catchError((Object _) {}),
      ]).timeout(_shutdownBound);
    } on TimeoutException {
      // Exit anyway: the far side then sees the transport close.
    }
  }

  void dispose() {
    if (_disposed) return;
    _cancelHostResume();
    _exchangeRetry?.cancel();
    sharing.removeListener(_onSharingPrefs);
    hostExchange.dispose();
    viewerExchange.dispose();
    agentExchange.dispose();
    _disposed = true;
    _serial++;
    _target = null;
    _cancelRetry();
    _cancelControlCooldown();
    _hostTimer?.cancel();
    _capabilityTimer?.cancel();
    _hostChangeRetry?.cancel();
    unawaited(_hostChanges?.cancel());
    _statusTimer?.cancel();
    _viewTimer?.cancel();
    _statsTimer?.cancel();
    _decoderTimer?.cancel();
    _moveGate?.cancel();
    _framed.remove(this);
    _lifecycle?.dispose();
    _unwatchRefresh?.call();
    _unwatchRefresh = null;
    unawaited(_jpeg?.cancel());
    _jpeg = null;
    final texture = _texture;
    _texture = null;
    if (texture != null) {
      unawaited(texture.dispose().catchError((Object _) {}));
    }
    _jpegImage.value?.dispose();
    for (final shape in _shapes) {
      shape._image?.dispose();
    }
    _shapes.clear();
    unawaited(shutdown());
    _hostView.dispose();
    _session.dispose();
    _geometry.dispose();
    _picture.dispose();
    _jpegImage.dispose();
    _stats.dispose();
    _decoder.dispose();
    _quality.dispose();
    _cursor.dispose();
    _agent.dispose();
    _operators.dispose();
    _peerCursors.dispose();
    _decoders.dispose();
  }
}

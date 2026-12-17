import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';

import '../../../common/l10n_extension.dart';
import '../../../shell/app_scope.dart';
import '../../../state/desktop_store.dart';
import '../../../state/remote_computers.dart'
    show ComputerPresence, listedPresence;
import '../../../theme/app_icons.dart';
import '../../../theme/fonts.dart';
import '../../../theme/motion.dart';
import '../../../theme/viewer_palette.dart';
import '../../../widgets/surfaces.dart' show confirmDestructive;
import '../remote_format.dart';
import 'remote_viewport.dart';
import 'viewer_menus.dart';
import 'viewer_toolbar.dart' show kToolbarInsetExpanded;

/// How long the control hint stays on screen.
const kHintDuration = Duration(seconds: 3);

/// What lies over the picture, by the session's phase (ui §7.3).
enum ViewerOverlayKind {
  none,
  connecting,
  connectRetry,
  retryWaiting,
  reconnecting,
  secureDesktop,
  waitingDesktop,
  recovering,
  identityChanged,
  ended,
}

@immutable
class ViewerOverlay {
  const ViewerOverlay(this.kind, {this.opaque = false, this.greyStill = false});

  final ViewerOverlayKind kind;

  /// Only once the session is dead: an identity change, or its end.
  final bool opaque;

  /// The last picture stands, greyed, while a reconnect is waited for.
  final bool greyStill;

  @override
  bool operator ==(Object other) =>
      other is ViewerOverlay &&
      other.kind == kind &&
      other.opaque == opaque &&
      other.greyStill == greyStill;
  @override
  int get hashCode => Object.hash(kind, opaque, greyStill);
}

/// Pure; the first match wins. Nothing opaque covers the picture while a
/// frame can still arrive: Android returns presentation credit only once
/// Flutter has consumed the texture, so a cover would stall the stream.
ViewerOverlay viewerOverlayFor(DesktopSessionView s) => switch (s.phase) {
  DesktopPhase.identityChanged => const ViewerOverlay(
    ViewerOverlayKind.identityChanged,
    opaque: true,
  ),
  DesktopPhase.ended => const ViewerOverlay(
    ViewerOverlayKind.ended,
    opaque: true,
  ),
  DesktopPhase.reconnecting =>
    s.hasPicture
        ? const ViewerOverlay(ViewerOverlayKind.retryWaiting, greyStill: true)
        : const ViewerOverlay(ViewerOverlayKind.connectRetry),
  DesktopPhase.connecting when s.reconnectAttempt > 0 =>
    s.hasPicture
        ? const ViewerOverlay(ViewerOverlayKind.reconnecting, greyStill: true)
        : const ViewerOverlay(ViewerOverlayKind.connectRetry),
  DesktopPhase.connecting => const ViewerOverlay(ViewerOverlayKind.connecting),
  DesktopPhase.waitingForDesktop => ViewerOverlay(
    s.secureDesktop
        ? ViewerOverlayKind.secureDesktop
        : ViewerOverlayKind.waitingDesktop,
  ),
  DesktopPhase.recovering ||
  DesktopPhase.paused => const ViewerOverlay(ViewerOverlayKind.recovering),
  DesktopPhase.live ||
  DesktopPhase.idle => const ViewerOverlay(ViewerOverlayKind.none),
};

/// The host shows this viewer its desktop but does not let it control.
bool showsViewOnly(DesktopSessionView s) =>
    s.target != null && !s.controlAllowed && s.connected;

/// The link as the toolbar's status chip and the touch quality button show
/// it: slow only while live, and the colour of its dot.
({bool degraded, Color dot}) viewerLink(DesktopSessionView s, DesktopStats st) {
  final live = s.phase == DesktopPhase.live;
  final degraded = live && st.degraded;
  return (
    degraded: degraded,
    dot: !live
        ? ViewerPalette.textQuiet
        : degraded
        ? ViewerPalette.caution
        : ViewerPalette.success,
  );
}

/// A ring that turns, in the viewer's signal blue.
class ViewerSpinner extends StatelessWidget {
  const ViewerSpinner({super.key, this.size = 16});

  final double size;

  @override
  Widget build(BuildContext context) => SizedBox.square(
    dimension: size,
    child: CircularProgressIndicator(
      strokeWidth: size >= 20 ? 2.5 : 2,
      color: ViewerPalette.signal,
      backgroundColor: Colors.white.withValues(alpha: 0.15),
      strokeCap: StrokeCap.round,
    ),
  );
}

/// A capsule button on the dark chrome: outlined, or filled white for the
/// card's one recommended action.
class ViewerButton extends StatelessWidget {
  const ViewerButton({
    super.key,
    required this.label,
    required this.onPressed,
    this.filled = false,
    this.height = 34,
  });

  final String label;
  final VoidCallback? onPressed;
  final bool filled;
  final double height;

  @override
  Widget build(BuildContext context) {
    final radius = BorderRadius.circular(height / 2);
    return Material(
      type: MaterialType.transparency,
      child: InkWell(
        onTap: onPressed,
        borderRadius: radius,
        hoverColor: filled
            ? Colors.black.withValues(alpha: 0.06)
            : Colors.white.withValues(alpha: 0.08),
        child: Ink(
          height: height,
          padding: const EdgeInsets.symmetric(horizontal: 14),
          decoration: BoxDecoration(
            color: filled ? Colors.white : null,
            borderRadius: radius,
            border: filled ? null : Border.all(color: ViewerPalette.outline),
          ),
          child: Center(
            widthFactor: 1,
            child: Text(
              label,
              maxLines: 1,
              style: TextStyle(
                fontSize: 13,
                fontWeight: filled ? FontWeight.w600 : FontWeight.w500,
                color: filled ? const Color(0xFF1D1D1F) : ViewerPalette.text,
              ),
            ),
          ),
        ),
      ),
    );
  }
}

/// A state card over the picture: connecting, waiting, ended.
class ViewerCard extends StatelessWidget {
  const ViewerCard({
    super.key,
    required this.title,
    this.leading,
    this.body,
    this.children = const [],
    this.actions = const [],
    this.width = 320,
    this.alert = false,
  });

  final String title;
  final Widget? leading;
  final String? body;
  final List<Widget> children;
  final List<Widget> actions;

  /// The most it takes; a narrow stage gets less.
  final double width;

  /// A security problem: the edge turns red.
  final bool alert;

  @override
  Widget build(BuildContext context) => Semantics(
    container: true,
    liveRegion: true,
    child: ConstrainedBox(
      constraints: BoxConstraints(maxWidth: width),
      child: DecoratedBox(
        decoration: BoxDecoration(
          color: ViewerPalette.card,
          borderRadius: BorderRadius.circular(16),
          border: Border.all(
            color: alert
                ? ViewerPalette.danger.withValues(alpha: 0.35)
                : ViewerPalette.edge,
          ),
        ),
        child: Padding(
          padding: const EdgeInsets.symmetric(horizontal: 22, vertical: 20),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Row(
                children: [
                  if (leading case final leading?) ...[
                    leading,
                    const SizedBox(width: 10),
                  ],
                  Expanded(
                    child: Text(
                      title,
                      style: const TextStyle(
                        fontSize: 15,
                        fontWeight: FontWeight.w600,
                        color: ViewerPalette.text,
                      ),
                    ),
                  ),
                ],
              ),
              if (body case final body?) ...[
                const SizedBox(height: 12),
                Text(
                  body,
                  style: const TextStyle(
                    fontSize: 13,
                    height: 1.6,
                    color: ViewerPalette.textSecondary,
                  ),
                ),
              ],
              for (final child in children) ...[
                const SizedBox(height: 14),
                child,
              ],
              if (actions.isNotEmpty) ...[
                const SizedBox(height: 16),
                Align(
                  alignment: AlignmentDirectional.centerEnd,
                  child: Wrap(
                    spacing: 8,
                    runSpacing: 8,
                    alignment: WrapAlignment.end,
                    children: actions,
                  ),
                ),
              ],
            ],
          ),
        ),
      ),
    ),
  );
}

/// A one-line capsule over the picture: a hint, a state, a notice.
class ViewerPill extends StatelessWidget {
  const ViewerPill({
    super.key,
    required this.text,
    this.leading,
    this.secondary,
    this.trailing,
    this.height = 32,
    this.tint,
  });

  final String text;
  final Widget? leading;
  final String? secondary;
  final Widget? trailing;
  final double height;
  final Color? tint;

  @override
  Widget build(BuildContext context) {
    final size = height >= 48
        ? 13.5
        : height >= 40
        ? 13.0
        : 12.5;
    final side = height >= 40 ? 16.0 : 12.0;
    final gap = height >= 48 ? 12.0 : (height >= 40 ? 10.0 : 8.0);
    return Semantics(
      container: true,
      liveRegion: true,
      child: Container(
        height: height,
        padding: EdgeInsetsDirectional.only(
          start: side,
          end: trailing != null && height >= 48 ? 8 : side,
        ),
        decoration: BoxDecoration(
          color: tint ?? ViewerPalette.hint,
          borderRadius: BorderRadius.circular(height / 2),
          border: Border.all(color: ViewerPalette.edge),
        ),
        child: Row(
          mainAxisSize: MainAxisSize.min,
          children: [
            if (leading case final leading?) ...[leading, SizedBox(width: gap)],
            Flexible(
              child: Text(
                text,
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: TextStyle(fontSize: size, color: ViewerPalette.text),
              ),
            ),
            if (secondary case final secondary?) ...[
              SizedBox(width: gap),
              Flexible(
                child: Text(
                  secondary,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: TextStyle(
                    fontSize: size,
                    color: ViewerPalette.textSecondary,
                  ),
                ),
              ),
            ],
            if (trailing case final trailing?) ...[
              SizedBox(width: gap),
              trailing,
            ],
          ],
        ),
      ),
    );
  }
}

/// What lies between the picture and a state card: see-through while a
/// frame can arrive, the ground once the session is dead. A translucent
/// scrim lets every pointer through; only its card takes them.
class ViewerScrim extends StatelessWidget {
  const ViewerScrim.translucent({super.key}) : opaque = false;
  const ViewerScrim.opaque({super.key}) : opaque = true;

  final bool opaque;

  /// The ground at 72 %.
  static const translucentColor = Color(0xB80F0F10);

  @override
  Widget build(BuildContext context) => opaque
      ? const AbsorbPointer(
          child: ColoredBox(
            color: ViewerPalette.ground,
            child: SizedBox.expand(),
          ),
        )
      : const IgnorePointer(
          child: ColoredBox(color: translucentColor, child: SizedBox.expand()),
        );
}

/// Greys the last picture while a reconnect is awaited, as a sibling over
/// the picture's rect — never its parent, so the texture is not rebuilt.
/// A colour filter, not a blur.
///
/// A picture the runner presents itself ([DesktopPicture.platformViewType],
/// the macOS layer) is beyond any Flutter filter: [greyPicture] has the
/// runner grey it instead, and takes the grey back when the wait ends or the
/// stage goes.
class GreyStill extends StatefulWidget {
  const GreyStill({
    super.key,
    required this.session,
    required this.viewport,
    this.picture,
    this.greyPicture,
  });

  final ValueListenable<DesktopSessionView> session;
  final RemoteViewport viewport;
  final ValueListenable<DesktopPicture?>? picture;
  final Future<void> Function(bool on)? greyPicture;

  /// Luminance at half brightness.
  static const _grey = ColorFilter.matrix(<double>[
    0.1063, 0.3576, 0.0361, 0, 0, //
    0.1063, 0.3576, 0.0361, 0, 0, //
    0.1063, 0.3576, 0.0361, 0, 0, //
    0, 0, 0, 1, 0, //
  ]);

  @override
  State<GreyStill> createState() => _GreyStillState();
}

class _GreyStillState extends State<GreyStill> {
  /// The native picture the runner was last asked to grey, by its texture
  /// id; null when none is greyed.
  int? _greyed;

  late Listenable _listening;

  Listenable get _sources => Listenable.merge([
    widget.session,
    if (widget.picture != null) widget.picture,
  ]);

  @override
  void initState() {
    super.initState();
    _listening = _sources..addListener(_sync);
    _sync();
  }

  @override
  void didUpdateWidget(covariant GreyStill oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (!identical(oldWidget.session, widget.session) ||
        !identical(oldWidget.picture, widget.picture)) {
      _listening.removeListener(_sync);
      _listening = _sources..addListener(_sync);
    }
    _sync();
  }

  @override
  void dispose() {
    _listening.removeListener(_sync);
    if (_greyed != null) unawaited(widget.greyPicture?.call(false));
    super.dispose();
  }

  /// The native picture's id, while the runner presents it itself (a
  /// platform view, or a plane under the Flutter view) and can grey it.
  int? get _native {
    final picture = widget.picture?.value;
    final native = picture?.platformViewType != null || picture?.plane == true;
    return native && widget.greyPicture != null ? picture?.textureId : null;
  }

  bool get _wanted => viewerOverlayFor(widget.session.value).greyStill;

  void _sync() {
    final native = _native;
    final want = _wanted && native != null ? native : null;
    if (want == _greyed) return;
    _greyed = want;
    unawaited(widget.greyPicture?.call(want != null));
  }

  @override
  Widget build(BuildContext context) => ListenableBuilder(
    listenable: _listening,
    builder: (context, _) {
      if (!_wanted || _native != null) return const SizedBox.shrink();
      final viewport = widget.viewport;
      // A backdrop filter reaches as far as the nearest clip: the inner one
      // keeps it to the picture, the outer one to the stage.
      return IgnorePointer(
        child: ClipRect(
          child: ListenableBuilder(
            listenable: viewport,
            builder: (context, _) => Stack(
              children: [
                Positioned.fromRect(
                  rect: viewport.offset & viewport.scene * viewport.scale,
                  child: const ClipRect(
                    child: BackdropFilter(
                      filter: GreyStill._grey,
                      child: SizedBox.expand(),
                    ),
                  ),
                ),
              ],
            ),
          ),
        ),
      );
    },
  );
}

/// The three steps of a connect: found, verified, first picture. A failed
/// connect marks the step it stopped at.
class ConnectSteps extends StatelessWidget {
  const ConnectSteps({
    super.key,
    required this.setup,
    required this.path,
    this.failed = false,
  });

  final DesktopSetupStep? setup;
  final String? path;
  final bool failed;

  static int _row(DesktopSetupStep? step) => switch (step) {
    null || DesktopSetupStep.finding => 0,
    DesktopSetupStep.verifying || DesktopSetupStep.authorizing => 1,
    DesktopSetupStep.firstPicture => 2,
  };

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final current = _row(setup);
    final found = switch (path) {
      'direct' when current > 0 => l10n.viewerStepFoundDirect,
      'relay' when current > 0 => l10n.viewerStepFoundRelay,
      _ => l10n.viewerStepFind,
    };
    final labels = [found, l10n.viewerStepIdentity, l10n.viewerStepFirstFrame];
    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        for (var i = 0; i < labels.length; i++)
          Padding(
            padding: EdgeInsets.only(top: i == 0 ? 0 : 8),
            child: _step(labels[i], i < current, i == current),
          ),
      ],
    );
  }

  Widget _step(String label, bool done, bool here) {
    final Widget glyph;
    final Color ink;
    if (done) {
      glyph = const Icon(
        AppIcons.check,
        size: AppIconSize.inline,
        color: ViewerPalette.success,
      );
      ink = ViewerPalette.textSecondary;
    } else if (here && failed) {
      glyph = const Icon(
        AppIcons.close,
        size: AppIconSize.inline,
        color: ViewerPalette.danger,
      );
      ink = ViewerPalette.text;
    } else {
      glyph = _dot(here ? ViewerPalette.signal : ViewerPalette.outline);
      ink = here ? ViewerPalette.text : ViewerPalette.textQuiet;
    }
    return Row(
      children: [
        SizedBox.square(dimension: 16, child: Center(child: glyph)),
        const SizedBox(width: 8),
        Expanded(
          child: Text(label, style: TextStyle(fontSize: 13, color: ink)),
        ),
      ],
    );
  }

  static Widget _dot(Color color) => Container(
    width: 7,
    height: 7,
    decoration: BoxDecoration(color: color, shape: BoxShape.circle),
  );
}

/// The overlays over the picture, by phase (ui §7.3), plus the view-only
/// pill, the notice pill and, on desktop, the degraded pill. Listens to the
/// session; the degraded pill alone reads the stats, and a retry or an end
/// alone reads, through [AppScope], whether the relay lists the computer.
class ViewerOverlayLayer extends StatelessWidget {
  const ViewerOverlayLayer({
    super.key,
    required this.session,
    required this.stats,
    required this.title,
    required this.actions,
    this.compact = false,
    this.toolbarInset,
  });

  final ValueListenable<DesktopSessionView> session;
  final ValueListenable<DesktopStats> stats;
  final String title;
  final ViewerActions actions;

  /// A phone: the top pills sit 12 below the picture's top.
  final bool compact;

  /// Desktop: where the top pills go, below the toolbar or its handle.
  final ValueListenable<double>? toolbarInset;

  @override
  Widget build(BuildContext context) => Stack(
    fit: StackFit.expand,
    children: [
      ValueListenableBuilder(
        valueListenable: session,
        builder: (context, s, _) => Stack(
          fit: StackFit.expand,
          children: [
            ..._phase(context, s),
            if (compact && _showAccess(s))
              PositionedDirectional(
                start: 8,
                end: 8,
                top: 12,
                child: SafeArea(
                  bottom: false,
                  child: Center(
                    child: _AccessBar(session: s, actions: actions),
                  ),
                ),
              )
            else if (!_showAccess(s) && showsViewOnly(s))
              const PositionedDirectional(
                start: 12,
                bottom: 34,
                child: _ViewOnlyPill(),
              ),
            if (s.controlIssue case final issue? when s.connected && !s.paused)
              PositionedDirectional(
                start: 12,
                end: 12,
                bottom: 34,
                child: IgnorePointer(
                  child: Center(
                    child: ViewerPill(
                      key: const Key('viewer-control-retry'),
                      leading: const Icon(
                        AppIcons.pending,
                        size: AppIconSize.inline,
                        color: ViewerPalette.text,
                      ),
                      text: switch (issue) {
                        DesktopControlIssue.inputFailed =>
                          s.hostOs == 'windows'
                              ? context.l10n.viewerWindowsInputFailed
                              : context.l10n.viewerInputFailed,
                        DesktopControlIssue.unavailable =>
                          context.l10n.viewerControlUnavailable,
                      },
                    ),
                  ),
                ),
              ),
            if (s.notice case final notice?
                when !(viewerOverlayFor(s).kind ==
                        ViewerOverlayKind.secureDesktop &&
                    notice.code == DesktopNoticeCode.unlockFailed))
              Positioned(
                left: 12,
                right: 12,
                bottom: 64,
                child: IgnorePointer(
                  child: Center(
                    child: ViewerPill(
                      height: 40,
                      text: switch (notice.code) {
                        DesktopNoticeCode.locked => context.l10n.shortcutLocked,
                        DesktopNoticeCode.lockFailed =>
                          context.l10n.shortcutLockFailed(notice.message),
                        DesktopNoticeCode.displayModeFailed =>
                          context.l10n.viewerRemoteResolutionFailed(
                            notice.message,
                          ),
                        DesktopNoticeCode.unlockFailed =>
                          context.l10n.viewerUnlockFailed(notice.message),
                        DesktopNoticeCode.displaySwitchFailed =>
                          context.l10n.viewerRemoteDisplayFailed(
                            notice.message,
                          ),
                      },
                    ),
                  ),
                ),
              ),
          ],
        ),
      ),
      if (toolbarInset case final inset?)
        _DegradedPill(session: session, stats: stats, inset: inset),
    ],
  );

  List<Widget> _phase(BuildContext context, DesktopSessionView s) {
    final l10n = context.l10n;
    final kind = viewerOverlayFor(s).kind;
    final key = Key('viewer-overlay-${kind.name}');
    final roomMessage = switch (s.failure?.code) {
      'ROOM_FULL' => l10n.viewerRoomFull,
      'HOST_BUSY' || 'ROOM_RESTARTING' => l10n.viewerBusy,
      _ => null,
    };
    // A frame shorter than the card (a phone above its keyboard, a short
    // window) scrolls it rather than cutting it off.
    Widget centred(Widget card) => Center(
      child: SingleChildScrollView(
        padding: const EdgeInsets.all(16),
        child: KeyedSubtree(key: key, child: card),
      ),
    );
    final cancel = ViewerButton(
      label: l10n.cancel,
      onPressed: actions.onDisconnect,
    );
    // Whether the relay answers without listing the computer, read again as
    // its services change: AppScope notifies only when its store changes.
    Widget presence(Widget Function(bool notSharing) build) {
      final scope = AppScope.maybeOf(context);
      if (scope == null) return build(false);
      return ListenableBuilder(
        listenable: scope.store,
        builder: (context, _) =>
            build(roomMessage == null && _notSharing(scope)),
      );
    }

    // A retry pill's second line, the same while waiting and while trying.
    String retryReason(bool notSharing) =>
        roomMessage ??
        (notSharing ? l10n.remoteOfflineToast(title) : l10n.viewerInputPaused);

    switch (kind) {
      case ViewerOverlayKind.none:
        return const [];
      case ViewerOverlayKind.connecting:
        return [
          const ViewerScrim.translucent(),
          centred(
            ViewerCard(
              leading: const ViewerSpinner(size: 20),
              title: l10n.viewerConnecting(title),
              actions: [cancel],
              children: [ConnectSteps(setup: s.setup, path: s.path)],
            ),
          ),
        ];
      case ViewerOverlayKind.connectRetry:
        final waiting = s.phase == DesktopPhase.reconnecting;
        return [
          const ViewerScrim.translucent(),
          centred(
            presence(
              (notSharing) => ViewerCard(
                leading: const ViewerSpinner(size: 20),
                title: l10n.viewerConnecting(title),
                actions: [
                  cancel,
                  if (waiting)
                    ViewerButton(
                      label: l10n.viewerRetryNow,
                      filled: true,
                      onPressed: actions.desktop.retryNow,
                    ),
                ],
                children: [
                  _RetryCountdown(
                    session: s,
                    builder: (context, line) =>
                        _quiet(line, ViewerPalette.text),
                  ),
                  if (roomMessage != null) _quiet(roomMessage),
                  if (notSharing)
                    KeyedSubtree(
                      key: const Key('viewer-retry-not-sharing'),
                      child: _quiet(l10n.remoteOfflineToast(title)),
                    ),
                ],
              ),
            ),
          ),
        ];
      case ViewerOverlayKind.retryWaiting:
        return [
          centred(
            presence(
              (notSharing) => _RetryCountdown(
                session: s,
                builder: (context, line) => ViewerPill(
                  height: 48,
                  tint: ViewerPalette.panel,
                  leading: const ViewerSpinner(size: 16),
                  text: line,
                  secondary: retryReason(notSharing),
                  trailing: ViewerButton(
                    label: l10n.viewerRetryNow,
                    filled: true,
                    onPressed: actions.desktop.retryNow,
                  ),
                ),
              ),
            ),
          ),
        ];
      case ViewerOverlayKind.reconnecting:
        return [
          IgnorePointer(
            child: centred(
              presence(
                (notSharing) => ViewerPill(
                  height: 48,
                  tint: ViewerPalette.panel,
                  leading: const ViewerSpinner(size: 16),
                  text: l10n.viewerReconnecting(s.reconnectAttempt),
                  secondary: retryReason(notSharing),
                ),
              ),
            ),
          ),
        ];
      case ViewerOverlayKind.secureDesktop || ViewerOverlayKind.waitingDesktop:
        final secure = kind == ViewerOverlayKind.secureDesktop;
        final canUnlockMac =
            secure &&
            s.hostOs == 'macos' &&
            s.controlAllowed &&
            s.controlWanted &&
            s.capabilities.contains('unlock');
        final secureBody = s.hostOs == 'macos'
            ? (canUnlockMac
                  ? l10n.viewerSecureMacUnlockBody
                  : l10n.viewerSecureMacBody)
            : l10n.viewerSecureBody;
        return [
          const ViewerScrim.translucent(),
          centred(
            ViewerCard(
              width: canUnlockMac ? 380 : 360,
              leading: const Icon(
                AppIcons.secureDesktop,
                size: AppIconSize.nav,
                color: ViewerPalette.caution,
              ),
              title: secure ? l10n.viewerSecureTitle : l10n.viewerWaitingTitle,
              body: secure ? secureBody : l10n.viewerWaitingBody,
              children: [
                if (canUnlockMac)
                  _MacUnlockForm(desktop: actions.desktop, session: s)
                else
                  _Chip(l10n.viewerInputPaused),
              ],
            ),
          ),
        ];
      case ViewerOverlayKind.recovering:
        final pill = IgnorePointer(
          child: Center(
            child: KeyedSubtree(
              key: key,
              child: ViewerPill(
                leading: const ViewerSpinner(size: 16),
                text: l10n.viewerRecovering,
              ),
            ),
          ),
        );
        final inset = toolbarInset;
        return [
          if (inset == null || compact)
            Positioned(left: 0, right: 0, top: 12, child: pill)
          else
            ValueListenableBuilder(
              valueListenable: inset,
              builder: (context, top, child) =>
                  Positioned(left: 0, right: 0, top: top, child: child!),
              child: pill,
            ),
        ];
      case ViewerOverlayKind.identityChanged:
        return [
          const ViewerScrim.opaque(),
          centred(
            ViewerCard(
              width: 380,
              alert: true,
              leading: const Icon(
                AppIcons.warning,
                size: AppIconSize.nav,
                color: ViewerPalette.danger,
              ),
              title: l10n.viewerIdentityTitle,
              body: l10n.viewerIdentityBody,
              actions: [
                ViewerButton(
                  label: l10n.viewerDisconnect,
                  onPressed: actions.onDisconnect,
                ),
                if (actions.onPasteNewInvite case final paste?)
                  ViewerButton(
                    label: l10n.viewerPasteNewInvite,
                    filled: true,
                    onPressed: paste,
                  ),
              ],
            ),
          ),
        ];
      case ViewerOverlayKind.ended:
        return [
          const ViewerScrim.opaque(),
          centred(presence((notSharing) => _ended(context, s, notSharing))),
        ];
    }
  }

  /// The relay answers and does not list the service the open computer
  /// shares under: it is not sharing, as `presenceOf` decides (D22). Of a
  /// computer opened through another relay or credential than this
  /// computer's now, that relay's list says nothing.
  static bool _notSharing(AppScope scope) {
    final open = scope.remote.sharing;
    final store = scope.store;
    return open != null &&
        listedPresence(
              service: open.service,
              relay: open.relay,
              namespace: open.namespace,
              relayState: store.relayState,
              relayAddress: store.relayAddress,
              credentialKeyId: store.credentialKeyId,
              desktopServices: store.desktopServiceNames,
            ) ==
            ComputerPresence.notSharing;
  }

  Widget _ended(BuildContext context, DesktopSessionView s, bool notSharing) {
    final l10n = context.l10n;
    final end = s.end;
    final code = s.failure?.code;
    final body = switch (end) {
      DesktopEndReason.hostStopped => l10n.viewerEndedStopped,
      DesktopEndReason.disconnectedByHost => l10n.viewerEndedByHost,
      DesktopEndReason.revoked => l10n.viewerEndedRevoked,
      DesktopEndReason.versionMismatch => l10n.viewerEndedVersion,
      DesktopEndReason.denied => l10n.viewerDenied,
      DesktopEndReason.invalidInvitation => l10n.addInvalid,
      DesktopEndReason.decoderFailed => l10n.viewerEndedDecoder,
      DesktopEndReason.unreachable when code == 'HOST_BUSY' =>
        l10n.viewerEndedBusy,
      DesktopEndReason.unreachable when notSharing => l10n.remoteOfflineToast(
        title,
      ),
      DesktopEndReason.unreachable => l10n.viewerEndedUnreachable,
      _ when code == 'ROOM_FULL' => l10n.viewerRoomFull,
      _ when code == 'NO_COMMON_CODEC' => l10n.viewerNoCommonCodec,
      _ when code == 'CONTROL_DENIED' => l10n.viewerDenied,
      _ when code == 'VAULT_UNAVAILABLE' || code == 'NOT_FOUND' =>
        l10n.viewerVaultUnavailable,
      _ => switch (s.failure?.message) {
        final message? when message.isNotEmpty => message,
        _ => l10n.viewerEndedFailed,
      },
    };
    // The invitation itself is no good: connecting again cannot help.
    final hopeless = switch (end) {
      DesktopEndReason.versionMismatch ||
      DesktopEndReason.denied ||
      DesktopEndReason.revoked ||
      DesktopEndReason.invalidInvitation => true,
      _ => false,
    };
    final paste =
        end == DesktopEndReason.denied || end == DesktopEndReason.revoked
        ? actions.onPasteNewInvite
        : null;
    return ViewerCard(
      title: l10n.viewerEndedTitle,
      body: body,
      actions: [
        ViewerButton(label: l10n.back, onPressed: actions.onDisconnect),
        if (end == DesktopEndReason.decoderFailed)
          ViewerButton(
            label: l10n.retry,
            filled: true,
            onPressed: actions.desktop.retryNow,
          )
        else if (!hopeless && actions.onReconnect != null)
          ViewerButton(
            label: l10n.viewerReconnect,
            filled: true,
            onPressed: actions.onReconnect,
          ),
        if (paste != null)
          ViewerButton(
            label: l10n.viewerPasteNewInvite,
            filled: true,
            onPressed: paste,
          ),
      ],
      children: [
        if (!s.hasPicture)
          ConnectSteps(setup: s.setup, path: s.path, failed: true),
      ],
    );
  }

  static Widget _quiet(
    String text, [
    Color color = ViewerPalette.textSecondary,
  ]) => Text(text, style: TextStyle(fontSize: 13, color: color));
}

/// Password entry and wake-and-unlock button on the Mac secure-desktop card.
class _MacUnlockForm extends StatefulWidget {
  const _MacUnlockForm({required this.desktop, required this.session});

  final DesktopStore desktop;
  final DesktopSessionView session;

  @override
  State<_MacUnlockForm> createState() => _MacUnlockFormState();
}

class _MacUnlockFormState extends State<_MacUnlockForm> {
  final _controller = TextEditingController();
  bool _revealed = false;
  bool _submitting = false;
  DesktopNotice? _baselineNotice;
  Timer? _timeout;

  @override
  void initState() {
    super.initState();
    _controller.addListener(_onChanged);
  }

  @override
  void didUpdateWidget(covariant _MacUnlockForm oldWidget) {
    super.didUpdateWidget(oldWidget);
    final notice = widget.session.notice;
    if (_submitting &&
        notice != null &&
        notice.code == DesktopNoticeCode.unlockFailed &&
        !identical(notice, _baselineNotice)) {
      _stopSubmitting();
    }
  }

  @override
  void dispose() {
    _timeout?.cancel();
    _controller
      ..removeListener(_onChanged)
      ..clear()
      ..dispose();
    super.dispose();
  }

  void _onChanged() {
    if (mounted) setState(() {});
  }

  void _stopSubmitting() {
    _timeout?.cancel();
    _timeout = null;
    if (_submitting && mounted) {
      setState(() => _submitting = false);
    }
  }

  void _submit() {
    final password = _controller.text;
    if (_submitting || password.isEmpty) return;
    _baselineNotice = widget.session.notice;
    final sent = widget.desktop.unlockRemote(password);
    _controller.clear();
    if (!sent) return;
    _timeout?.cancel();
    _timeout = Timer(const Duration(seconds: 4), _stopSubmitting);
    setState(() => _submitting = true);
  }

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final notice = widget.session.notice;
    final error =
        !_submitting &&
            notice != null &&
            notice.code == DesktopNoticeCode.unlockFailed
        ? l10n.viewerUnlockFailed(notice.message)
        : null;
    final canSubmit = !_submitting && _controller.text.isNotEmpty;
    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        TextField(
          key: const Key('viewer-mac-unlock-password'),
          controller: _controller,
          enabled: !_submitting,
          autofocus: true,
          obscureText: !_revealed,
          enableSuggestions: false,
          autocorrect: false,
          textInputAction: TextInputAction.done,
          onSubmitted: (_) => _submit(),
          style: const TextStyle(fontSize: 13.5, color: ViewerPalette.text),
          cursorColor: ViewerPalette.signal,
          decoration: InputDecoration(
            isDense: true,
            hintText: l10n.viewerUnlockPasswordHint,
            hintStyle: const TextStyle(
              fontSize: 13,
              color: ViewerPalette.textQuiet,
            ),
            filled: true,
            fillColor: Colors.white.withValues(alpha: 0.06),
            contentPadding: const EdgeInsetsDirectional.fromSTEB(12, 10, 6, 10),
            enabledBorder: OutlineInputBorder(
              borderRadius: BorderRadius.circular(10),
              borderSide: const BorderSide(color: ViewerPalette.outline),
            ),
            focusedBorder: OutlineInputBorder(
              borderRadius: BorderRadius.circular(10),
              borderSide: const BorderSide(color: ViewerPalette.signal),
            ),
            disabledBorder: OutlineInputBorder(
              borderRadius: BorderRadius.circular(10),
              borderSide: BorderSide(
                color: ViewerPalette.outline.withValues(alpha: 0.5),
              ),
            ),
            suffixIconConstraints: const BoxConstraints(
              minWidth: 34,
              minHeight: 34,
            ),
            suffixIcon: IconButton(
              key: const Key('viewer-mac-unlock-reveal'),
              padding: EdgeInsets.zero,
              visualDensity: VisualDensity.compact,
              onPressed: _submitting
                  ? null
                  : () => setState(() => _revealed = !_revealed),
              icon: Icon(
                _revealed ? AppIcons.hide : AppIcons.show,
                size: AppIconSize.inline,
                color: ViewerPalette.textSecondary,
              ),
            ),
          ),
        ),
        if (error != null) ...[
          const SizedBox(height: 8),
          Text(
            error,
            key: const Key('viewer-mac-unlock-error'),
            style: const TextStyle(
              fontSize: 12.5,
              height: 1.4,
              color: ViewerPalette.danger,
            ),
          ),
        ],
        const SizedBox(height: 12),
        Row(
          children: [
            if (_submitting) ...[
              const ViewerSpinner(size: 16),
              const SizedBox(width: 8),
              Expanded(
                child: Text(
                  l10n.viewerUnlocking,
                  style: const TextStyle(
                    fontSize: 12.5,
                    color: ViewerPalette.textSecondary,
                  ),
                ),
              ),
            ] else
              Expanded(child: _Chip(l10n.viewerInputPaused)),
            const SizedBox(width: 8),
            ViewerButton(
              key: const Key('viewer-mac-unlock-submit'),
              label: l10n.viewerUnlockAction,
              filled: true,
              onPressed: canSubmit ? _submit : null,
            ),
          ],
        ),
      ],
    );
  }
}

/// Kept visible independently of the auto-hiding video toolbar. An owner
/// can still use it while a full room is waiting to reconnect.
bool _showAccess(DesktopSessionView s) =>
    (s.access != null ||
        s.target?.ownerInvitation == true && s.failure?.code == 'ROOM_FULL') &&
    s.phase != DesktopPhase.identityChanged &&
    s.phase != DesktopPhase.ended;

/// Reserve space outside the video and its input surface. Updating a
/// countdown or a pause reason does not rebuild the texture.
class ViewerAccessRow extends StatelessWidget {
  const ViewerAccessRow({
    super.key,
    required this.session,
    required this.actions,
  });
  final ValueListenable<DesktopSessionView> session;
  final ViewerActions actions;

  @override
  Widget build(BuildContext context) => ValueListenableBuilder(
    valueListenable: session,
    builder: (context, s, _) => !_showAccess(s)
        ? const SizedBox.shrink()
        : ColoredBox(
            color: ViewerPalette.card,
            child: Center(
              child: _AccessBar(session: s, actions: actions, docked: true),
            ),
          ),
  );
}

class _AccessBar extends StatelessWidget {
  const _AccessBar({
    required this.session,
    required this.actions,
    this.docked = false,
  });
  final bool docked;
  final DesktopSessionView session;
  final ViewerActions actions;

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final access = session.access;
    final owner = session.target?.ownerInvitation == true;
    final mine = owner && access != null && access.holdsControl;
    final shared = access?.collaboration;
    final available =
        session.phase == DesktopPhase.live &&
        session.capabilities.contains('shared_control');
    final seconds = shared?.remainingSecs ?? 0;
    final time =
        "${seconds ~/ 60}:${(seconds % 60).toString().padLeft(2, '0')}";
    final turn = switch (shared?.paused) {
      _ when shared == null => null,
      _ when shared.draining => l10n.ownerTurnReleasing,
      _ when seconds == 0 => l10n.ownerTurnExpired,
      'input' => l10n.ownerTurnInput,
      'network' || 'disconnected' => l10n.ownerTurnNetwork,
      'focus' => l10n.ownerTurnFocus,
      'display' => l10n.ownerTurnScreen,
      'secure_desktop' => l10n.ownerTurnSecure,
      'confirmation' => l10n.ownerTurnCheck,
      'cleanup' => l10n.ownerUnconfirmed,
      null => null,
      _ => l10n.ownerTurnPaused,
    };
    final pending = session.management;
    final busy = pending == 'stopping' || pending == 'checking';
    final uncertain =
        pending != null ||
        access?.phase == 'stopping' ||
        access?.phase == 'unconfirmed';
    String label(String? group) => switch (pending) {
      'stopping' => l10n.ownerTakingOver,
      'checking' => l10n.ownerChecking,
      'requested' => l10n.ownerRequestSent,
      'conflict' => l10n.ownerConflict,
      'unconfirmed' => l10n.ownerUnconfirmed,
      _ when session.phase == DesktopPhase.reconnecting && mine =>
        l10n.ownerUnconfirmed,
      _ when access?.phase == 'unconfirmed' => l10n.ownerUnconfirmed,
      _ when access?.phase == 'stopping' => l10n.ownerPending(
        access!.outstanding,
      ),
      _ when shared != null && access?.agent == null => l10n.ownerReadyToInvite(
        time,
      ),
      _ when shared != null && access?.owner != null && group != null =>
        l10n.ownerTogetherGroup(access!.owner!, group, time),
      _ when shared != null && access?.owner != null => l10n.ownerTogether(
        access!.owner!,
        access.agent!,
        time,
      ),
      _ when mine =>
        session.controlling ? l10n.ownerControlling : l10n.ownerWaiting,
      _ when access?.owner != null => l10n.ownerWatchingOther(access!.owner!),
      _ when access?.agent != null && group != null => l10n.ownerWatchingGroup(
        group,
      ),
      _ when access?.agent != null => l10n.ownerWatchingAgent(access!.agent!),
      _ => l10n.ownerObserving,
    };
    Future<void> manage(String op) async {
      if (op == 'share' && shared == null && access?.agent != null) {
        final proceed = await confirmDestructive(
          context,
          title: l10n.ownerSharedWarningTitle,
          body: l10n.ownerSharedWarning,
          action: l10n.ownerShareFive,
        );
        if (!context.mounted || !proceed) return;
        final current = actions.desktop.session.value;
        if (current.target != session.target ||
            current.phase != DesktopPhase.live ||
            current.access?.revision != access?.revision) {
          return;
        }
      }
      await actions.desktop.manageControl(op);
    }

    Widget command(String op, String label) => FilledButton(
      style: FilledButton.styleFrom(
        backgroundColor: op == 'take_over'
            ? ViewerPalette.danger
            : ViewerPalette.fillStrong,
        foregroundColor: op == 'take_over'
            ? ViewerPalette.ground
            : ViewerPalette.text,
        padding: const EdgeInsets.symmetric(horizontal: 13),
        minimumSize: const Size(0, 34),
        tapTargetSize: docked
            ? MaterialTapTargetSize.shrinkWrap
            : MaterialTapTargetSize.padded,
      ),
      onPressed: busy ? null : () => unawaited(manage(op)),
      child: Text(label),
    );
    return Material(
      elevation: docked ? 0 : 3,
      color: ViewerPalette.card,
      borderRadius: BorderRadius.circular(14),
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 5),
        child: Wrap(
          alignment: WrapAlignment.center,
          crossAxisAlignment: WrapCrossAlignment.center,
          spacing: 10,
          runSpacing: 4,
          children: [
            Semantics(
              liveRegion: true,
              child: Row(
                mainAxisSize: MainAxisSize.min,
                children: [
                  Icon(
                    access?.agent == null ? AppIcons.control : AppIcons.agent,
                    color: access?.agent == null
                        ? ViewerPalette.signal
                        : const Color(0xFFC5B3FE),
                    size: 18,
                  ),
                  const SizedBox(width: 7),
                  Flexible(
                    child: ValueListenableBuilder(
                      valueListenable: actions.desktop.operators,
                      builder: (context, roster, _) {
                        final ids = [
                          for (final member
                              in roster?.members ?? const <DesktopOperator>[])
                            if (member.agent) '#${member.participant}',
                        ];
                        return Text(
                          label(ids.length < 2 ? null : ids.join(', ')),
                          style: Theme.of(context).textTheme.labelLarge,
                        );
                      },
                    ),
                  ),
                ],
              ),
            ),
            if (turn != null && access?.agent != null && pending == null)
              Text(turn, style: Theme.of(context).textTheme.labelLarge),
            if (access != null &&
                access.completed + access.cancelled + access.unconfirmed > 0)
              Text(
                l10n.ownerTaskTotals(
                  access.completed,
                  access.cancelled,
                  access.unconfirmed,
                ),
                style: Theme.of(context).textTheme.bodySmall,
              ),
            if (!owner &&
                access?.role == 'observer' &&
                pending == null &&
                session.phase == DesktopPhase.live)
              TextButton(
                onPressed: actions.desktop.askOwner,
                child: Text(l10n.ownerRequest),
              ),
            if (owner &&
                !busy &&
                access != null &&
                access.phase == 'unconfirmed' &&
                (access.owner == null || access.owner == access.participant))
              command('release', l10n.ownerReviewed),
            if (owner && !busy)
              if (uncertain || access?.owner != null && !mine)
                command('status', l10n.ownerRecheck)
              else if (mine && shared != null)
                command(
                  'take_over',
                  access.agent == null
                      ? l10n.ownerEndTogether
                      : l10n.ownerTakeOver,
                )
              else if (mine)
                command('release', l10n.ownerRelease)
              else
                command(
                  'take_over',
                  access?.agent == null && access != null
                      ? l10n.ownerClaim
                      : l10n.ownerTakeOver,
                ),
            if (available &&
                owner &&
                !uncertain &&
                access != null &&
                (mine || access.owner == null))
              if (shared == null)
                command('share', l10n.ownerShareFive)
              else if (mine &&
                  !shared.draining &&
                  shared.paused != 'cleanup') ...[
                if (seconds == 0)
                  command('share', l10n.ownerRenewFive)
                else if (access.agent != null)
                  if (shared.paused == null)
                    command('pause', l10n.ownerPauseAgent)
                  else
                    command('resume', l10n.ownerResumeAgent),
                if (access.agent != null && seconds > 0)
                  TextButton(
                    onPressed: () =>
                        unawaited(actions.desktop.manageControl('hand_over')),
                    child: Text(l10n.ownerHandOver),
                  ),
              ],
            TextButton(
              onPressed: () => unawaited(actions.onDisconnect()),
              child: Text(mine ? l10n.viewerDisconnect : l10n.ownerExit),
            ),
          ],
        ),
      ),
    );
  }
}

class _ViewOnlyPill extends StatelessWidget {
  const _ViewOnlyPill();

  @override
  Widget build(BuildContext context) => IgnorePointer(
    child: ViewerPill(
      key: const Key('viewer-view-only'),
      tint: ViewerPalette.chrome,
      leading: const Icon(
        AppIcons.viewOnly,
        size: AppIconSize.inline,
        color: ViewerPalette.text,
      ),
      text: context.l10n.viewerViewOnlyByHost,
    ),
  );
}

/// Input paused, as a small chip in a card.
class _Chip extends StatelessWidget {
  const _Chip(this.text);

  final String text;

  @override
  Widget build(BuildContext context) => Align(
    alignment: AlignmentDirectional.centerStart,
    child: Container(
      height: 24,
      padding: const EdgeInsets.symmetric(horizontal: 10),
      decoration: BoxDecoration(
        color: Colors.white.withValues(alpha: 0.08),
        borderRadius: BorderRadius.circular(12),
      ),
      child: Center(
        widthFactor: 1,
        child: Text(
          text,
          style: const TextStyle(fontSize: 12, color: ViewerPalette.text),
        ),
      ),
    ),
  );
}

/// The retry's line: the countdown to the next attempt, or the attempt in
/// progress. It rebuilds itself once a second while it counts down.
class _RetryCountdown extends StatefulWidget {
  const _RetryCountdown({required this.session, required this.builder});

  final DesktopSessionView session;
  final Widget Function(BuildContext context, String line) builder;

  @override
  State<_RetryCountdown> createState() => _RetryCountdownState();
}

class _RetryCountdownState extends State<_RetryCountdown> {
  Timer? _timer;

  @override
  void initState() {
    super.initState();
    _arm();
  }

  @override
  void didUpdateWidget(covariant _RetryCountdown oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.session.retryAt != widget.session.retryAt) _arm();
  }

  @override
  void dispose() {
    _timer?.cancel();
    super.dispose();
  }

  void _arm() {
    _timer?.cancel();
    _timer = widget.session.retryAt == null
        ? null
        : Timer.periodic(const Duration(seconds: 1), (_) => setState(() {}));
  }

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final s = widget.session;
    final at = s.retryAt;
    if (s.phase != DesktopPhase.reconnecting || at == null) {
      return widget.builder(
        context,
        l10n.viewerReconnecting(s.reconnectAttempt),
      );
    }
    final left = at.difference(DateTime.now()).inMilliseconds;
    final seconds = left <= 0 ? 0 : (left / 1000).ceil();
    if (seconds == 0) _timer?.cancel();
    return widget.builder(
      context,
      l10n.viewerRetry(s.reconnectAttempt, seconds),
    );
  }
}

/// While the toolbar is folded away, a live but slow picture says so at
/// the top (ViewerStates: degraded).
class _DegradedPill extends StatelessWidget {
  const _DegradedPill({
    required this.session,
    required this.stats,
    required this.inset,
  });

  final ValueListenable<DesktopSessionView> session;
  final ValueListenable<DesktopStats> stats;
  final ValueListenable<double> inset;

  @override
  Widget build(BuildContext context) => ListenableBuilder(
    listenable: Listenable.merge([session, inset]),
    builder: (context, _) {
      final collapsed = inset.value < kToolbarInsetExpanded;
      if (!collapsed || session.value.phase != DesktopPhase.live) {
        return const SizedBox.shrink();
      }
      return ValueListenableBuilder(
        valueListenable: stats,
        builder: (context, st, _) {
          if (!st.degraded) return const SizedBox.shrink();
          return Positioned(
            left: 0,
            right: 0,
            top: inset.value,
            child: IgnorePointer(
              child: Center(
                child: ViewerPill(
                  height: 34,
                  tint: ViewerPalette.chrome,
                  leading: _dot(ViewerPalette.caution),
                  text: context.l10n.viewerSlow(
                    pathLabel(
                      context,
                      session.value.path,
                      lan: st.lan,
                      tcp: st.tcp,
                    ),
                  ),
                  trailing: Text(
                    st.pictureLatencyMs == null
                        ? '—'
                        : '${st.pictureLatencyMs} ms',
                    style: mono(fontSize: 12, color: ViewerPalette.caution),
                  ),
                ),
              ),
            ),
          );
        },
      );
    },
  );

  static Widget _dot(Color color) => Container(
    width: 8,
    height: 8,
    decoration: BoxDecoration(color: color, shape: BoxShape.circle),
  );
}

/// "Keyboard and mouse go to …", for [kHintDuration] whenever control
/// starts, and when a viewer that already controls is shown. A notice
/// replaces it.
class ControlHint extends StatefulWidget {
  const ControlHint({super.key, required this.session, required this.title});

  final ValueListenable<DesktopSessionView> session;
  final String title;

  @override
  State<ControlHint> createState() => _ControlHintState();
}

class _ControlHintState extends State<ControlHint> {
  Timer? _timer;
  bool _controlling = false, _shown = false;

  @override
  void initState() {
    super.initState();
    widget.session.addListener(_changed);
    _controlling = widget.session.value.controlling;
    if (_controlling) _show();
  }

  @override
  void didUpdateWidget(covariant ControlHint oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.session != widget.session) {
      oldWidget.session.removeListener(_changed);
      widget.session.addListener(_changed);
    }
  }

  @override
  void dispose() {
    widget.session.removeListener(_changed);
    _timer?.cancel();
    super.dispose();
  }

  void _changed() {
    final s = widget.session.value;
    final controlling = s.controlling;
    if (controlling && !_controlling) _show();
    _controlling = controlling;
    if (!controlling && _shown) _hide();
    if (s.notice != null && _shown) _hide();
  }

  void _show() {
    _timer?.cancel();
    _timer = Timer(kHintDuration, _hide);
    if (!_shown) setState(() => _shown = true);
  }

  void _hide() {
    _timer?.cancel();
    _timer = null;
    if (_shown && mounted) setState(() => _shown = false);
  }

  @override
  Widget build(BuildContext context) {
    if (!_shown) return const SizedBox.shrink();
    final l10n = context.l10n;
    return IgnorePointer(
      child: TweenAnimationBuilder<double>(
        tween: Tween(begin: 0, end: 1),
        duration: Motion.of(context, Motion.medium),
        builder: (context, t, child) => Opacity(opacity: t, child: child),
        child: ViewerPill(
          key: const Key('viewer-control-hint'),
          height: 40,
          tint: ViewerPalette.chrome,
          leading: const Icon(
            AppIcons.keyboard,
            size: AppIconSize.inline,
            color: ViewerPalette.signal,
          ),
          text: l10n.viewerControlHint(widget.title),
          secondary: l10n.viewerControlHintSub,
        ),
      ),
    );
  }
}

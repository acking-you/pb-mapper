import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/material.dart';
import 'package:pb_mapper_ui/l10n/app_localizations.dart';
import 'package:pb_mapper_ui/src/common/l10n_extension.dart';
import 'package:pb_mapper_ui/src/pages/remote/add_computer.dart';
import 'package:pb_mapper_ui/src/pages/remote/agents/agents_section.dart';
import 'package:pb_mapper_ui/src/pages/remote/host_card.dart';
import 'package:pb_mapper_ui/src/shell/app_scope.dart';
import 'package:pb_mapper_ui/src/shell/app_shell.dart';
import 'package:pb_mapper_ui/src/shell/page_frame.dart';
import 'package:pb_mapper_ui/src/shell/sharing_indicator.dart';
import 'package:pb_mapper_ui/src/state/computer_use_store.dart';
import 'package:pb_mapper_ui/src/state/desktop_store.dart';
import 'package:pb_mapper_ui/src/theme/app_icons.dart';
import 'package:pb_mapper_ui/src/theme/app_theme.dart';
import 'package:pb_mapper_ui/src/theme/metrics.dart';
import 'package:pb_mapper_ui/src/theme/motion.dart';
import 'package:pb_mapper_ui/src/widgets/status.dart';

/// What circles this device on the Remote page.
enum OrbitPlanet { share, agents, add }

/// One planet as the orbit draws it: what it opens, and what it is doing
/// now.
@immutable
class OrbitPlanetView {
  const OrbitPlanetView({
    required this.planet,
    required this.icon,
    required this.title,
    this.status,
    this.lit = false,
  });

  final OrbitPlanet planet;
  final IconData icon;
  final String title;

  /// One line under the title; none where the planet has no state.
  final String? status;

  /// On: the device is shared, or agents may use it.
  final bool lit;
}

/// Pure: this device's planets, nearest first. Sharing is there where the
/// device can be shared (or lacks only a permission to), agents where this
/// platform serves them, adding a computer always.
List<OrbitPlanetView> orbitPlanets(
  AppLocalizations l10n,
  DesktopHostView host,
  ComputerUseStore agents,
) {
  final shareable = host.loaded && (host.supported || host.needsPermission);
  final watching = host.viewers.length;
  // On a phone, that agents may use it; on a computer, that its own agents
  // may connect: what they may do there is a tile of its sharing card.
  final agentsOn = host.phone ? agents.host.enabled : agents.gateway.enabled;
  return [
    if (shareable)
      OrbitPlanetView(
        planet: OrbitPlanet.share,
        icon: AppIcons.screenShare,
        title: host.phone ? l10n.hostThisPhone : l10n.hostThisComputer,
        status: !host.sharing
            ? l10n.remoteNotSharing
            : watching > 0
            ? l10n.hostViewersWatching(watching)
            : l10n.hostSharing,
        lit: host.sharing,
      ),
    if (agents.status.supported.any)
      OrbitPlanetView(
        planet: OrbitPlanet.agents,
        icon: AppIcons.agent,
        title: l10n.agentsTitle,
        status: agentsOn ? l10n.agentsStateOn : l10n.agentsStateOff,
        lit: agentsOn,
      ),
    OrbitPlanetView(
      planet: OrbitPlanet.add,
      icon: AppIcons.add,
      title: l10n.remoteAddComputer,
    ),
  ];
}

/// This device in the Remote page's title bar: a round button, ringed
/// while the device is shared and with a moon while agents may use it,
/// that opens its orbit. Everything the device offers on this page is a
/// planet there (first level), and a planet opens its panel (second
/// level), so the page itself stays the list of computers.
class DeviceOrb extends StatefulWidget {
  const DeviceOrb({super.key});

  @override
  State<DeviceOrb> createState() => _DeviceOrbState();
}

class _DeviceOrbState extends State<DeviceOrb> {
  Future<void> _open() async {
    final box = context.findRenderObject();
    if (box is! RenderBox || !box.hasSize) return;
    final origin = box.localToGlobal(Offset.zero) & box.size;
    final chosen = await Navigator.of(context, rootNavigator: true).push(
      _OrbitRoute(
        scope: AppScope.of(context),
        origin: origin,
        label: context.l10n.close,
        scrim: _scrim(context),
      ),
    );
    if (chosen == null || !mounted) return;
    await openOrbitPlanet(context, chosen.planet, from: chosen.from);
  }

  @override
  Widget build(BuildContext context) {
    final scope = AppScope.of(context);
    final host = scope.store.desktop.hostView;
    final agents = scope.computerUse;
    return ListenableBuilder(
      listenable: Listenable.merge([host, agents]),
      builder: (context, _) {
        final l10n = context.l10n;
        final scheme = Theme.of(context).colorScheme;
        final view = host.value;
        final planets = orbitPlanets(l10n, view, agents);
        final lit = {for (final p in planets) p.planet: p.lit};
        final sharing = lit[OrbitPlanet.share] ?? false;
        final name = view.phone ? l10n.hostThisPhone : l10n.hostThisComputer;
        final said = [
          name,
          for (final p in planets)
            if (p.status != null) '${p.title}: ${p.status}',
        ].join('. ');
        return Tooltip(
          message: name,
          child: Semantics(
            button: true,
            label: said,
            excludeSemantics: true,
            child: SizedBox.square(
              dimension: 44,
              child: Stack(
                alignment: Alignment.center,
                children: [
                  if (sharing)
                    Positioned.fill(child: _Halo(color: successColor(scheme))),
                  Material(
                    color: scheme.primary,
                    shape: const CircleBorder(),
                    clipBehavior: Clip.antiAlias,
                    child: InkWell(
                      key: const Key('remote-orb'),
                      mouseCursor: clickable,
                      onTap: () => unawaited(_open()),
                      child: SizedBox.square(
                        dimension: 36,
                        child: Icon(
                          view.phone ? AppIcons.phone : AppIcons.computer,
                          size: AppIconSize.button,
                          color: scheme.onPrimary,
                        ),
                      ),
                    ),
                  ),
                  if (lit[OrbitPlanet.agents] ?? false)
                    PositionedDirectional(
                      end: 2,
                      bottom: 2,
                      child: _Moon(
                        key: const Key('remote-orb-agents'),
                        color: signalColor(scheme),
                        edge: sheetColor(scheme, grouped: true),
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
}

/// Closes the route [context] is in with [result], once: a second tap
/// while it is already leaving must not close whatever lies under it.
void _leave(BuildContext context, [Object? result]) {
  final route = ModalRoute.of(context);
  if (route != null && route.isCurrent) Navigator.of(context).pop(result);
}

/// What dims the page under the orbit and under a panel: the dialogs' own
/// barrier in the light, a deeper one in the dark, where the page's lit
/// buttons would otherwise show through between the planets.
Color _scrim(BuildContext context) =>
    Theme.of(context).brightness == Brightness.light
    ? const Color(0x52141416)
    : const Color(0xA6000000);

/// Opens [planet]'s panel, the orbit's second level: sharing this device,
/// what agents may use, or adding a computer. [from] is where on screen it
/// grows out of.
Future<void> openOrbitPlanet(
  BuildContext context,
  OrbitPlanet planet, {
  Rect? from,
}) async {
  if (planet == OrbitPlanet.add) return showAddComputer(context);
  final l10n = context.l10n;
  final scope = AppScope.of(context);
  final host = scope.store.desktop.hostView.value;
  final share = planet == OrbitPlanet.share;
  await Navigator.of(context, rootNavigator: true).push(
    share
        ? _SharePanelRoute(
            scope: scope,
            from: from,
            scrim: _scrim(context),
            label: l10n.close,
            title: host.phone ? l10n.hostThisPhone : l10n.hostThisComputer,
            width: 500,
            child: const HostCard(),
          )
        : _PanelRoute(
            scope: scope,
            from: from,
            scrim: _scrim(context),
            label: l10n.close,
            icon: AppIcons.agent,
            title: l10n.agentsTitle,
            width: 680,
            child: const AgentsSection(),
          ),
  );
}

/// The ring around the orb while the device is shared. A share can last
/// for hours, so it breathes as it appears, the last time to stay lit, and
/// then draws nothing more, as a [PulsingDot] that marks a lasting state
/// does. It rests lit where motion is reduced.
class _Halo extends StatefulWidget {
  const _Halo({required this.color});

  final Color color;

  @override
  State<_Halo> createState() => _HaloState();
}

class _HaloState extends State<_Halo> with SingleTickerProviderStateMixin {
  /// Half a breath: dim to lit, or back.
  static const _half = Duration(milliseconds: 900);
  static const _halves = 2 * kSettlingBreaths - 1;

  late final _breath = AnimationController(
    vsync: this,
    duration: _half * _halves,
  );
  bool _begun = false;

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    final first = !_begun;
    _begun = true;
    if (Motion.reduced(context)) {
      _breath
        ..stop()
        ..value = 1;
    } else if (first) {
      // One run through every half breath: it ends lit and the controller
      // stops by itself, so no frame is asked for after it.
      unawaited(_breath.forward(from: 0));
    }
  }

  @override
  void dispose() {
    _breath.dispose();
    super.dispose();
  }

  /// How lit the ring is, 0 to 1: up on even halves, down on odd ones.
  double get _lift {
    final at = _breath.value * _halves;
    final half = at.floor();
    final into = at - half;
    return Curves.easeInOut.transform(half.isEven ? into : 1 - into);
  }

  @override
  Widget build(BuildContext context) => RepaintBoundary(
    // While it breathes, only the ring repaints, not the bar around it.
    child: AnimatedBuilder(
      animation: _breath,
      builder: (context, _) => CustomPaint(
        key: const Key('remote-orb-sharing'),
        painter: _HaloPainter(
          color: widget.color,
          breath: _breath.value >= 1 ? 1 : _lift,
        ),
      ),
    ),
  );
}

class _HaloPainter extends CustomPainter {
  const _HaloPainter({required this.color, required this.breath});

  final Color color;
  final double breath;

  @override
  void paint(Canvas canvas, Size size) {
    final ring = Paint()
      ..style = PaintingStyle.stroke
      ..strokeWidth = 2
      ..color = color.withValues(alpha: 0.45 + 0.55 * breath);
    canvas.drawCircle(
      size.center(Offset.zero),
      size.shortestSide / 2 - 1,
      ring,
    );
  }

  @override
  bool shouldRepaint(_HaloPainter old) =>
      old.breath != breath || old.color != color;
}

/// The dot on the orb while agents may use the device.
class _Moon extends StatelessWidget {
  const _Moon({super.key, required this.color, required this.edge});

  final Color color, edge;

  @override
  Widget build(BuildContext context) => Container(
    width: 12,
    height: 12,
    decoration: BoxDecoration(
      color: color,
      shape: BoxShape.circle,
      border: Border.all(color: edge, width: 2),
    ),
  );
}

/// Where each planet sits around the orb, nearest first: its orbit's
/// radius, its angle down from the title bar in degrees, and its size. An
/// orbit each, as on the Overview page, and placed so that no planet's
/// label, which lies beside it away from the window's edge, meets another
/// planet.
const _orbits = [
  (radius: 90.0, angle: 78.0, size: 52.0),
  (radius: 171.0, angle: 62.8, size: 48.0),
  (radius: 263.0, angle: 55.2, size: 44.0),
];

/// How far round its orbit a planet starts, in radians past its place: it
/// swings in along the arc as it leaves the orb.
const double _swing = 0.9;

/// What the orbit answers with: the planet, and where it was on screen.
typedef _Chosen = ({OrbitPlanet planet, Rect from});

/// The orbit, the first level: this device's planets leave the orb along
/// their arcs, each with its name and state beside it. The barrier, Escape
/// and Back close it.
class _OrbitRoute extends PopupRoute<_Chosen> {
  _OrbitRoute({
    required this.scope,
    required this.origin,
    required this.label,
    required this.scrim,
  });

  final Color scrim;

  /// The page's scope: a route lies beside the page, not under it.
  final AppScope scope;

  /// The orb, in the navigator's coordinates.
  final Rect origin;
  final String label;

  @override
  Color get barrierColor => scrim;

  @override
  bool get barrierDismissible => true;

  @override
  String get barrierLabel => label;

  @override
  Duration get transitionDuration => const Duration(milliseconds: 420);

  @override
  Duration get reverseTransitionDuration => Motion.medium;

  @override
  Widget buildPage(
    BuildContext context,
    Animation<double> animation,
    Animation<double> secondaryAnimation,
  ) => scope.around(
    _Orbit(
      origin: origin,
      animation: Motion.reduced(context)
          ? const AlwaysStoppedAnimation(1)
          : animation,
    ),
  );
}

class _Orbit extends StatelessWidget {
  const _Orbit({required this.origin, required this.animation});

  final Rect origin;
  final Animation<double> animation;

  @override
  Widget build(BuildContext context) {
    final scope = AppScope.of(context);
    final host = scope.store.desktop.hostView;
    final agents = scope.computerUse;
    // The orb sits at the bar's end: the planets go the other way.
    final towardStart = Directionality.of(context) == TextDirection.ltr
        ? -1.0
        : 1.0;
    return ListenableBuilder(
      listenable: Listenable.merge([host, agents, animation]),
      builder: (context, _) {
        final planets = orbitPlanets(context.l10n, host.value, agents);
        final center = origin.center;
        final width = MediaQuery.sizeOf(context).width;
        final t = animation.value;
        final rings = Curves.easeOut.transform((t / 0.5).clamp(0.0, 1.0));
        final scheme = Theme.of(context).colorScheme;
        final children = <Widget>[
          Positioned.fill(
            child: IgnorePointer(
              child: CustomPaint(
                painter: _RingsPainter(
                  center: center,
                  radii: [
                    for (var i = 0; i < planets.length; i++) _orbits[i].radius,
                  ],
                  towardStart: towardStart,
                  shown: rings,
                ),
              ),
            ),
          ),
          // The orb itself, lit above the barrier: what the planets circle,
          // and the way back.
          Positioned.fromRect(
            rect: Rect.fromCircle(center: center, radius: 18),
            child: Material(
              color: scheme.primary,
              shape: const CircleBorder(),
              clipBehavior: Clip.antiAlias,
              child: InkWell(
                key: const Key('orbit-close'),
                mouseCursor: clickable,
                onTap: () => _leave(context),
                child: Tooltip(
                  message: context.l10n.close,
                  child: Icon(
                    host.value.phone ? AppIcons.phone : AppIcons.computer,
                    size: AppIconSize.button,
                    color: scheme.onPrimary,
                  ),
                ),
              ),
            ),
          ),
        ];
        for (final (i, view) in planets.indexed) {
          final orbit = _orbits[i];
          // Each leaves a little after the one before it.
          final own = ((t - 0.07 * i) / 0.72).clamp(0.0, 1.0);
          final out = Motion.spring.transform(own);
          final angle = orbit.angle * math.pi / 180 + (1 - out) * _swing;
          final radius = orbit.radius * out;
          final at =
              center +
              Offset(
                towardStart * radius * math.cos(angle),
                radius * math.sin(angle),
              );
          final settled = Offset(
            center.dx +
                towardStart *
                    orbit.radius *
                    math.cos(orbit.angle * math.pi / 180),
            center.dy + orbit.radius * math.sin(orbit.angle * math.pi / 180),
          );
          final seen = Curves.easeOut.transform((own / 0.4).clamp(0.0, 1.0));
          final named = Curves.easeOut.transform(
            ((own - 0.55) / 0.45).clamp(0.0, 1.0),
          );
          void choose() => _leave(context, (
            planet: view.planet,
            from: Rect.fromCircle(center: settled, radius: orbit.size / 2),
          ));
          children.add(
            Positioned(
              left: at.dx - orbit.size / 2,
              top: at.dy - orbit.size / 2,
              child: Opacity(
                opacity: seen,
                child: Transform.scale(
                  scale: 0.4 + 0.6 * out.clamp(0.0, 1.2),
                  child: _Planet(
                    view: view,
                    size: orbit.size,
                    autofocus: i == 0,
                    onTap: choose,
                  ),
                ),
              ),
            ),
          );
          // The label lies beside its planet, away from the window's edge.
          final gap = orbit.size / 2 + 10;
          final room = towardStart < 0
              ? settled.dx - gap - 12
              : width - settled.dx - gap - 12;
          children.add(
            Positioned(
              left: towardStart < 0 ? null : settled.dx + gap,
              right: towardStart < 0 ? width - settled.dx + gap : null,
              top: settled.dy - _PlanetLabel.height / 2,
              child: Opacity(
                opacity: named,
                child: Transform.translate(
                  offset: Offset(-towardStart * 8 * (1 - named), 0),
                  child: ConstrainedBox(
                    constraints: BoxConstraints(maxWidth: math.max(room, 96)),
                    child: _PlanetLabel(view: view, onTap: choose),
                  ),
                ),
              ),
            ),
          );
        }
        return Stack(key: const Key('device-orbit'), children: children);
      },
    );
  }
}

/// The orbits themselves: a faint arc for each planet, round the orb.
class _RingsPainter extends CustomPainter {
  const _RingsPainter({
    required this.center,
    required this.radii,
    required this.towardStart,
    required this.shown,
  });

  final Offset center;
  final List<double> radii;
  final double towardStart, shown;

  @override
  void paint(Canvas canvas, Size size) {
    final paint = Paint()
      ..style = PaintingStyle.stroke
      ..strokeWidth = 1
      ..color = Colors.white.withValues(alpha: 0.22 * shown);
    // Round the orb's own corner of the window, and a little past it on
    // both sides, where the window's edges cut the orbits off.
    const sweep = 130 * math.pi / 180;
    final start = (towardStart < 0 ? 70 : -20) * math.pi / 180;
    for (final radius in radii) {
      canvas.drawArc(
        Rect.fromCircle(center: center, radius: radius),
        start,
        sweep,
        false,
        paint,
      );
    }
  }

  @override
  bool shouldRepaint(_RingsPainter old) =>
      old.shown != shown ||
      old.center != center ||
      old.radii.length != radii.length;
}

/// One planet: a round button, lit while what it stands for is on.
class _Planet extends StatelessWidget {
  const _Planet({
    required this.view,
    required this.size,
    required this.onTap,
    this.autofocus = false,
  });

  final OrbitPlanetView view;
  final double size;
  final VoidCallback onTap;
  final bool autofocus;

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    final on = switch (view.planet) {
      OrbitPlanet.share => successColor(scheme),
      OrbitPlanet.agents => signalColor(scheme),
      OrbitPlanet.add => scheme.primary,
    };
    final ground = view.lit ? on : floatingSurface(scheme);
    final ink = view.lit ? Colors.white : scheme.onSurface;
    return Semantics(
      button: true,
      label: view.status == null ? view.title : '${view.title}: ${view.status}',
      excludeSemantics: true,
      child: Material(
        color: ground,
        elevation: 6,
        shadowColor: Colors.black.withValues(alpha: 0.35),
        shape: CircleBorder(
          side: BorderSide(
            color: view.lit ? on : floatingEdge(scheme),
            width: 1,
          ),
        ),
        clipBehavior: Clip.antiAlias,
        child: InkWell(
          key: Key('orbit-${view.planet.name}'),
          autofocus: autofocus,
          mouseCursor: clickable,
          onTap: onTap,
          child: SizedBox.square(
            dimension: size,
            child: Icon(view.icon, size: size * 0.42, color: ink),
          ),
        ),
      ),
    );
  }
}

/// A planet's name and state, beside it.
class _PlanetLabel extends StatelessWidget {
  const _PlanetLabel({required this.view, required this.onTap});

  /// Tall enough for the two lines, so every label centres on its planet.
  static const double height = 46;

  final OrbitPlanetView view;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    final status = view.status;
    final on = view.planet == OrbitPlanet.share
        ? successColor(scheme)
        : signalColor(scheme);
    return ExcludeSemantics(
      child: Material(
        color: floatingSurface(scheme),
        elevation: 4,
        shadowColor: Colors.black.withValues(alpha: 0.3),
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(kMenuRadius),
          side: BorderSide(color: floatingEdge(scheme)),
        ),
        clipBehavior: Clip.antiAlias,
        child: InkWell(
          mouseCursor: clickable,
          canRequestFocus: false,
          onTap: onTap,
          child: SizedBox(
            height: height,
            child: Padding(
              padding: const EdgeInsets.symmetric(horizontal: 14),
              child: Column(
                mainAxisAlignment: MainAxisAlignment.center,
                crossAxisAlignment: CrossAxisAlignment.start,
                mainAxisSize: MainAxisSize.min,
                children: [
                  Text(
                    view.title,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: const TextStyle(
                      fontSize: 14,
                      fontWeight: FontWeight.w600,
                      height: 1.25,
                    ),
                  ),
                  if (status != null)
                    Text(
                      status,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(
                        fontSize: 12,
                        height: 1.3,
                        fontWeight: view.lit ? FontWeight.w600 : null,
                        color: view.lit ? on : quietText(scheme),
                      ),
                    ),
                ],
              ),
            ),
          ),
        ),
      ),
    );
  }
}

/// A planet's panel, the second level: it grows out of where its planet
/// was. On a phone it rises from the bottom edge; beside the rail it hangs
/// under the title bar's end, as wide as its cards need.
class _PanelRoute extends PopupRoute<void> {
  _PanelRoute({
    required this.scope,
    required this.from,
    required this.scrim,
    required this.label,
    required this.title,
    required this.child,
    this.icon,
    this.width = 600,
  });

  final Color scrim;

  /// The page's scope: a route lies beside the page, not under it.
  final AppScope scope;
  final Rect? from;
  final String label, title;

  /// With one, the panel is a sheet under a title of its own; without, its
  /// card, which names itself, is all there is of it.
  final IconData? icon;
  final Widget child;
  final double width;

  @override
  Color get barrierColor => scrim;

  @override
  bool get barrierDismissible => true;

  @override
  String get barrierLabel => label;

  @override
  Duration get transitionDuration => Motion.slow;

  @override
  Duration get reverseTransitionDuration => Motion.medium;

  @override
  Widget buildPage(
    BuildContext context,
    Animation<double> animation,
    Animation<double> secondaryAnimation,
  ) => scope.around(
    // Laid out as the page under it is: beside the rail, or above the bar.
    ShellLayout(
      wide: usesRail(context),
      child: _Panel(icon: icon, title: title, width: width, child: child),
    ),
    // Another page is not shown under an open panel.
    go: (page) {
      if (isActive) navigator?.removeRoute(this);
      scope.go(page);
    },
  );

  @override
  Widget buildTransitions(
    BuildContext context,
    Animation<double> animation,
    Animation<double> secondaryAnimation,
    Widget child,
  ) {
    if (Motion.reduced(context)) return child;
    final size = MediaQuery.sizeOf(context);
    final from = this.from?.center ?? Offset(size.width, 0);
    final grow = CurvedAnimation(
      parent: animation,
      curve: Motion.emphasized,
      reverseCurve: Curves.easeIn,
    );
    return FadeTransition(
      opacity: CurvedAnimation(parent: animation, curve: Curves.easeOut),
      child: ScaleTransition(
        scale: Tween<double>(begin: 0.3, end: 1).animate(grow),
        alignment: Alignment(
          (from.dx / size.width * 2 - 1).clamp(-1.0, 1.0),
          (from.dy / size.height * 2 - 1).clamp(-1.0, 1.0),
        ),
        child: child,
      ),
    );
  }
}

/// The sharing panel: its card carries the controls for whoever is
/// viewing this device, so the title bars' capsules are not stood in for
/// while it is open.
class _SharePanelRoute extends _PanelRoute with ShowsSharingControls {
  _SharePanelRoute({
    required super.scope,
    required super.from,
    required super.scrim,
    required super.label,
    required super.title,
    required super.width,
    required super.child,
  });
}

class _Panel extends StatelessWidget {
  const _Panel({
    required this.icon,
    required this.title,
    required this.width,
    required this.child,
  });

  final IconData? icon;
  final String title;
  final double width;
  final Widget child;

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    final rail = usesRail(context);
    final media = MediaQuery.of(context);
    final icon = this.icon;
    final close = Material(
      color: icon == null ? floatingSurface(scheme) : Colors.transparent,
      elevation: icon == null ? 6 : 0,
      shadowColor: Colors.black.withValues(alpha: 0.35),
      shape: CircleBorder(
        side: BorderSide(
          color: icon == null ? floatingEdge(scheme) : Colors.transparent,
        ),
      ),
      clipBehavior: Clip.antiAlias,
      child: Tooltip(
        message: context.l10n.close,
        child: InkWell(
          key: const Key('orbit-panel-close'),
          mouseCursor: clickable,
          onTap: () => _leave(context),
          child: SizedBox.square(
            dimension: 36,
            child: Icon(
              AppIcons.close,
              size: AppIconSize.button,
              color: scheme.onSurface,
            ),
          ),
        ),
      ),
    );
    final Widget panel;
    if (icon == null) {
      // The card is the panel: the way out floats at its corner, a small
      // planet of its own.
      panel = Column(
        key: const Key('orbit-panel'),
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.end,
        children: [
          Padding(
            padding: const EdgeInsetsDirectional.only(end: 12),
            child: close,
          ),
          Flexible(
            child: SingleChildScrollView(
              // Room for the card's shadow inside what scrolls.
              padding: const EdgeInsets.fromLTRB(12, 8, 12, 16),
              child: child,
            ),
          ),
        ],
      );
    } else {
      panel = Material(
        key: const Key('orbit-panel'),
        color: sheetColor(scheme, grouped: true),
        elevation: 12,
        shadowColor: Colors.black.withValues(alpha: 0.4),
        shape: RoundedRectangleBorder(
          borderRadius: rail
              ? BorderRadius.circular(kDialogRadius)
              : const BorderRadius.vertical(
                  top: Radius.circular(kDialogRadius),
                ),
          side: BorderSide(color: floatingEdge(scheme)),
        ),
        clipBehavior: Clip.antiAlias,
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            Padding(
              padding: const EdgeInsetsDirectional.fromSTEB(20, 12, 10, 6),
              child: Row(
                children: [
                  Icon(icon, size: AppIconSize.nav, color: scheme.onSurface),
                  const SizedBox(width: 10),
                  Expanded(
                    child: Semantics(
                      header: true,
                      child: Text(
                        title,
                        maxLines: 1,
                        overflow: TextOverflow.ellipsis,
                        style: const TextStyle(
                          fontSize: 17,
                          fontWeight: FontWeight.w600,
                        ),
                      ),
                    ),
                  ),
                  close,
                ],
              ),
            ),
            Flexible(
              child: SingleChildScrollView(
                padding: EdgeInsets.fromLTRB(
                  rail ? 20 : 12,
                  4,
                  rail ? 20 : 12,
                  rail ? 20 : 12 + media.padding.bottom,
                ),
                child: child,
              ),
            ),
          ],
        ),
      );
    }
    final named = Semantics(
      scopesRoute: true,
      namesRoute: true,
      explicitChildNodes: true,
      label: title,
      child: panel,
    );
    if (!rail) {
      return Align(
        alignment: Alignment.bottomCenter,
        child: ConstrainedBox(
          constraints: BoxConstraints(
            maxHeight: media.size.height - media.padding.top - 56,
          ),
          child: Padding(
            padding: EdgeInsets.only(
              bottom: icon == null ? media.padding.bottom : 0,
            ),
            child: SizedBox(width: double.infinity, child: named),
          ),
        ),
      );
    }
    return SafeArea(
      child: Align(
        alignment: AlignmentDirectional.topEnd,
        child: Padding(
          padding: EdgeInsets.fromLTRB(
            icon == null ? 12 : 24,
            64,
            icon == null ? 12 : 24,
            icon == null ? 8 : 24,
          ),
          child: ConstrainedBox(
            constraints: BoxConstraints(maxWidth: width),
            child: named,
          ),
        ),
      ),
    );
  }
}

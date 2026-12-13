import 'dart:math' as math;

import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';

import '../../../common/l10n_extension.dart';
import '../../../state/desktop_models.dart';
import '../../../theme/app_icons.dart';
import '../../../theme/fonts.dart';
import 'remote_viewport.dart';

const _violet = Color(0xFF7750F8);
const _ink = Color(0xFF271C51);
const _lifetimeMs = 2400;

/// A viewer-local marker. It can never acquire focus or send mouse input.
/// The host and the view leaf can withdraw it before the animation ends.
class AgentActivityLayer extends StatelessWidget {
  const AgentActivityLayer({
    super.key,
    required this.viewport,
    required this.activity,
  });

  final RemoteViewport viewport;
  final ValueListenable<DesktopAgentActivity?> activity;

  @override
  Widget build(BuildContext context) => ValueListenableBuilder(
    valueListenable: activity,
    builder: (context, sample, _) {
      if (sample == null) return const SizedBox.shrink();
      return IgnorePointer(
        child: RepaintBoundary(
          child: _Marker(viewport: viewport, sample: sample),
        ),
      );
    },
  );
}

class _Marker extends StatefulWidget {
  const _Marker({required this.viewport, required this.sample});
  final RemoteViewport viewport;
  final DesktopAgentActivity sample;

  @override
  State<_Marker> createState() => _MarkerState();
}

class _MarkerState extends State<_Marker> with SingleTickerProviderStateMixin {
  late final _clock = AnimationController(
    vsync: this,
    duration: const Duration(milliseconds: _lifetimeMs),
    animationBehavior: AnimationBehavior.preserve,
  );

  @override
  void initState() {
    super.initState();
    _restart();
  }

  @override
  void didUpdateWidget(_Marker oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.sample != widget.sample) _restart();
  }

  void _restart() {
    _clock.forward(from: (widget.sample.ageMs / _lifetimeMs).clamp(0.0, 1.0));
  }

  @override
  void dispose() {
    _clock.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final sample = widget.sample;
    final point = sample.point;
    final position = point == null
        ? null
        : Offset(point.x / point.width, point.y / point.height);
    final l10n = context.l10n;
    final action = switch (sample.kind) {
      'move' => l10n.agentMove,
      'click' => l10n.agentClick,
      'drag' => l10n.agentDrag,
      'scroll' => l10n.agentScroll,
      'typing' => l10n.agentTyping,
      'keys' => l10n.agentKeys,
      'accessibility' => l10n.agentAccessibility,
      'focus' => l10n.agentFocus,
      _ => l10n.agentActive,
    };
    final who = sample.participant == null
        ? 'Agent'
        : 'Agent #${sample.participant}';
    final viewport = widget.viewport;
    final click =
        sample.kind == 'click' && !MediaQuery.disableAnimationsOf(context);
    return FadeTransition(
      opacity: _clock
          .drive(CurveTween(curve: const Interval(0.82, 1)))
          .drive(Tween<double>(begin: 1, end: 0)),
      child: Stack(
        fit: StackFit.expand,
        children: [
          if (position != null)
            CustomPaint(
              painter: _AgentPointer(viewport, position, click ? _clock : null),
            ),
          CustomSingleChildLayout(
            delegate: _PlaceLabel(viewport, position),
            child: Semantics(
              liveRegion: true,
              excludeSemantics: true,
              label: '$who · $action',
              child: DecoratedBox(
                decoration: BoxDecoration(
                  color: _ink,
                  borderRadius: BorderRadius.circular(9),
                  border: Border.all(
                    color: const Color(0xFFE5DFFF),
                    width: 1.25,
                  ),
                  boxShadow: const [
                    BoxShadow(
                      blurRadius: 7,
                      offset: Offset(0, 2),
                      color: Color(0x40000000),
                    ),
                  ],
                ),
                child: Padding(
                  padding: const EdgeInsets.symmetric(
                    horizontal: 9,
                    vertical: 5,
                  ),
                  child: FittedBox(
                    fit: BoxFit.scaleDown,
                    child: Row(
                      mainAxisSize: MainAxisSize.min,
                      children: [
                        const Icon(
                          AppIcons.agent,
                          size: 16,
                          color: Color(0xFFD3C2FF),
                        ),
                        const SizedBox(width: 5),
                        Text(
                          '$who · $action',
                          style: TextStyle(
                            fontFamily: uiFontFamily,
                            fontFamilyFallback: uiCjkFallback,
                            color: Colors.white,
                            fontSize: 12,
                            height: 1.25,
                            fontWeight: FontWeight.w600,
                          ),
                        ),
                        if (point != null) ...[
                          const SizedBox(width: 9),
                          Text(
                            '${point.x}, ${point.y}',
                            style: const TextStyle(
                              fontFamily: monoFontFamily,
                              color: Color(0xFFD3C2FF),
                              fontSize: 11,
                              height: 1.25,
                              fontFeatures: [FontFeature.tabularFigures()],
                            ),
                          ),
                        ],
                      ],
                    ),
                  ),
                ),
              ),
            ),
          ),
        ],
      ),
    );
  }
}

/// Keep the label inside the visible area. If zoom has taken the tip off
/// screen, show only the activity, without faking a hit at the clipped edge.
class _PlaceLabel extends SingleChildLayoutDelegate {
  _PlaceLabel(this.viewport, this.position) : super(relayout: viewport);
  final RemoteViewport viewport;
  final Offset? position;

  @override
  BoxConstraints getConstraintsForChild(BoxConstraints constraints) =>
      constraints.loosen().copyWith(
        maxWidth: math.max(
          0,
          math.min(constraints.maxWidth, viewport.visibleRect.width) - 12,
        ),
      );

  @override
  Offset getPositionForChild(Size size, Size childSize) {
    final room = viewport.visibleRect.intersect(Offset.zero & size);
    final tip = position == null ? null : viewport.toLocal(position!);
    final right = room.right - childSize.width - 6;
    final bottom = room.bottom - childSize.height - 6;
    if (tip == null || !room.contains(tip)) {
      return Offset(
        room.center.dx - childSize.width / 2,
        math.max(room.top, bottom - 26),
      );
    }
    return Offset(
      (tip.dx + 18 < right ? tip.dx + 18 : tip.dx - childSize.width - 24).clamp(
        room.left + 6,
        math.max(room.left + 6, right),
      ),
      (tip.dy + 18 < bottom ? tip.dy + 18 : tip.dy - childSize.height - 20)
          .clamp(room.top + 6, math.max(room.top + 6, bottom)),
    );
  }

  @override
  bool shouldRelayout(_PlaceLabel old) =>
      old.viewport != viewport || old.position != position;
}

class _AgentPointer extends CustomPainter {
  _AgentPointer(this.viewport, this.position, this.clock)
    : super(repaint: Listenable.merge([viewport, clock]));
  final RemoteViewport viewport;
  final Offset position;
  final Animation<double>? clock;

  static final _arrow = Path()
    ..moveTo(0, 0)
    ..lineTo(5, 22)
    ..lineTo(10, 16)
    ..lineTo(16, 25)
    ..lineTo(20, 22)
    ..lineTo(14, 13)
    ..lineTo(22, 11)
    ..close();

  @override
  void paint(Canvas canvas, Size size) {
    final tip = viewport.toLocal(position);
    if (!viewport.visibleRect.contains(tip)) return;
    canvas.save();
    canvas.translate(tip.dx, tip.dy);
    // Mirror around the exact hit point near the right or lower edge.
    canvas.scale(
      tip.dx + 25 > viewport.visibleRect.right ? -1 : 1,
      tip.dy + 28 > viewport.visibleRect.bottom ? -1 : 1,
    );
    final ring = (clock?.value ?? 1) * 5;
    if (ring < 1) {
      final radius = 6 + 24 * Curves.easeOut.transform(ring);
      final paint = Paint()
        ..style = PaintingStyle.stroke
        ..strokeWidth = 5
        ..color = Colors.white.withValues(alpha: 1 - ring);
      canvas.drawCircle(Offset.zero, radius, paint);
      paint
        ..strokeWidth = 3
        ..color = _violet.withValues(alpha: 1 - ring);
      canvas.drawCircle(Offset.zero, radius, paint);
    }
    canvas.drawShadow(_arrow, Colors.black, 3, false);
    canvas.drawPath(
      _arrow,
      Paint()
        ..style = PaintingStyle.stroke
        ..strokeWidth = 3
        ..strokeJoin = StrokeJoin.round
        ..color = Colors.white,
    );
    canvas.drawPath(_arrow, Paint()..color = _violet);
    canvas.restore();
  }

  @override
  bool shouldRepaint(_AgentPointer old) =>
      old.viewport != viewport ||
      old.position != position ||
      old.clock != clock;
}

import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';

import '../../../common/l10n_extension.dart';
import '../../../state/desktop_models.dart';
import '../../../theme/app_icons.dart';
import '../../../theme/fonts.dart';
import '../operator_identity.dart';
import 'remote_viewport.dart';

const _lifetimeMs = 2400;
const _pulseMs = 480;

/// Cursors are display coordinates, never input widgets. This layer
/// repaints separately from the video and the viewer controls.
class AgentActivityLayer extends StatelessWidget {
  const AgentActivityLayer({
    super.key,
    required this.viewport,
    required this.activity,
    this.operators,
  });

  final RemoteViewport viewport;
  final ValueListenable<DesktopAgentActivity?> activity;
  final ValueListenable<DesktopOperators?>? operators;

  @override
  Widget build(BuildContext context) => ListenableBuilder(
    listenable: Listenable.merge([activity, operators]),
    builder: (context, _) {
      final view = operators?.value;
      final markers = <_Marker>[];
      if (view != null && view.members.isNotEmpty) {
        final colors = operatorColors(view.members);
        for (final member in view.members) {
          final id = member.participant;
          final mine = view.me == id;
          // Keep a lone user's own system cursor unchanged.
          if (!member.connected ||
              (mine && !member.agent && view.members.length == 1)) {
            continue;
          }
          markers.add(
            _Marker(
              id: id,
              name: operatorName(context.l10n, member, me: view.me),
              icon: operatorIcon(member),
              mine: mine,
              color: colors[id]!,
              point: member.point,
              action: member.activity,
            ),
          );
        }
      } else if (activity.value case final sample?) {
        // A host from before operator_cursors only sends a transient
        // indicator. Do not retain a position after that hint expires.
        final id = sample.participant;
        markers.add(
          _Marker(
            id: id ?? 0,
            name: id == null ? 'Agent' : 'Agent #$id',
            icon: AppIcons.agent,
            mine: false,
            color: const Color(0xFF7750F8),
            point: sample.point,
            action: sample,
          ),
        );
      }
      if (markers.isEmpty) return const SizedBox.shrink();
      return IgnorePointer(
        child: RepaintBoundary(
          child: _Pointers(viewport: viewport, markers: markers),
        ),
      );
    },
  );
}

class _Marker {
  const _Marker({
    required this.id,
    required this.name,
    required this.icon,
    required this.color,
    required this.mine,
    required this.point,
    required this.action,
  });
  final int id;
  final String name;
  final IconData icon;
  final Color color;
  final bool mine;
  final AgentPoint? point;
  final DesktopAgentActivity? action;
  Offset? get position {
    final p = point;
    return p == null ? null : Offset(p.x / p.width, p.y / p.height);
  }
}

class _Pointers extends StatefulWidget {
  const _Pointers({required this.viewport, required this.markers});
  final RemoteViewport viewport;
  final List<_Marker> markers;

  @override
  State<_Pointers> createState() => _PointersState();
}

class _PointersState extends State<_Pointers> {
  // Action clocks are independent. A move by another participant must
  // never prolong a click, typing hint or announcement.
  final _hints = <int, ({int seq, Timer timer})>{};

  @override
  void initState() {
    super.initState();
    _sync();
  }

  @override
  void didUpdateWidget(_Pointers oldWidget) {
    super.didUpdateWidget(oldWidget);
    _sync();
  }

  void _sync() {
    _hints.removeWhere((id, hint) {
      if (widget.markers.any((m) => m.id == id && m.action?.seq == hint.seq)) {
        return false;
      }
      hint.timer.cancel();
      return true;
    });
    for (final m in widget.markers) {
      final action = m.action;
      if (action == null || _hints.containsKey(m.id)) continue;
      _hints[m.id] = (
        seq: action.seq,
        timer: Timer(Duration(milliseconds: _lifetimeMs - action.ageMs), () {
          if (mounted) setState(() {});
        }),
      );
    }
  }

  @override
  void dispose() {
    for (final hint in _hints.values) {
      hint.timer.cancel();
    }
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final visible = <_Marker>[];
    final labels = <Widget>[];
    final pointers = <Widget>[];
    for (final marker in widget.markers) {
      final action = (_hints[marker.id]?.timer.isActive ?? false)
          ? marker.action
          : null;
      final point = marker.point;
      if (point == null && action == null) continue;
      final overlap =
          point != null &&
          widget.markers.any((m) => m.id != marker.id && m.point == point);
      final index = visible.length;
      visible.add(marker);
      labels.add(
        LayoutId(
          key: ValueKey(marker.id),
          id: index,
          child: _Badge(
            marker: marker,
            action: action,
            coordinates: action != null || overlap,
          ),
        ),
      );
      if (point == null) continue;
      final click =
          action?.kind == 'click' && !MediaQuery.disableAnimationsOf(context);
      final painter = _Arrow(widget.viewport, visible, index);
      pointers.add(
        click && action != null && action.ageMs < _pulseMs
            ? _Pulse(
                key: ValueKey((marker.id, action.seq)),
                painter: painter,
                age: action.ageMs,
              )
            : CustomPaint(key: ValueKey(marker.id), painter: painter),
      );
    }
    return Stack(
      fit: StackFit.expand,
      children: [
        CustomMultiChildLayout(
          delegate: _Labels(widget.viewport, visible),
          children: labels,
        ),
        ...pointers,
      ],
    );
  }
}

class _Badge extends StatelessWidget {
  const _Badge({
    required this.marker,
    required this.action,
    required this.coordinates,
  });
  final _Marker marker;
  final DesktopAgentActivity? action;
  final bool coordinates;

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final hint = switch (action?.kind) {
      'move' => l10n.agentMove,
      'click' => l10n.agentClick,
      'drag' => l10n.agentDrag,
      'scroll' => l10n.agentScroll,
      'typing' => l10n.agentTyping,
      'keys' => l10n.agentKeys,
      'accessibility' => l10n.agentAccessibility,
      'focus' => l10n.agentFocus,
      null => null,
      _ => l10n.agentActive,
    };
    final who = marker.name;
    final title = hint == null ? who : '$who · $hint';
    final point = marker.point;
    final bright = Color.lerp(marker.color, Colors.white, 0.76)!;
    return FittedBox(
      fit: BoxFit.scaleDown,
      child: Semantics(
        liveRegion: action != null && action?.kind != 'move',
        excludeSemantics: true,
        label: title,
        child: DecoratedBox(
          decoration: BoxDecoration(
            color: Color.lerp(marker.color, const Color(0xFF101018), 0.56),
            borderRadius: BorderRadius.circular(9),
            border: Border.all(color: bright, width: 1.25),
            boxShadow: const [
              BoxShadow(
                blurRadius: 7,
                offset: Offset(0, 2),
                color: Color(0x40000000),
              ),
            ],
          ),
          child: Padding(
            padding: const EdgeInsets.symmetric(horizontal: 9, vertical: 5),
            child: Row(
              mainAxisSize: MainAxisSize.min,
              children: [
                Icon(marker.icon, size: 16, color: bright),
                const SizedBox(width: 5),
                Text(
                  title,
                  style: TextStyle(
                    fontFamily: uiFontFamily,
                    fontFamilyFallback: uiCjkFallback,
                    color: Colors.white,
                    fontSize: 12,
                    height: 1.25,
                    fontWeight: FontWeight.w600,
                  ),
                ),
                if (coordinates && point != null) ...[
                  const SizedBox(width: 9),
                  Text(
                    '${point.x}, ${point.y}',
                    style: TextStyle(
                      fontFamily: monoFontFamily,
                      color: bright,
                      fontSize: 11,
                      height: 1.25,
                      fontFeatures: const [FontFeature.tabularFigures()],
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
}

/// Fit up to eight labels in the visible part of the transformed screen.
/// Try both sides of each tip, then a new row. A key or an offscreen
/// action without a visible pointer gets a label at the bottom.
class _Labels extends MultiChildLayoutDelegate {
  _Labels(this.viewport, this.markers) : super(relayout: viewport);
  final RemoteViewport viewport;
  final List<_Marker> markers;

  @override
  void performLayout(Size size) {
    if (markers.isEmpty) return;
    final visible = viewport.visibleRect.intersect(Offset.zero & size);
    final room = (visible.isEmpty ? Offset.zero & size : visible).deflate(6);
    final maxWidth = math.max(0.0, room.width);
    final maxHeight = math.max(0.0, room.height / markers.length - 4);
    final constraints = BoxConstraints(
      maxWidth: maxWidth,
      maxHeight: maxHeight,
    );
    final tips = <Offset?>[
      for (final m in markers)
        m.position == null ? null : viewport.toLocal(m.position!),
    ];
    final reserved = <Rect>[
      for (final tip in tips)
        if (tip != null && visible.contains(tip))
          Rect.fromCircle(center: tip, radius: 22),
    ];
    final placed = <Rect>[];
    for (var i = 0; i < markers.length; i++) {
      final child = layoutChild(i, constraints);
      final tip = tips[i];
      final anchor = tip != null && visible.contains(tip) ? tip : null;
      final label = _place(room, anchor, child, placed, reserved);
      positionChild(i, label.topLeft);
      placed.add(label.inflate(2));
    }
  }

  Rect _place(
    Rect room,
    Offset? tip,
    Size size,
    List<Rect> labels,
    List<Rect> tips,
  ) {
    final right = math.max(room.left, room.right - size.width);
    final bottom = math.max(room.top, room.bottom - size.height);
    final x = tip == null ? room.center.dx - size.width / 2 : tip.dx + 27;
    final y = tip == null ? bottom - 26 : tip.dy + 26;
    final left = tip == null ? x : tip.dx - 27 - size.width;
    final above = tip == null ? y : tip.dy - 26 - size.height;
    final xs = x <= right ? [x, left] : [left, x];
    final step = size.height + 5;
    Rect? best;
    var bestCost = double.infinity;
    for (var row = 0; row <= labels.length + 1; row++) {
      for (final cy in [y + row * step, above - row * step]) {
        for (final cx in xs) {
          final candidate =
              Offset(cx.clamp(room.left, right), cy.clamp(room.top, bottom)) &
              size;
          var cost = 0.0;
          for (final other in labels) {
            final area = other.intersect(candidate);
            if (!area.isEmpty) cost += area.width * area.height * 8;
          }
          for (final other in tips) {
            if (other.overlaps(candidate)) cost += 120;
          }
          if (cost == 0) return candidate;
          if (cost < bestCost) {
            bestCost = cost;
            best = candidate;
          }
        }
      }
    }
    return best ?? (room.topLeft & size);
  }

  @override
  bool shouldRelayout(_Labels old) =>
      old.viewport != viewport || old.markers != markers;
}

class _Pulse extends StatefulWidget {
  const _Pulse({super.key, required this.painter, required this.age});
  final _Arrow painter;
  final int age;

  @override
  State<_Pulse> createState() => _PulseState();
}

class _PulseState extends State<_Pulse> with SingleTickerProviderStateMixin {
  late final _clock = AnimationController(
    vsync: this,
    duration: const Duration(milliseconds: _pulseMs),
  )..forward(from: (widget.age / _pulseMs).clamp(0.0, 1.0));

  @override
  void dispose() {
    _clock.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final p = widget.painter;
    return CustomPaint(painter: _Arrow(p.viewport, p.markers, p.index, _clock));
  }
}

class _Arrow extends CustomPainter {
  _Arrow(this.viewport, this.markers, this.index, [this.clock])
    : super(repaint: Listenable.merge([viewport, clock]));
  final RemoteViewport viewport;
  final List<_Marker> markers;
  final int index;
  final Animation<double>? clock;

  static final _path = Path()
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
    final marker = markers[index];
    final tip = viewport.toLocal(marker.position!);
    final room = viewport.visibleRect.intersect(Offset.zero & size);
    if (!room.contains(tip)) return;
    var neighbours = 0;
    for (var i = 0; i < index; i++) {
      final other = markers[i].position;
      if (other != null &&
          (viewport.toLocal(other) - tip).distanceSquared < 324) {
        neighbours++;
      }
    }
    canvas.save();
    canvas.clipRect(room);
    canvas.translate(tip.dx, tip.dy);
    final ring = clock?.value ?? 1;
    if (ring < 1) {
      final radius = 6 + 24 * Curves.easeOut.transform(ring);
      final paint = Paint()
        ..style = PaintingStyle.stroke
        ..strokeWidth = 5
        ..color = Colors.white.withValues(alpha: 1 - ring);
      canvas.drawCircle(Offset.zero, radius, paint);
      paint
        ..strokeWidth = 3
        ..color = marker.color.withValues(alpha: 1 - ring);
      canvas.drawCircle(Offset.zero, radius, paint);
    }
    if (marker.mine) {
      // The local system pointer still shows the app's text/resize shape.
      final outline = Paint()
        ..style = PaintingStyle.stroke
        ..strokeWidth = 4
        ..color = Colors.white;
      canvas.drawCircle(Offset.zero, 7, outline);
      outline
        ..strokeWidth = 2.25
        ..color = marker.color;
      canvas.drawCircle(Offset.zero, 7, outline);
    } else {
      // Fan coincident arrows around the exact physical hit point.
      final flipX =
          tip.dx + 24 > room.right ||
          (tip.dx - 24 >= room.left && neighbours.isOdd);
      final flipY =
          tip.dy + 27 > room.bottom ||
          (tip.dy - 27 >= room.top &&
              (neighbours % 4 == 1 || neighbours % 4 == 2));
      canvas.scale(flipX ? -1 : 1, flipY ? -1 : 1);
      canvas.drawShadow(_path, Colors.black, 3, false);
      canvas.drawPath(
        _path,
        Paint()
          ..style = PaintingStyle.stroke
          ..strokeWidth = 3
          ..strokeJoin = StrokeJoin.round
          ..color = Colors.white,
      );
      canvas.drawPath(_path, Paint()..color = marker.color);
    }
    canvas.restore();
  }

  @override
  bool shouldRepaint(_Arrow old) =>
      old.viewport != viewport ||
      old.markers != markers ||
      old.index != index ||
      old.clock != clock;
}

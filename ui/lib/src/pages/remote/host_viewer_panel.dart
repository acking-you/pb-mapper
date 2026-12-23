import 'dart:async';

import 'package:flutter/material.dart';
import 'package:pb_mapper_ui/src/common/l10n_extension.dart';
import 'package:pb_mapper_ui/src/pages/remote/remote_format.dart';
import 'package:pb_mapper_ui/src/shell/app_scope.dart';
import 'package:pb_mapper_ui/src/shell/sharing_indicator.dart';
import 'package:pb_mapper_ui/src/state/desktop_store.dart';
import 'package:pb_mapper_ui/src/theme/app_icons.dart';
import 'package:pb_mapper_ui/src/theme/app_theme.dart';
import 'package:pb_mapper_ui/src/theme/metrics.dart';

/// Who is viewing this computer, with Make view-only and Disconnect viewer.
/// While it is in view, the title bar needs no capsule for the same
/// controls (D15); scrolled out of view, the fallback pill offers them.
class ViewerPanel extends StatefulWidget {
  const ViewerPanel({
    super.key,
    required this.viewer,
    this.viewers = const [],
    required this.controlAllowed,
    required this.desktop,
  });

  final DesktopHostViewer viewer;
  final List<DesktopHostViewer> viewers;
  final bool controlAllowed;
  final DesktopStore desktop;

  @override
  State<ViewerPanel> createState() => _ViewerPanelState();
}

class _ViewerPanelState extends State<ViewerPanel> {
  Timer? _tick;
  SharingChrome? _chrome;

  /// The list the panel scrolls in: mounted is not the same as in view.
  ScrollableState? _scrollable;

  /// Its position, which the list replaces when its own dependencies
  /// change; listened to for as long as it is the list's.
  ScrollPosition? _position;
  bool _inView = true, _checkScheduled = false;

  @override
  void initState() {
    super.initState();
    // The connected time is in minutes: a refresh twice a minute keeps it.
    _tick = Timer.periodic(const Duration(seconds: 30), (_) {
      if (mounted) setState(() {});
    });
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    final chrome = AppScope.maybeOf(context)?.sharing;
    if (!identical(chrome, _chrome)) {
      _chrome?.setReachable(this, false);
      // Taken to be in view until the first layout says otherwise, so
      // arriving on the page never flashes the fallback.
      _inView = true;
      _chrome = chrome?..setReachable(this, true);
    }
    // Depends on the list's scope, so a new position lands here too.
    _scrollable = Scrollable.maybeOf(context);
    final position = _scrollable?.position;
    if (!identical(position, _position)) {
      _position?.removeListener(_scheduleCheck);
      _position = position?..addListener(_scheduleCheck);
    }
  }

  /// Whether the whole panel lies inside its scrollable's viewport.
  void _checkInView() {
    if (!mounted) return;
    final box = context.findRenderObject();
    final view = _scrollable?.context.findRenderObject();
    if (box is! RenderBox || !box.hasSize) return;
    var inView = true;
    if (view is RenderBox && view.hasSize) {
      final top = box.localToGlobal(Offset.zero, ancestor: view).dy;
      inView = top >= 0 && top + box.size.height <= view.size.height;
    }
    if (inView == _inView) return;
    _inView = inView;
    _chrome?.setReachable(this, inView);
  }

  /// Checks once the frame is laid out: after a scroll, or a build that may
  /// have moved the panel.
  void _scheduleCheck() {
    if (_checkScheduled) return;
    _checkScheduled = true;
    WidgetsBinding.instance.addPostFrameCallback((_) {
      _checkScheduled = false;
      _checkInView();
    });
  }

  @override
  void dispose() {
    _tick?.cancel();
    _position?.removeListener(_scheduleCheck);
    _chrome?.setReachable(this, false);
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    _scheduleCheck();
    final l10n = context.l10n;
    final scheme = Theme.of(context).colorScheme;
    final viewers = widget.viewers.isNotEmpty
        ? widget.viewers
        : [widget.viewer];
    final active = [
      for (final v in viewers)
        if (!v.paused) v,
    ];
    final controllingCount = [
      for (final v in active)
        if (v.controlling) v,
    ].length;
    final headline = active.isEmpty
        ? l10n.sharingViewerPaused
        : controllingCount > 0
        ? l10n.hostViewersControlling(controllingCount)
        : l10n.hostViewersWatching(active.length);
    String viewerMeta(DesktopHostViewer v) {
      final duration = formatSessionDuration(
        context,
        DateTime.now().difference(v.since),
      );
      return v.path == 'direct' || v.path == 'relay'
          ? l10n.hostViewerMeta(pathLabel(context, v.path), duration)
          : duration;
    }

    final meta = [
      for (final v in viewers)
        v.controlRequested
            ? l10n.ownerRequestNotice(viewerMeta(v))
            : viewerMeta(v),
    ].join('  ·  ');
    final small = ButtonStyle(
      minimumSize: const WidgetStatePropertyAll(Size(0, 32)),
      padding: const WidgetStatePropertyAll(
        EdgeInsets.symmetric(horizontal: 12),
      ),
      shape: WidgetStatePropertyAll(
        RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(kControlRadius),
        ),
      ),
      textStyle: WidgetStatePropertyAll(
        buttonLabel(context, 13, weight: FontWeight.w400),
      ),
    );
    final actions = [
      if (widget.controlAllowed)
        OutlinedButton(
          key: const Key('host-make-view-only'),
          style: small,
          onPressed: () => unawaited(widget.desktop.allowControl(false)),
          child: Text(l10n.hostMakeViewOnly),
        ),
      TextButton(
        key: const Key('host-disconnect-viewer'),
        style: small,
        onPressed: widget.desktop.endViewerSession,
        child: Text(l10n.hostDisconnectViewer),
      ),
    ];
    final text = Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Text(
          headline,
          style: const TextStyle(fontSize: 14.5, fontWeight: FontWeight.w600),
        ),
        const SizedBox(height: 2),
        Text(
          meta,
          style: TextStyle(fontSize: 12.5, color: scheme.onSurfaceVariant),
        ),
      ],
    );
    return Container(
      key: const Key('host-viewer'),
      padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 14),
      decoration: BoxDecoration(
        color: cardFieldFill(scheme),
        borderRadius: BorderRadius.circular(kRowRadius),
      ),
      child: LayoutBuilder(
        builder: (context, box) {
          final icon = Icon(
            AppIcons.remoteDevices,
            size: AppIconSize.nav,
            color: signalColor(scheme),
          );
          // The buttons go under the words when beside them the words would
          // keep less than 160 px.
          final label = buttonLabel(context, 13, weight: FontWeight.w400);
          final buttons =
              [
                if (widget.controlAllowed) l10n.hostMakeViewOnly,
                l10n.hostDisconnectViewer,
              ].fold(
                0.0,
                (sum, s) =>
                    sum + 8 + 24 + measureTextLine(context, s, label).width,
              );
          if (box.maxWidth - 32 - buttons < 160) {
            return Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Row(
                  children: [
                    icon,
                    const SizedBox(width: 12),
                    Expanded(child: text),
                  ],
                ),
                const SizedBox(height: 10),
                Wrap(spacing: 8, runSpacing: 8, children: actions),
              ],
            );
          }
          return Row(
            children: [
              icon,
              const SizedBox(width: 12),
              Expanded(child: text),
              for (final action in actions) ...[
                const SizedBox(width: 8),
                action,
              ],
            ],
          );
        },
      ),
    );
  }
}

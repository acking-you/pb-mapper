import 'dart:async';
import 'dart:io' show Platform;

import 'package:flutter/material.dart';
import 'package:pb_mapper_ui/src/common/l10n_extension.dart';
import 'package:pb_mapper_ui/src/pages/remote/host_parts.dart';
import 'package:pb_mapper_ui/src/pages/remote/host_sharing.dart';
import 'package:pb_mapper_ui/src/pages/remote/host_tiles.dart';
import 'package:pb_mapper_ui/src/pages/remote/phone_widgets.dart';
import 'package:pb_mapper_ui/src/pages/remote/remote_format.dart';
import 'package:pb_mapper_ui/src/shell/app_scope.dart';
import 'package:pb_mapper_ui/src/state/desktop_store.dart';
import 'package:pb_mapper_ui/src/theme/app_icons.dart';
import 'package:pb_mapper_ui/src/theme/app_theme.dart';

export 'host_parts.dart' show HostCardPhase, defaultServiceName, hostCardPhase;
export 'host_viewer_panel.dart' show ViewerPanel;

/// This device as a host: one button until it is shared, which opens
/// everything an invitation can, then its invitation, who is there and
/// what it opens. An Android phone asks Android first, each time. It
/// listens to the host value alone.
class HostCard extends StatelessWidget {
  const HostCard({super.key});

  @override
  Widget build(BuildContext context) {
    final desktop = AppScope.of(context).store.desktop;
    return ValueListenableBuilder<DesktopHostView>(
      valueListenable: desktop.hostView,
      builder: (context, v, _) => switch (hostCardPhase(v)) {
        HostCardPhase.loading => HostPlate(
          children: [
            HostHeader(
              active: false,
              subtitle: '',
              phone: v.phone,
              trailing: const SizedBox.square(
                dimension: 16,
                child: CircularProgressIndicator(strokeWidth: 2),
              ),
            ),
            if (v.error != null) HostError(v),
          ],
        ),
        HostCardPhase.unsupported => const SizedBox.shrink(),
        HostCardPhase.notEnabled ||
        HostCardPhase.enabling ||
        HostCardPhase.restarting => _SetupCard(view: v),
        HostCardPhase.sharing ||
        HostCardPhase.paused => HostSharingCard(view: v),
      },
    );
  }
}

/// The one button. This app then shares the desktop itself, which is what
/// carries files, the clipboard, SSH and agents' tools; Windows' background
/// service, which reaches UAC and the lock screen but carries none of them,
/// is the quiet second choice.
class _SetupCard extends StatefulWidget {
  const _SetupCard({required this.view});

  final DesktopHostView view;

  @override
  State<_SetupCard> createState() => _SetupCardState();
}

class _SetupCardState extends State<_SetupCard> {
  /// The owner declined Android's dialog the last time: said quietly, since
  /// nothing failed.
  bool _declined = false;

  bool get _canControl => widget.view.permissions?.input ?? true;

  Future<void> _share() async {
    final desktop = AppScope.of(context).store.desktop;
    final v = widget.view;
    final control = _canControl;
    setState(() => _declined = false);
    await chooseEverything(context);
    if (v.phone) {
      final outcome = await desktop.sharePhone(allowControl: control);
      if (mounted && outcome == PhoneShare.declined) {
        setState(() => _declined = true);
      }
      return;
    }
    await _enable(desktop, ordinaryOnly: true);
  }

  Future<void> _enable(
    DesktopStore desktop, {
    required bool ordinaryOnly,
  }) async {
    final v = widget.view;
    final display = v.displayId ?? v.displays.firstOrNull?.id;
    if (display == null) return;
    await desktop.enableHost(
      displayId: display,
      allowControl: _canControl,
      service: v.service ?? defaultServiceName(Platform.localHostname),
      ordinaryOnly: ordinaryOnly,
    );
  }

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final scheme = Theme.of(context).colorScheme;
    final v = widget.view;
    final phase = hostCardPhase(v);
    final busy = phase != HostCardPhase.notEnabled;
    // Enabling reads the remembered grant too, and would fail the same way;
    // without Screen Recording it cannot share at all.
    final ready =
        !busy &&
        (v.phone ||
            (v.displays.isNotEmpty && !v.trustUnreadable && v.supported));
    final quiet = TextStyle(
      fontSize: 12.5,
      height: 1.5,
      color: quietText(scheme),
    );
    return HostPlate(
      children: [
        HostHeader(
          phone: v.phone,
          active: false,
          subtitle: l10n.hostOff,
          trailing: notSharingPill(context),
        ),
        if (v.error != null) HostError(v),
        Text(
          v.phone ? l10n.phoneSetupHeadline : l10n.setupHeadline,
          style: const TextStyle(
            fontSize: 20,
            fontWeight: FontWeight.w600,
            height: 1.35,
          ),
        ),
        HostTileRow(
          tiles: [
            HostTile(icon: AppIcons.control, label: l10n.capControl),
            if (!v.phone) HostTile(icon: AppIcons.agent, label: l10n.capAgents),
            HostTile(icon: AppIcons.attach, label: l10n.capFiles),
            HostTile(icon: AppIcons.clipboard, label: l10n.capClipboard),
            if (!v.phone) const HostTile(icon: AppIcons.key, label: 'SSH'),
          ],
        ),
        if (v.permissions case final permissions?
            when !permissions.complete && !v.phone)
          HostPermissions(permissions: permissions),
        if (v.phone && !_canControl)
          PhoneAccessibilityNotice(
            prefix: 'host',
            text: l10n.phoneControlNeedsAccessibility,
          ),
        FilledButton.icon(
          key: const Key('host-enable'),
          style: FilledButton.styleFrom(
            minimumSize: const Size.fromHeight(48),
            textStyle: buttonLabel(context, 15, weight: FontWeight.w600),
          ),
          onPressed: ready ? () => unawaited(_share()) : null,
          icon: busy
              ? const SizedBox.square(
                  dimension: 18,
                  child: CircularProgressIndicator(strokeWidth: 2),
                )
              : const Icon(AppIcons.screenShare, size: AppIconSize.button),
          label: Text(switch (phase) {
            HostCardPhase.restarting => l10n.hostRestarting,
            HostCardPhase.enabling when v.phone => l10n.phoneShareWaiting,
            HostCardPhase.enabling => l10n.hostEnabling,
            _ => v.phone ? l10n.phoneShare : l10n.hostEnable,
          }),
        ),
        Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Text(
              v.phone ? l10n.phoneSetupBody : l10n.hostGrantNote,
              style: quiet,
            ),
            if (_declined)
              Padding(
                padding: const EdgeInsets.only(top: 8),
                child: Text(
                  l10n.phoneShareDeclined,
                  key: const Key('phone-share-declined'),
                  style: quiet,
                ),
              ),
            if (v.backgroundService)
              Align(
                alignment: AlignmentDirectional.centerStart,
                child: TextButton(
                  key: const Key('host-enable-service'),
                  style: TextButton.styleFrom(
                    foregroundColor: signalColor(scheme),
                    padding: EdgeInsets.zero,
                    minimumSize: const Size(0, 36),
                    textStyle: buttonLabel(
                      context,
                      13,
                      weight: FontWeight.w400,
                    ),
                  ),
                  onPressed: ready
                      ? () => unawaited(
                          _enable(
                            AppScope.of(context).store.desktop,
                            ordinaryOnly: false,
                          ),
                        )
                      : null,
                  child: Text(l10n.setupKeepService),
                ),
              ),
          ],
        ),
      ],
    );
  }
}

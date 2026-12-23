import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:pb_mapper_ui/src/common/app_toast.dart';
import 'package:pb_mapper_ui/src/common/l10n_extension.dart';
import 'package:pb_mapper_ui/src/pages/remote/host_more.dart';
import 'package:pb_mapper_ui/src/pages/remote/host_parts.dart';
import 'package:pb_mapper_ui/src/pages/remote/host_tiles.dart';
import 'package:pb_mapper_ui/src/pages/remote/host_viewer_panel.dart';
import 'package:pb_mapper_ui/src/pages/remote/invite_qr.dart';
import 'package:pb_mapper_ui/src/pages/remote/operator_settings.dart';
import 'package:pb_mapper_ui/src/pages/remote/phone_widgets.dart';
import 'package:pb_mapper_ui/src/pages/remote/remote_format.dart';
import 'package:pb_mapper_ui/src/shell/app_scope.dart';
import 'package:pb_mapper_ui/src/state/desktop_store.dart';
import 'package:pb_mapper_ui/src/theme/app_icons.dart';
import 'package:pb_mapper_ui/src/theme/app_theme.dart';
import 'package:pb_mapper_ui/src/theme/motion.dart';
import 'package:pb_mapper_ui/src/widgets/status.dart';

/// This device shared, or able to resume: who is there, its invitation,
/// what the invitation opens, and the way to stop. Everything set once is
/// folded under More settings.
class HostSharingCard extends StatefulWidget {
  const HostSharingCard({super.key, required this.view});

  final DesktopHostView view;

  @override
  State<HostSharingCard> createState() => _HostSharingCardState();
}

class _HostSharingCardState extends State<HostSharingCard> {
  bool _more = false;

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final scheme = Theme.of(context).colorScheme;
    final desktop = AppScope.of(context).store.desktop;
    final v = widget.view;
    final sharing = hostCardPhase(v) == HostCardPhase.sharing;
    final service = v.service ?? '';
    final viewer = v.viewer;
    final fold = _more
        ? Padding(
            padding: const EdgeInsets.fromLTRB(8, 6, 8, 0),
            child: HostMore(view: v),
          )
        : const SizedBox(width: double.infinity);
    return HostPlate(
      children: [
        HostHeader(
          phone: v.phone,
          active: true,
          subtitle: service.startsWith('desktop:')
              ? service.substring('desktop:'.length)
              : service,
          trailing: sharing
              ? StatusChip(
                  inkLabel: true,
                  color: successColor(scheme),
                  label: l10n.hostSharing,
                )
              : notSharingPill(context),
        ),
        if (v.error != null) HostError(v),
        if (v.held) HeldNotice(desktop: desktop),
        if (v.otherRelay case final relay?)
          OtherRelayNotice(
            relay: relay,
            busy: v.enabling,
            desktop: desktop,
            phone: v.phone,
          ),
        if (sharing && viewer != null)
          ViewerPanel(
            viewer: viewer,
            viewers: v.viewers,
            controlAllowed: v.controlAllowed,
            desktop: desktop,
          ),
        if (v.displayMode case final mode? when !v.phone)
          DisplayModeNotice(mode: mode, desktop: desktop),
        if (v.permissions case final permissions?
            when !permissions.complete && !v.phone)
          HostPermissions(permissions: permissions),
        if (!sharing && v.otherRelay == null && !v.held && !v.phone)
          // A phone never pauses: Android asks again at its setup.
          FilledButton.icon(
            key: const Key('host-start'),
            style: FilledButton.styleFrom(
              minimumSize: const Size.fromHeight(46),
              textStyle: buttonLabel(context, 15, weight: FontWeight.w600),
            ),
            onPressed: v.enabling ? null : desktop.resumeHost,
            icon: v.enabling
                ? const SizedBox.square(
                    dimension: 16,
                    child: CircularProgressIndicator(strokeWidth: 2),
                  )
                : const Icon(AppIcons.screenShare, size: AppIconSize.button),
            label: Text(v.enabling ? l10n.hostEnabling : l10n.hostStart),
          ),
        if (v.invitation case final invitation? when sharing)
          InviteActions(
            invitation: invitation,
            phone: v.phone,
            roles: v.paired && v.controlAllowed && !v.enabling ? desktop : null,
            paired: v.paired,
          ),
        HostTiles(view: v),
        if (v.phone && v.permissions?.input == false)
          PhoneAccessibilityNotice(
            prefix: 'host',
            text: l10n.phoneControlNeedsAccessibility,
          ),
        if (v.phone && sharing) const PhoneBatteryHint(),
        Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Divider(height: 1, color: scheme.outlineVariant),
            const SizedBox(height: 6),
            Wrap(
              alignment: WrapAlignment.spaceBetween,
              children: [
                // A held grant is managed once its helper is updated, never
                // started, stopped or set up over from here (the notice).
                if (sharing && !v.held)
                  TextButton(
                    key: const Key('host-stop'),
                    style: TextButton.styleFrom(
                      foregroundColor: scheme.error,
                      padding: const EdgeInsets.symmetric(horizontal: 8),
                      textStyle: buttonLabel(
                        context,
                        14,
                        weight: FontWeight.w500,
                      ),
                    ),
                    onPressed: desktop.stopHost,
                    child: Text(l10n.hostStop),
                  )
                else
                  const SizedBox.shrink(),
                TextButton.icon(
                  key: const Key('host-more'),
                  style: TextButton.styleFrom(
                    foregroundColor: scheme.onSurfaceVariant,
                    padding: const EdgeInsets.symmetric(horizontal: 8),
                    textStyle: buttonLabel(
                      context,
                      14,
                      weight: FontWeight.w400,
                    ),
                  ),
                  onPressed: () => setState(() => _more = !_more),
                  iconAlignment: IconAlignment.end,
                  icon: Icon(
                    _more ? AppIcons.chevronDown : AppIcons.chevronRight,
                    size: AppIconSize.inline,
                  ),
                  label: Text(l10n.hostMore),
                ),
              ],
            ),
            if (Motion.reduced(context))
              fold
            else
              AnimatedSize(
                duration: Motion.medium,
                curve: Motion.move,
                alignment: Alignment.topCenter,
                child: fold,
              ),
          ],
        ),
      ],
    );
  }
}

/// The private invitation: Copy, and its QR code on request, which hides
/// again whenever the page is left or the app stops being in front (§6.3).
/// It is a bearer secret, so the page never shows it. With [roles], its
/// owner's and an agent's own are issued here too.
class InviteActions extends StatefulWidget {
  const InviteActions({
    super.key,
    required this.invitation,
    this.phone = false,
    this.paired = false,
    this.roles,
  });

  final String invitation;

  /// A phone's: its QR code adds a phone.
  final bool phone;

  /// [invitation] only shows the screen.
  final bool paired;
  final DesktopStore? roles;

  @override
  State<InviteActions> createState() => _InviteActionsState();
}

class _InviteActionsState extends State<InviteActions> {
  bool _showQr = false;
  late final AppLifecycleListener _lifecycle;

  @override
  void initState() {
    super.initState();
    // Never in a task-switcher snapshot.
    _lifecycle = AppLifecycleListener(
      onInactive: _hide,
      onHide: _hide,
      onPause: _hide,
    );
  }

  void _hide() {
    if (_showQr && mounted) setState(() => _showQr = false);
  }

  @override
  void didUpdateWidget(InviteActions old) {
    super.didUpdateWidget(old);
    if (old.invitation != widget.invitation) _showQr = false;
  }

  @override
  void deactivate() {
    _showQr = false;
    super.deactivate();
  }

  @override
  void dispose() {
    _lifecycle.dispose();
    super.dispose();
  }

  Future<void> _copy() async {
    final copied = context.l10n.hostInviteCopied;
    await Clipboard.setData(ClipboardData(text: widget.invitation));
    if (mounted) showToast(context, copied, kind: ToastKind.success);
  }

  Widget _copyButton(VoidCallback onPressed, {bool menu = false}) =>
      FilledButton.icon(
        key: const Key('host-copy'),
        style: FilledButton.styleFrom(
          minimumSize: const Size.fromHeight(44),
          textStyle: buttonLabel(context, 14, weight: FontWeight.w600),
        ),
        onPressed: onPressed,
        icon: Icon(
          menu ? AppIcons.chevronDown : AppIcons.copy,
          size: AppIconSize.inline,
        ),
        label: Text(context.l10n.hostInviteCopy),
      );

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final scheme = Theme.of(context).colorScheme;
    final roles = widget.roles;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        Row(
          children: [
            Expanded(
              flex: 3,
              child: roles == null
                  ? _copyButton(() => unawaited(_copy()))
                  : MenuAnchor(
                      menuChildren: [
                        MenuItemButton(
                          key: const Key('host-copy-view'),
                          onPressed: () => unawaited(_copy()),
                          child: Text(l10n.hostInviteView),
                        ),
                        for (final (role, label) in [
                          ('owner', l10n.hostInviteOwner),
                          ('agent', l10n.hostInviteAgent),
                        ])
                          MenuItemButton(
                            key: Key('host-copy-$role'),
                            onPressed: () =>
                                unawaited(copyRoleGrant(context, roles, role)),
                            child: Text(label),
                          ),
                      ],
                      builder: (context, menu, _) => _copyButton(
                        () => menu.isOpen ? menu.close() : menu.open(),
                        menu: true,
                      ),
                    ),
            ),
            const SizedBox(width: 8),
            Expanded(
              flex: 2,
              child: OutlinedButton.icon(
                key: const Key('host-qr'),
                style: OutlinedButton.styleFrom(
                  minimumSize: const Size.fromHeight(44),
                  textStyle: buttonLabel(context, 14, weight: FontWeight.w500),
                ),
                onPressed: () => setState(() => _showQr = !_showQr),
                icon: const Icon(AppIcons.qrCode, size: AppIconSize.inline),
                label: Text(_showQr ? l10n.hostQrHide : l10n.hostQr),
              ),
            ),
          ],
        ),
        if (_showQr) ...[
          const SizedBox(height: 12),
          Center(
            child: InviteQrPanel(
              invitation: widget.invitation,
              phone: widget.phone,
            ),
          ),
        ],
        const SizedBox(height: 8),
        Text(
          widget.paired ? l10n.pairedInviteHelp : l10n.hostInviteHelp,
          style: TextStyle(
            fontSize: 12.5,
            height: 1.45,
            color: quietText(scheme),
          ),
        ),
      ],
    );
  }
}

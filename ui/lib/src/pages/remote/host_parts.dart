import 'dart:async';
import 'dart:io' show File, Platform;

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:pb_mapper_ui/l10n/app_localizations.dart';
import 'package:pb_mapper_ui/src/common/l10n_extension.dart';
import 'package:pb_mapper_ui/src/common/permission_card.dart';
import 'package:pb_mapper_ui/src/pages/remote/remote_format.dart';
import 'package:pb_mapper_ui/src/shell/app_scope.dart';
import 'package:pb_mapper_ui/src/state/desktop_store.dart';
import 'package:pb_mapper_ui/src/theme/app_icons.dart';
import 'package:pb_mapper_ui/src/theme/app_theme.dart';
import 'package:pb_mapper_ui/src/theme/metrics.dart';
import 'package:pb_mapper_ui/src/widgets/status.dart';
import 'package:pb_mapper_ui/src/widgets/surfaces.dart';
import 'package:url_launcher/url_launcher.dart';

/// What the cards of this device as a host share: its phase, the plate and
/// its first row, what went wrong, and the notices that ask for one thing.

/// Where this computer stands as a host, for its card.
enum HostCardPhase {
  loading,
  unsupported,
  notEnabled,
  enabling,
  restarting,
  sharing,
  paused,
}

/// Pure: one host value in, one phase out. Resuming a configured host keeps
/// its card; only a first enable shows the setup steps while it runs. A
/// missing permission keeps the card, which asks for it.
HostCardPhase hostCardPhase(DesktopHostView v) => switch (v) {
  _ when !v.loaded => HostCardPhase.loading,
  _ when !v.supported && !v.needsPermission => HostCardPhase.unsupported,
  _ when v.restarting => HostCardPhase.restarting,
  _ when v.enabling && !v.sharing && !v.configured => HostCardPhase.enabling,
  _ when v.sharing => HostCardPhase.sharing,
  _ when v.configured => HostCardPhase.paused,
  _ => HostCardPhase.notEnabled,
};

/// `desktop:` and [hostname] reduced to what a service name may hold
/// (`valid_service`): lowercase `[a-z0-9._-]`, at most 120 characters.
String defaultServiceName(String hostname) {
  final name = hostname.toLowerCase().replaceAll(RegExp(r'[^a-z0-9._-]'), '');
  if (name.isEmpty) return 'desktop:computer';
  return 'desktop:${name.length > 120 ? name.substring(0, 120) : name}';
}

class HostPlate extends StatelessWidget {
  const HostPlate({super.key, required this.children});

  final List<Widget> children;

  @override
  Widget build(BuildContext context) => RaisedSurface(
    radius: kCardRadius,
    child: Padding(
      padding: const EdgeInsets.all(20),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          for (final (i, child) in children.indexed) ...[
            if (i > 0) const SizedBox(height: 16),
            child,
          ],
        ],
      ),
    ),
  );
}

/// One thing to know or to settle, in a line: an icon, the words and the
/// action that settles it. Amber, unless [quiet].
class HostHint extends StatelessWidget {
  const HostHint({
    super.key,
    required this.icon,
    required this.text,
    this.quiet = false,
    this.busy = false,
    this.action,
    this.actionKey,
    this.onPressed,
  });

  final IconData icon;
  final String text;
  final bool quiet, busy;
  final String? action;
  final Key? actionKey;
  final VoidCallback? onPressed;

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    final tint = quiet ? scheme.onSurfaceVariant : cautionColor(scheme);
    return Container(
      padding: const EdgeInsetsDirectional.fromSTEB(14, 6, 6, 6),
      constraints: const BoxConstraints(minHeight: 44),
      decoration: BoxDecoration(
        color: quiet ? cardFieldFill(scheme) : tint.withValues(alpha: 0.12),
        borderRadius: BorderRadius.circular(kRowRadius),
      ),
      child: Row(
        children: [
          Icon(icon, size: AppIconSize.inline, color: tint),
          const SizedBox(width: 12),
          Expanded(
            child: Text(
              text,
              style: const TextStyle(fontSize: 13, height: 1.45),
            ),
          ),
          if (action case final action?)
            TextButton(
              key: actionKey,
              style: TextButton.styleFrom(
                minimumSize: const Size(0, 34),
                padding: const EdgeInsets.symmetric(horizontal: 10),
                textStyle: buttonLabel(context, 13, weight: FontWeight.w600),
              ),
              onPressed: busy ? null : onPressed,
              child: busy
                  ? const SizedBox.square(
                      dimension: 14,
                      child: CircularProgressIndicator(strokeWidth: 2),
                    )
                  : Text(action),
            )
          else
            const SizedBox(width: 8),
        ],
      ),
    );
  }
}

/// The card's first row: the computer's tile, its title and a line under
/// it, and a status pill. A [phone] is named and drawn as one.
class HostHeader extends StatelessWidget {
  const HostHeader({
    super.key,
    required this.active,
    required this.subtitle,
    this.trailing,
    this.phone = false,
  });

  /// Blue: this computer is shared, or can resume sharing.
  final bool active;
  final String subtitle;
  final Widget? trailing;
  final bool phone;

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    return Row(
      children: [
        Container(
          width: 44,
          height: 44,
          decoration: BoxDecoration(
            color: active ? scheme.tertiaryContainer : cardFieldFill(scheme),
            borderRadius: BorderRadius.circular(12),
          ),
          child: Icon(
            phone ? AppIcons.phoneLarge : AppIcons.remoteLarge,
            size: AppIconSize.tile,
            color: active ? signalColor(scheme) : scheme.onSurfaceVariant,
          ),
        ),
        const SizedBox(width: 14),
        Expanded(
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Text(
                phone
                    ? context.l10n.hostThisPhone
                    : context.l10n.hostThisComputer,
                style: const TextStyle(
                  fontSize: 17,
                  fontWeight: FontWeight.w600,
                ),
              ),
              const SizedBox(height: 2),
              Text(
                subtitle,
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: TextStyle(fontSize: 12.5, color: quietText(scheme)),
              ),
            ],
          ),
        ),
        if (trailing case final trailing?) ...[
          const SizedBox(width: 10),
          trailing,
        ],
      ],
    );
  }
}

/// The grey pill of a computer that is not sharing.
Widget notSharingPill(BuildContext context) => StatusChip(
  color: onSurfaceMuted(Theme.of(context).colorScheme),
  label: context.l10n.remoteNotSharing,
);

/// The host's error, under the header in every phase. A remembered grant
/// that cannot be read is mended only by revoking it, so its error carries
/// that action.
class HostError extends StatelessWidget {
  const HostError(this.view, {super.key});
  final DesktopHostView view;

  @override
  Widget build(BuildContext context) {
    final error = view.error;
    if (error == null) return const SizedBox.shrink();
    final scheme = Theme.of(context).colorScheme;
    final text = Text(
      hostErrorText(context.l10n, view, error),
      key: const Key('host-error'),
      style: TextStyle(fontSize: 12.5, color: scheme.error),
    );
    if (!view.trustUnreadable) return text;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        text,
        const SizedBox(height: 10),
        OutlinedButton.icon(
          key: const Key('host-error-revoke'),
          style: OutlinedButton.styleFrom(
            minimumSize: const Size(0, 36),
            padding: const EdgeInsets.symmetric(horizontal: 14),
            foregroundColor: scheme.error,
            side: BorderSide(color: scheme.error),
            textStyle: buttonLabel(context, 13, weight: FontWeight.w500),
          ),
          onPressed: () => unawaited(
            revokeInvitation(context, AppScope.of(context).store.desktop),
          ),
          icon: const Icon(AppIcons.screenShareOff, size: AppIconSize.inline),
          label: Text(context.l10n.hostRevokeUnreadable),
        ),
      ],
    );
  }
}

/// The host's [failure] as [view]'s card says it: a helper that cannot be
/// used is explained with the action that mends it there; anything else is
/// its message. That action is Use the background service, or More's
/// Install where the service has this computer already. Another user's
/// service is beyond every action here.
String hostErrorText(
  AppLocalizations l10n,
  DesktopHostView view,
  DesktopFailure failure,
) {
  final phase = hostCardPhase(view);
  final setup = phase != HostCardPhase.sharing && phase != HostCardPhase.paused;
  final install = setup
      ? l10n.hostUseServiceAction
      : '${l10n.hostMore} › '
            '${view.background ? l10n.hostHelperInstall : l10n.hostUseServiceAction}';
  return switch (failure.code) {
    'HELPER_FOREIGN_APP' => l10n.hostErrorHelperForeignApp(install),
    'HELPER_OUTDATED' => l10n.hostErrorHelperOutdated(install),
    'HELPER_MISSING' => l10n.hostErrorHelperMissing(install),
    'HELPER_UNVERIFIED' => l10n.hostErrorHelperUnverified(install),
    'HELPER_OTHER_OWNER' => l10n.hostErrorHelperOtherOwner,
    // On a phone: Android's consent went before the host started.
    'PERMISSION_MISSING' =>
      view.phone
          ? l10n.phoneSharePermissionMissing
          : l10n.hostPermissionMissing,
    'HELPER_STOPPED' => l10n.hostErrorHelperStopped(
      setup
          ? l10n.hostUseServiceAction
          : '${l10n.hostMore} › ${l10n.hostHelperDisable}',
    ),
    _ => failure.toString(),
  };
}

/// Revokes the invitation once the user confirms it. A [phone]'s one
/// identity serves its shared screen and its agents: both invitations go.
Future<void> revokeInvitation(
  BuildContext context,
  DesktopStore desktop, {
  bool phone = false,
}) async {
  final l10n = context.l10n;
  final yes = await confirmDestructive(
    context,
    title: l10n.hostRevokeConfirmTitle,
    body: phone ? l10n.phoneRevokeConfirmBody : l10n.hostRevokeConfirmBody,
    action: l10n.hostRevokeAction,
  );
  if (yes) await desktop.revokeTrust();
}

/// The permissions macOS asks the owner for before this computer is shared
/// and controlled, each one still missing with the way to grant it: the
/// system's own prompt the first time, then System Settings, where the app
/// is listed.
class HostPermissions extends StatefulWidget {
  const HostPermissions({super.key, required this.permissions});

  final DesktopHostPermissions permissions;

  @override
  State<HostPermissions> createState() => _HostPermissionsState();
}

class _HostPermissionsState extends State<HostPermissions> {
  /// The Privacy & Security pane of each permission.
  static const _screenCapture =
      'x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture';
  static const _accessibility =
      'x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility';
  static const _appLocation = MethodChannel('pb_mapper/app_location');

  bool _help = false;

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final permissions = widget.permissions;
    final small = TextButton.styleFrom(
      minimumSize: const Size(0, 32),
      padding: const EdgeInsets.symmetric(horizontal: 8),
      foregroundColor: quietText(Theme.of(context).colorScheme),
      textStyle: buttonLabel(context, 12.5, weight: FontWeight.w400),
    );
    return Column(
      key: const Key('host-permissions'),
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        if (!permissions.screenCapture)
          _PermissionRow(
            permission: 'screen_capture',
            pane: _screenCapture,
            icon: AppIcons.screenShare,
            title: l10n.hostPermissionScreenTitle,
            body: l10n.hostPermissionScreenBody,
          ),
        if (!permissions.screenCapture && !permissions.input)
          const SizedBox(height: 8),
        if (!permissions.input)
          _PermissionRow(
            permission: 'input',
            pane: _accessibility,
            icon: AppIcons.keyboard,
            title: l10n.hostPermissionInputTitle,
            body: l10n.hostPermissionInputBody,
          ),
        if (Platform.isMacOS)
          if (!_help)
            TextButton(
              style: small,
              onPressed: () => setState(() => _help = true),
              child: Text(l10n.hostPermissionHelp),
            )
          else ...[
            const SizedBox(height: 8),
            Text(
              l10n.hostPermissionAppHint,
              style: const TextStyle(fontSize: 12.5, height: 1.5),
            ),
            TextButton(
              style: small,
              onPressed: () => _appLocation.invokeMethod<void>('reveal'),
              child: Text(l10n.hostPermissionRevealApp),
            ),
          ],
      ],
    );
  }
}

class _PermissionRow extends StatelessWidget {
  const _PermissionRow({
    required this.permission,
    required this.pane,
    required this.icon,
    required this.title,
    required this.body,
  });

  final String permission, pane, title, body;
  final IconData icon;

  static String _runningBundleName() {
    final bundle = File(Platform.resolvedExecutable).parent.parent.parent;
    final path = bundle.path;
    if (!path.endsWith('.app')) return 'pb-mapper';
    final last = bundle.uri.pathSegments
        .where((segment) => segment.isNotEmpty)
        .lastOrNull;
    if (last == null) return 'pb-mapper';
    final trimmed = last.replaceAll(RegExp(r'\.app$'), '');
    return trimmed.isEmpty ? 'pb-mapper' : trimmed;
  }

  /// Checks whether the permission is already granted; otherwise opens System
  /// Settings at the right pane alongside the native drag-to-authorize card so
  /// dragging the icon and flipping the switch completes setup without restart.
  Future<void> _grant(BuildContext context) async {
    final l10n = context.l10n;
    final desktop = AppScope.of(context).store.desktop;
    if (await desktop.requestHostPermission(permission)) {
      if (PermissionCard.shownPermission == permission) {
        await PermissionCard.hide();
      }
      return;
    }
    await launchUrl(Uri.parse(pane));
    final appName = _runningBundleName();
    await PermissionCard.show(
      permission: permission,
      title: l10n.hostPermissionCardTitle(appName),
      subtitle: l10n.hostPermissionCardSubtitle,
      appName: appName,
      onGranted: (_) => unawaited(desktop.recheckHostPermissions()),
    );
  }

  @override
  Widget build(BuildContext context) => HostHint(
    key: Key('host-permission-$permission'),
    icon: icon,
    text: '$title · $body',
    action: context.l10n.hostPermissionOpen,
    actionKey: Key('host-permission-$permission-grant'),
    onPressed: () => unawaited(_grant(context)),
  );
}

/// A viewer changed this display's mode. The local owner can restore it.
class DisplayModeNotice extends StatelessWidget {
  const DisplayModeNotice({
    super.key,
    required this.mode,
    required this.desktop,
  });

  final DisplayModeList mode;
  final DesktopStore desktop;

  @override
  Widget build(BuildContext context) => HostHint(
    key: const Key('host-display-mode'),
    icon: AppIcons.remote,
    quiet: true,
    text: context.l10n.hostDisplayModeChanged(mode.current.label),
    action: context.l10n.hostDisplayModeRestore,
    actionKey: const Key('host-display-mode-restore'),
    onPressed: () => unawaited(desktop.restoreHostDisplayMode()),
  );
}

/// The background service shares this computer, or holds it paused, but
/// this app cannot ask it: an older build, as right after an upgrade from
/// 0.11, or one installed from another copy of the app. Its settings and
/// invitation stay the service's; updating the helper from here hands the
/// service over with them, and the card then shows them.
class HeldNotice extends StatelessWidget {
  const HeldNotice({super.key, required this.desktop});

  final DesktopStore desktop;

  @override
  Widget build(BuildContext context) => HostHint(
    key: const Key('host-held'),
    icon: AppIcons.update,
    text: context.l10n.hostHeld,
    action: context.l10n.hostHelperUpdateAction,
    actionKey: const Key('host-held-update'),
    onPressed: () => unawaited(desktop.helperAction('install')),
  );
}

/// This computer is shared, or paused, on another relay than the settings
/// name: it stays there until moved. Moving it changes its invitation, so
/// the action asks first. A [phone] moves by sharing again, which Android
/// asks for: the notice says so and offers no move of its own.
class OtherRelayNotice extends StatelessWidget {
  const OtherRelayNotice({
    super.key,
    required this.relay,
    required this.busy,
    required this.desktop,
    this.phone = false,
  });

  final String relay;
  final bool busy, phone;
  final DesktopStore desktop;

  Future<void> _move(BuildContext context) async {
    final l10n = context.l10n;
    final yes = await confirmDestructive(
      context,
      title: l10n.hostOtherRelayConfirmTitle,
      body: l10n.hostOtherRelayConfirmBody,
      action: l10n.hostOtherRelayConfirmAction,
    );
    if (yes) await desktop.shareOnCurrentRelay();
  }

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    return HostHint(
      key: const Key('host-other-relay'),
      icon: AppIcons.relay,
      text: phone ? l10n.phoneOtherRelay(relay) : l10n.hostOtherRelay(relay),
      busy: busy,
      action: phone ? null : l10n.hostOtherRelayMove,
      actionKey: const Key('host-other-relay-move'),
      onPressed: () => unawaited(_move(context)),
    );
  }
}

import 'dart:async';
import 'dart:io' show Platform;

import 'package:flutter/material.dart';
import 'package:pb_mapper_ui/src/common/app_toast.dart';
import 'package:pb_mapper_ui/src/common/l10n_extension.dart';
import 'package:pb_mapper_ui/src/ffi/desktop_api.dart';
import 'package:pb_mapper_ui/src/pages/remote/agents/agent_widgets.dart';
import 'package:pb_mapper_ui/src/pages/remote/host_card.dart'
    show defaultServiceName;
import 'package:pb_mapper_ui/src/pages/remote/operator_settings.dart';
import 'package:pb_mapper_ui/src/pages/remote/phone_widgets.dart';
import 'package:pb_mapper_ui/src/pages/remote/remote_format.dart';
import 'package:pb_mapper_ui/src/shell/app_scope.dart';
import 'package:pb_mapper_ui/src/state/computer_use_store.dart';
import 'package:pb_mapper_ui/src/state/desktop_store.dart';
import 'package:pb_mapper_ui/src/theme/app_icons.dart';
import 'package:pb_mapper_ui/src/theme/app_theme.dart';
import 'package:pb_mapper_ui/src/theme/fonts.dart';
import 'package:pb_mapper_ui/src/widgets/surfaces.dart';

/// Whether agents may use this computer: the switch, why it cannot run when
/// it cannot with the action that clears it, its invitation while it runs,
/// and commands and files as opt-ins of their own under More options. On a
/// phone, the way to its accessibility service while that is off.
class AgentHostCard extends StatefulWidget {
  const AgentHostCard({super.key});

  @override
  State<AgentHostCard> createState() => _AgentHostCardState();
}

class _AgentHostCardState extends State<AgentHostCard> {
  bool _more = false;

  /// Back from Settings, where the owner may have turned the phone's
  /// accessibility service on: read whether they did.
  late final AppLifecycleListener _lifecycle;

  @override
  void initState() {
    super.initState();
    _lifecycle = AppLifecycleListener(onResume: _resumed);
  }

  void _resumed() {
    if (mounted) unawaited(AppScope.of(context).computerUse.refresh());
  }

  @override
  void dispose() {
    _lifecycle.dispose();
    super.dispose();
  }

  Future<void> _set({bool? enabled, bool? shell, bool? files}) async {
    final l10n = context.l10n;
    try {
      await AppScope.of(
        context,
      ).computerUse.setHost(enabled: enabled, shell: shell, files: files);
    } catch (error) {
      if (mounted) showAgentFailure(context, l10n.agentsHostFailed, error);
    }
  }

  @override
  Widget build(BuildContext context) {
    final scope = AppScope.of(context);
    final computerUse = scope.computerUse;
    final hostView = scope.store.desktop.hostView;
    return ListenableBuilder(
      listenable: Listenable.merge([computerUse, hostView]),
      builder: (context, _) {
        final l10n = context.l10n;
        final scheme = Theme.of(context).colorScheme;
        final host = computerUse.host;
        final view = hostView.value;
        final control =
            !host.phone &&
                !host.running &&
                view.loaded &&
                !view.enabling &&
                !view.restarting &&
                view.error == null
            ? view.backgroundControl
            : null;
        final blocked = control != null
            ? ComputerUseBlock.backgroundService
            : host.blocked;
        final invitation = host.invitation;
        return GroupCard(
          title: host.phone ? l10n.agentsThisPhone : l10n.hostThisComputer,
          icon: host.phone ? AppIcons.phone : AppIcons.computer,
          padding: const EdgeInsets.fromLTRB(20, 18, 20, 18),
          trailing: agentStateChip(
            context,
            key: const Key('agents-host-state'),
            enabled: host.enabled,
            running: host.running,
            failed: host.error != null,
            pending: l10n.agentsStateWaiting,
            available: switch (control) {
              true => l10n.agentsDesktopControl,
              false => l10n.agentsDesktopViewOnly,
              null => null,
            },
          ),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              AgentSwitchRow(
                switchKey: const Key('agents-host-switch'),
                title: host.phone
                    ? l10n.agentsPhoneSwitch
                    : l10n.agentsHostSwitch,
                subtitle: host.phone
                    ? l10n.agentsPhoneSwitchHelp
                    : view.paired
                    ? l10n.pairedToolsHelp
                    : l10n.agentsHostSwitchHelp,
                value: host.enabled,
                busy: computerUse.isBusy(ComputerUseAction.host),
                onChanged: (on) => unawaited(_set(enabled: on)),
              ),
              if ((host.enabled || control != null) &&
                  !host.running &&
                  blocked != null) ...[
                const SizedBox(height: 8),
                _BlockedNotice(
                  block: blocked,
                  control: control,
                  enabled: host.enabled,
                ),
              ],
              if (host.enabled && host.accessibility == false) ...[
                const SizedBox(height: 8),
                PhoneAccessibilityNotice(
                  prefix: 'agents',
                  text: l10n.agentsAccessibilityOff,
                ),
              ],
              if (host.error case final error?) ...[
                const SizedBox(height: 8),
                Text(
                  agentStartError(l10n, error, code: host.errorCode),
                  key: const Key('agents-host-error'),
                  style: TextStyle(fontSize: 12.5, color: scheme.error),
                ),
              ],
              if (!view.held &&
                  (!view.background || view.sharing) &&
                  view.otherRelay == null) ...[
                const SizedBox(height: 12),
                Align(
                  alignment: AlignmentDirectional.centerStart,
                  child: OperatorSettingsButton(desktop: scope.store.desktop),
                ),
              ],
              if (host.running && view.paired) ...[
                const SizedBox(height: 12),
                Text(
                  l10n.pairedAgentHint,
                  style: Theme.of(context).textTheme.bodySmall,
                ),
              ],
              if (host.running && !view.paired && invitation != null) ...[
                const SizedBox(height: 12),
                _Invitation(
                  invitation: invitation,
                  service: host.service,
                  phone: host.phone,
                ),
              ],
              const SizedBox(height: 4),
              AgentMoreOptions(
                toggleKey: const Key('agents-host-more'),
                open: _more,
                onToggle: () => setState(() => _more = !_more),
                child: _Powers(
                  host: host,
                  paired: view.paired,
                  computerUse: computerUse,
                  onShell: (on) => unawaited(_set(shell: on)),
                  onFiles: (on) => unawaited(_set(files: on)),
                ),
              ),
            ],
          ),
        );
      },
    );
  }
}

/// Commands and files, each a switch of its own, and what they really give.
class _Powers extends StatelessWidget {
  final bool paired;

  const _Powers({
    required this.paired,
    required this.host,
    required this.computerUse,
    required this.onShell,
    required this.onFiles,
  });

  final ComputerUseHost host;
  final ComputerUseStore computerUse;
  final ValueChanged<bool> onShell, onFiles;

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final scheme = Theme.of(context).colorScheme;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        AgentSwitchRow(
          switchKey: const Key('agents-shell'),
          title: l10n.agentsShell,
          subtitle: l10n.agentsShellHelp,
          value: host.shell,
          busy: computerUse.isBusy(ComputerUseAction.shell),
          onChanged: onShell,
        ),
        AgentSwitchRow(
          switchKey: const Key('agents-files'),
          title: l10n.agentsFiles,
          subtitle: l10n.agentsFilesHelp,
          value: host.files,
          busy: computerUse.isBusy(ComputerUseAction.files),
          onChanged: onFiles,
        ),
        const SizedBox(height: 6),
        Row(
          key: const Key('agents-power-warning'),
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Padding(
              padding: const EdgeInsets.only(top: 2),
              child: Icon(
                AppIcons.warning,
                size: AppIconSize.inline,
                color: cautionColor(scheme),
              ),
            ),
            const SizedBox(width: 10),
            Expanded(
              child: Text(
                paired ? l10n.pairedPowerWarning : l10n.agentsPowerWarning,
                style: TextStyle(
                  fontSize: 12.5,
                  height: 1.5,
                  color: scheme.onSurfaceVariant,
                ),
              ),
            ),
          ],
        ),
      ],
    );
  }
}

/// This computer's agent invitation, masked, with Copy.
class _Invitation extends StatelessWidget {
  const _Invitation({
    required this.invitation,
    this.service,
    this.phone = false,
  });

  /// A bearer secret: masked on screen, copied on request, never logged.
  final String invitation;
  final String? service;

  /// A phone's: it carries the phone's remote desktop, as the fallback,
  /// only while the screen is shared with control allowed.
  final bool phone;

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final scheme = Theme.of(context).colorScheme;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        Row(
          children: [
            Text(
              l10n.agentsInviteLabel,
              style: TextStyle(fontSize: 13, color: scheme.onSurfaceVariant),
            ),
            if (service case final service?) ...[
              const SizedBox(width: 8),
              Flexible(
                child: Text(
                  service,
                  key: const Key('agents-host-service'),
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: mono(fontSize: 12, color: quietText(scheme)),
                ),
              ),
            ],
          ],
        ),
        const SizedBox(height: 8),
        AgentWell(
          value: maskInvitation(invitation),
          valueKey: const Key('agents-host-invite'),
          buttons: [
            AgentWellButton(
              key: const Key('agents-host-copy'),
              icon: AppIcons.copy,
              label: l10n.copy,
              onPressed: () => unawaited(
                copySecret(context, invitation, l10n.agentsInviteCopied),
              ),
            ),
          ],
        ),
        const SizedBox(height: 8),
        Text(
          phone ? l10n.agentsPhoneInviteHelp : l10n.agentsInviteHelp,
          style: TextStyle(
            fontSize: 12.5,
            height: 1.5,
            color: quietText(scheme),
          ),
        ),
      ],
    );
  }
}

/// Explain native service requirements separately from what an existing
/// desktop invitation permits. Changing the share is always explicit.
class _BlockedNotice extends StatefulWidget {
  const _BlockedNotice({
    required this.block,
    required this.control,
    required this.enabled,
  });

  final bool? control;
  final bool enabled;

  final ComputerUseBlock block;

  @override
  State<_BlockedNotice> createState() => _BlockedNoticeState();
}

class _BlockedNoticeState extends State<_BlockedNotice> {
  bool _busy = false;

  /// [action] on its button, which spins meanwhile; one that did not do it
  /// says why here under [failed], where it was asked, not only in the host
  /// card above.
  Future<void> _run(
    DesktopStore desktop,
    String failed,
    Future<bool> Function() action,
  ) async {
    setState(() => _busy = true);
    try {
      final done = await action();
      final error = desktop.hostView.value.error;
      if (!done && error != null && mounted) {
        showToast(
          context,
          failed,
          kind: ToastKind.error,
          description: '$error',
        );
      }
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  /// The remembered local grant resumes; otherwise this app shares the
  /// ordinary desktop itself, with control, as the host card's own
  /// ordinary-only choice does: the background service's would not do.
  /// Never while the service holds a grant, which Rust refuses.
  static Future<bool> _share(DesktopStore desktop) async {
    final v = desktop.hostView.value;
    if (v.background) return false;
    if (v.configured) return desktop.resumeHost();
    final display = v.displayId ?? v.displays.firstOrNull?.id;
    if (display == null) return false;
    return desktop.enableHost(
      displayId: display,
      allowControl: true,
      service: v.service ?? defaultServiceName(Platform.localHostname),
      ordinaryOnly: true,
    );
  }

  /// The background service's grant is revoked first: while it holds one,
  /// this app may not share, stopped or not. That changes the invitation,
  /// which the question says.
  Future<void> _shareFromApp(DesktopStore desktop) async {
    final l10n = context.l10n;
    final confirmed = desktop.hostView.value;
    final yes = await confirmDestructive(
      context,
      title: l10n.agentsShareFromAppTitle,
      body: l10n.agentsShareFromAppBody,
      action: l10n.agentsShareFromAppAction,
    );
    if (!yes || !mounted) return;
    await _run(
      desktop,
      l10n.agentsShareFailed,
      () => desktop.shareFromApp(confirmed),
    );
  }

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final desktop = AppScope.of(context).store.desktop;
    final v = desktop.hostView.value;
    final busy = _busy || v.enabling;
    String withPermission(String text, bool missing) =>
        missing ? '$text ${l10n.agentsBlockedPermission}' : text;
    // A computer that cannot share at all says so in the host's own words:
    // there is nothing to grant, and nothing to press.
    final cannotShare = v.loaded && !v.supported && !v.needsPermission;
    final (text, action) = switch (widget.block) {
      ComputerUseBlock.noDesktopHost => (
        cannotShare
            ? hostUnsupportedText(l10n, v.unsupportedReason)
            : withPermission(l10n.agentsBlockedNoHost, v.needsPermission),
        v.loaded && v.supported
            ? AgentNoticeAction(
                key: const Key('agents-share'),
                label: v.configured && !v.background
                    ? l10n.hostStart
                    : l10n.hostShareNow,
                busy: busy,
                onPressed: () => unawaited(
                  _run(desktop, l10n.agentsShareFailed, () => _share(desktop)),
                ),
              )
            : null,
      ),
      ComputerUseBlock.viewOnly => (
        withPermission(
          l10n.agentsBlockedViewOnly,
          v.permissions?.input == false,
        ),
        AgentNoticeAction(
          key: const Key('agents-allow-control'),
          label: l10n.agentsAllowControl,
          busy: busy,
          onPressed: v.permissions?.input == false
              ? null
              : () => unawaited(
                  _run(
                    desktop,
                    l10n.agentsAllowControlFailed,
                    () => desktop.allowControl(true),
                  ),
                ),
        ),
      ),
      ComputerUseBlock.backgroundService => (
        switch (widget.control) {
          true =>
            v.paired
                ? l10n.pairedAgentBackground
                : l10n.agentsBackgroundControl,
          false => l10n.agentsBackgroundViewOnly,
          null => l10n.agentsBlockedBackground,
        },
        !widget.enabled || v.held || v.otherRelay != null
            ? null
            : AgentNoticeAction(
                key: const Key('agents-share-from-app'),
                label: l10n.agentsShareFromApp,
                busy: busy,
                onPressed: () => unawaited(_shareFromApp(desktop)),
              ),
      ),
      ComputerUseBlock.other => (l10n.agentsBlockedOther, null),
    };
    return AgentNotice(
      key: const Key('agents-host-blocked'),
      informational: widget.control != null,
      icon: widget.control != null ? AppIcons.info : AppIcons.screenShareOff,
      text: text,
      action: action,
    );
  }
}

import 'dart:async';

import 'package:flutter/material.dart';
import 'package:pb_mapper_ui/src/common/app_toast.dart';
import 'package:pb_mapper_ui/src/common/l10n_extension.dart';
import 'package:pb_mapper_ui/src/pages/remote/agents/agent_widgets.dart';
import 'package:pb_mapper_ui/src/pages/remote/phone_widgets.dart';
import 'package:pb_mapper_ui/src/pages/remote/remote_format.dart';
import 'package:pb_mapper_ui/src/shell/app_scope.dart';
import 'package:pb_mapper_ui/src/state/computer_use_store.dart';
import 'package:pb_mapper_ui/src/theme/app_icons.dart';
import 'package:pb_mapper_ui/src/theme/app_theme.dart';
import 'package:pb_mapper_ui/src/widgets/surfaces.dart';

/// Whether agents may use this phone: the switch, the way to its
/// accessibility service while that is off, and the phone's invitation for
/// them, which is not its shared screen's.
class AgentHostCard extends StatefulWidget {
  const AgentHostCard({super.key});

  @override
  State<AgentHostCard> createState() => _AgentHostCardState();
}

class _AgentHostCardState extends State<AgentHostCard> {
  /// Back from Settings, where the owner may have turned the accessibility
  /// service on: read whether they did.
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

  Future<void> _set(bool enabled) async {
    final l10n = context.l10n;
    try {
      await AppScope.of(context).computerUse.setHost(enabled: enabled);
    } catch (error) {
      if (mounted) showAgentFailure(context, l10n.agentsHostFailed, error);
    }
  }

  @override
  Widget build(BuildContext context) {
    final computerUse = AppScope.of(context).computerUse;
    return ListenableBuilder(
      listenable: computerUse,
      builder: (context, _) {
        final l10n = context.l10n;
        final scheme = Theme.of(context).colorScheme;
        final host = computerUse.host;
        final invitation = host.invitation;
        return RaisedSurface(
          child: Padding(
            padding: const EdgeInsets.fromLTRB(18, 10, 18, 16),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                AgentSwitchRow(
                  switchKey: const Key('agents-host-switch'),
                  title: l10n.agentsPhoneSwitch,
                  subtitle: l10n.agentsPhoneSwitchHelp,
                  value: host.enabled,
                  busy: computerUse.isBusy(ComputerUseAction.host),
                  onChanged: (on) => unawaited(_set(on)),
                ),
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
                if (host.running && invitation != null) ...[
                  const SizedBox(height: 10),
                  // A bearer secret: masked on screen, copied on request,
                  // never logged.
                  AgentWell(
                    label: l10n.agentsInviteLabel,
                    value: maskInvitation(invitation),
                    valueKey: const Key('agents-host-invite'),
                    buttons: [
                      AgentWellButton(
                        key: const Key('agents-host-copy'),
                        icon: AppIcons.copy,
                        label: l10n.copy,
                        onPressed: () => unawaited(
                          copySecret(
                            context,
                            invitation,
                            l10n.agentsInviteCopied,
                          ),
                        ),
                      ),
                    ],
                  ),
                  const SizedBox(height: 8),
                  Text(
                    l10n.agentsPhoneInviteHelp,
                    style: TextStyle(
                      fontSize: 12.5,
                      height: 1.5,
                      color: quietText(scheme),
                    ),
                  ),
                ],
              ],
            ),
          ),
        );
      },
    );
  }
}

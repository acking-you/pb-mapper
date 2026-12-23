import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:pb_mapper_ui/src/common/app_toast.dart';
import 'package:pb_mapper_ui/src/common/l10n_extension.dart';
import 'package:pb_mapper_ui/src/ffi/desktop_api.dart';
import 'package:pb_mapper_ui/src/pages/remote/agents/agent_widgets.dart';
import 'package:pb_mapper_ui/src/pages/remote/agents/connect_agent_sheet.dart';
import 'package:pb_mapper_ui/src/pages/remote/remote_format.dart';
import 'package:pb_mapper_ui/src/shell/app_scope.dart';
import 'package:pb_mapper_ui/src/state/computer_use_store.dart';
import 'package:pb_mapper_ui/src/theme/app_icons.dart';
import 'package:pb_mapper_ui/src/theme/app_theme.dart';
import 'package:pb_mapper_ui/src/theme/fonts.dart';
import 'package:pb_mapper_ui/src/theme/metrics.dart';
import 'package:pb_mapper_ui/src/widgets/status.dart';
import 'package:pb_mapper_ui/src/widgets/surfaces.dart';

/// How agents on this computer connect: one button, which turns their
/// endpoint on and shows what to paste. Its addresses, token and port are
/// under More options.
class AgentAccessCard extends StatefulWidget {
  const AgentAccessCard({super.key});

  @override
  State<AgentAccessCard> createState() => _AgentAccessCardState();
}

class _AgentAccessCardState extends State<AgentAccessCard> {
  final _port = TextEditingController();
  ComputerUseStore? _store;
  int? _shownPort;
  String? _portError;
  bool _more = false, _showToken = false, _portTaken = false;

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    final store = AppScope.of(context).computerUse;
    if (identical(store, _store)) return;
    _store?.removeListener(_onStore);
    _store = store..addListener(_onStore);
    _onStore();
  }

  /// The field follows the port Rust listens on, unless it is being edited.
  /// A port another program holds is changed under More options: they open
  /// once when that is found, and stay the owner's to fold.
  void _onStore() {
    final taken = _store?.gateway.errorCode == 'ADDRESS_IN_USE';
    if (taken && !_portTaken) _more = true;
    _portTaken = taken;
    final port = _store?.gateway.port;
    if (port == null || port == _shownPort) return;
    final editing = _shownPort != null && _port.text.trim() != '$_shownPort';
    _shownPort = port;
    if (!editing) _port.text = '$port';
  }

  @override
  void dispose() {
    _store?.removeListener(_onStore);
    _port.dispose();
    super.dispose();
  }

  /// The endpoint on when it is not, then what to paste into the agent. One
  /// left on that could not start with the app is tried again.
  Future<void> _connect(ComputerUseStore store) async {
    if (!store.gateway.running) await _toggle(store, true);
    if (mounted && store.gateway.running) await showConnectAgent(context);
  }

  Future<void> _toggle(ComputerUseStore store, bool on) async {
    final l10n = context.l10n;
    final port = store.gateway.port;
    try {
      await store.setGateway(enabled: on);
    } on DesktopCallException catch (error) {
      if (!mounted) return;
      if (error.code == 'ADDRESS_IN_USE') {
        // The port is chosen under More options: open them.
        setState(() => _more = true);
        showToast(
          context,
          l10n.agentsPortInUse(port),
          kind: ToastKind.error,
          description: l10n.agentsPortInUseHint,
        );
      } else {
        showAgentFailure(context, l10n.agentsAccessFailed, error);
      }
    } catch (error) {
      if (mounted) showAgentFailure(context, l10n.agentsAccessFailed, error);
    }
  }

  Future<void> _applyPort(ComputerUseStore store) async {
    final l10n = context.l10n;
    final port = int.tryParse(_port.text.trim());
    if (port == null || port < 1 || port > 65535) {
      setState(() => _portError = l10n.localPortInvalid);
      return;
    }
    setState(() => _portError = null);
    if (port == store.gateway.port) return;
    try {
      await store.setGateway(port: port);
      if (mounted) {
        showToast(context, l10n.agentsPortSaved(port), kind: ToastKind.success);
      }
    } catch (error) {
      if (!mounted) return;
      if (error is DesktopCallException && error.code == 'ADDRESS_IN_USE') {
        showToast(
          context,
          l10n.agentsPortInUse(port),
          kind: ToastKind.error,
          description: l10n.agentsErrorAddressInUse,
        );
      } else {
        showAgentFailure(context, l10n.agentsAccessFailed, error);
      }
    }
  }

  Future<void> _reset(ComputerUseStore store) async {
    final l10n = context.l10n;
    final yes = await confirmDestructive(
      context,
      title: l10n.agentsTokenResetTitle,
      body: l10n.agentsTokenResetBody,
      action: l10n.agentsTokenResetAction,
    );
    if (!yes || !mounted) return;
    try {
      await store.resetToken();
      if (mounted) {
        showToast(context, l10n.agentsTokenResetDone, kind: ToastKind.success);
      }
    } catch (error) {
      if (mounted) {
        showAgentFailure(context, l10n.agentsTokenResetFailed, error);
      }
    }
  }

  @override
  Widget build(BuildContext context) {
    final store = AppScope.of(context).computerUse;
    return ListenableBuilder(
      listenable: store,
      builder: (context, _) {
        final l10n = context.l10n;
        final scheme = Theme.of(context).colorScheme;
        final gateway = store.gateway;
        final mcpUrl = gateway.mcpUrl, restUrl = gateway.restUrl;
        final token = gateway.token;
        final live = gateway.running && mcpUrl != null && restUrl != null;
        final busy = store.isBusy(ComputerUseAction.gateway);
        return RaisedSurface(
          radius: kCardRadius,
          child: Padding(
            padding: const EdgeInsets.fromLTRB(20, 16, 20, 10),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                Row(
                  children: [
                    Expanded(
                      child: Row(
                        children: [
                          if (live) ...[
                            StatusDot(color: successColor(scheme), size: 7),
                            const SizedBox(width: 10),
                          ],
                          Flexible(
                            child: Text(
                              live ? l10n.agentsReady : l10n.agentsIntro,
                              key: const Key('agents-access-state'),
                              style: const TextStyle(
                                fontSize: 14,
                                height: 1.45,
                              ),
                            ),
                          ),
                        ],
                      ),
                    ),
                    const SizedBox(width: 14),
                    FilledButton.icon(
                      key: const Key('agents-connect'),
                      style: FilledButton.styleFrom(
                        minimumSize: const Size(0, 42),
                        padding: const EdgeInsets.symmetric(horizontal: 18),
                        textStyle: buttonLabel(
                          context,
                          14,
                          weight: FontWeight.w600,
                        ),
                      ),
                      onPressed: busy ? null : () => unawaited(_connect(store)),
                      icon: busy
                          ? const SizedBox.square(
                              dimension: 16,
                              child: CircularProgressIndicator(strokeWidth: 2),
                            )
                          : const Icon(
                              AppIcons.agent,
                              size: AppIconSize.inline,
                            ),
                      label: Text(l10n.agentsConnect),
                    ),
                  ],
                ),
                if (gateway.error case final error?) ...[
                  const SizedBox(height: 8),
                  Text(
                    l10n.agentsAccessError(
                      agentStartError(
                        l10n,
                        error,
                        code: gateway.errorCode,
                        port: gateway.port,
                      ),
                    ),
                    key: const Key('agents-access-error'),
                    style: TextStyle(fontSize: 12.5, color: scheme.error),
                  ),
                  // Found taken at start, agents set up for this port may
                  // have sent the token to whatever holds it.
                  if (gateway.errorCode == 'ADDRESS_IN_USE') ...[
                    const SizedBox(height: 2),
                    Text(
                      l10n.agentsPortInUseHint,
                      key: const Key('agents-access-error-hint'),
                      style: TextStyle(
                        fontSize: 12.5,
                        height: 1.5,
                        color: quietText(scheme),
                      ),
                    ),
                  ],
                ],
                const SizedBox(height: 2),
                AgentMoreOptions(
                  toggleKey: const Key('agents-access-more'),
                  open: _more,
                  onToggle: () => setState(() => _more = !_more),
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.stretch,
                    children: [
                      AgentSwitchRow(
                        switchKey: const Key('agents-access-switch'),
                        title: l10n.agentsAccessSwitch,
                        subtitle: l10n.agentsAccessSwitchHelp(gateway.port),
                        value: gateway.enabled,
                        busy: busy,
                        onChanged: (on) => unawaited(_toggle(store, on)),
                      ),
                      if (live) ...[
                        const SizedBox(height: 8),
                        _address(context, 'MCP', mcpUrl, 'mcp'),
                        const SizedBox(height: 8),
                        _address(context, 'REST', restUrl, 'rest'),
                        if (token != null) ...[
                          const SizedBox(height: 8),
                          _token(context, store, token),
                        ],
                      ],
                      const SizedBox(height: 8),
                      _portEditor(context, store),
                      const SizedBox(height: 8),
                    ],
                  ),
                ),
              ],
            ),
          ),
        );
      },
    );
  }

  Widget _address(BuildContext context, String label, String url, String id) =>
      AgentWell(
        label: label,
        value: url,
        valueKey: Key('agents-$id-url'),
        buttons: [
          AgentWellButton(
            key: Key('agents-copy-$id'),
            icon: AppIcons.copy,
            label: context.l10n.copy,
            onPressed: () => unawaited(
              copySecret(context, url, context.l10n.agentsAddressCopied),
            ),
          ),
        ],
      );

  Widget _token(BuildContext context, ComputerUseStore store, String token) {
    final l10n = context.l10n;
    final resetting = store.isBusy(ComputerUseAction.token);
    return AgentWell(
      label: l10n.agentsToken,
      value: _showToken ? token : maskToken(token),
      valueKey: const Key('agents-token'),
      buttons: [
        AgentWellButton(
          key: const Key('agents-token-show'),
          icon: _showToken ? AppIcons.hide : AppIcons.show,
          label: _showToken ? l10n.hideSecret : l10n.showSecret,
          onPressed: () => setState(() => _showToken = !_showToken),
        ),
        AgentWellButton(
          key: const Key('agents-token-copy'),
          icon: AppIcons.copy,
          label: l10n.copy,
          onPressed: () =>
              unawaited(copySecret(context, token, l10n.agentsTokenCopied)),
        ),
        AgentWellButton(
          key: const Key('agents-token-reset'),
          icon: AppIcons.resetToken,
          label: l10n.agentsTokenReset,
          busy: resetting,
          onPressed: () => unawaited(_reset(store)),
        ),
      ],
    );
  }

  Widget _portEditor(BuildContext context, ComputerUseStore store) {
    final l10n = context.l10n;
    final scheme = Theme.of(context).colorScheme;
    final saving = store.isBusy(ComputerUseAction.port);
    return Padding(
      padding: const EdgeInsets.only(top: 6),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Row(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              SizedBox(
                width: 132,
                child: TextField(
                  key: const Key('agents-port'),
                  controller: _port,
                  enabled: !saving,
                  keyboardType: TextInputType.number,
                  inputFormatters: [
                    FilteringTextInputFormatter.digitsOnly,
                    LengthLimitingTextInputFormatter(5),
                  ],
                  style: mono(fontSize: 13.5),
                  decoration: InputDecoration(
                    labelText: l10n.localPort,
                    errorText: _portError,
                    isDense: true,
                  ),
                  onSubmitted: (_) => unawaited(_applyPort(store)),
                ),
              ),
              const SizedBox(width: 10),
              Padding(
                padding: const EdgeInsets.only(top: 4),
                child: OutlinedButton(
                  key: const Key('agents-port-apply'),
                  style: OutlinedButton.styleFrom(
                    minimumSize: const Size(0, 40),
                    padding: const EdgeInsets.symmetric(horizontal: 16),
                  ),
                  onPressed: saving ? null : () => unawaited(_applyPort(store)),
                  child: saving
                      ? const SizedBox.square(
                          dimension: 16,
                          child: CircularProgressIndicator(strokeWidth: 2),
                        )
                      : Text(l10n.apply),
                ),
              ),
            ],
          ),
          const SizedBox(height: 8),
          Text(
            l10n.agentsPortHelp(ComputerUseGateway.defaultPort),
            style: TextStyle(
              fontSize: 12.5,
              height: 1.5,
              color: quietText(scheme),
            ),
          ),
        ],
      ),
    );
  }
}

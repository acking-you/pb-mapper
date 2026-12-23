import 'dart:async';

import 'package:flutter/material.dart';
import 'package:pb_mapper_ui/src/common/app_toast.dart';
import 'package:pb_mapper_ui/src/common/l10n_extension.dart';
import 'package:pb_mapper_ui/src/pages/remote/add_computer.dart'
    show PanelHeader;
import 'package:pb_mapper_ui/src/pages/remote/agents/agent_snippets.dart';
import 'package:pb_mapper_ui/src/pages/remote/agents/agent_widgets.dart';
import 'package:pb_mapper_ui/src/pages/remote/remote_format.dart';
import 'package:pb_mapper_ui/src/shell/app_scope.dart';
import 'package:pb_mapper_ui/src/state/computer_use_store.dart';
import 'package:pb_mapper_ui/src/theme/app_icons.dart';
import 'package:pb_mapper_ui/src/theme/app_theme.dart';
import 'package:pb_mapper_ui/src/theme/fonts.dart';
import 'package:pb_mapper_ui/src/theme/glass.dart';
import 'package:pb_mapper_ui/src/theme/metrics.dart';
import 'package:pb_mapper_ui/src/widgets/surfaces.dart';

/// Connect an agent: what to paste into Claude Code, an MCP client's
/// settings, or a script, each ready to copy with the token in it. The
/// panel opens over the app's scope, so it is handed the store.
Future<void> showConnectAgent(BuildContext context) {
  final store = AppScope.of(context).computerUse;
  return showAdaptivePanel<void>(
    context: context,
    maxWidth: 680,
    builder: (_) => ConnectAgentPanel(store: store),
  );
}

/// The snippets, with the token masked until asked for; Copy always copies
/// the real one.
class ConnectAgentPanel extends StatefulWidget {
  const ConnectAgentPanel({super.key, required this.store});

  final ComputerUseStore store;

  @override
  State<ConnectAgentPanel> createState() => _ConnectAgentPanelState();
}

class _ConnectAgentPanelState extends State<ConnectAgentPanel> {
  bool _showToken = false;
  String _way = 'claude';
  String? _target;

  @override
  Widget build(BuildContext context) {
    final store = widget.store;
    return ListenableBuilder(
      listenable: store,
      builder: (context, _) {
        final l10n = context.l10n;
        final scheme = Theme.of(context).colorScheme;
        final gateway = store.gateway;
        final url = gateway.url, mcpUrl = gateway.mcpUrl;
        final token = gateway.token;
        final shown = token == null
            ? null
            : _showToken
            ? token
            : maskToken(token);
        final computerId = store.computers.any((c) => c.id == _target)
            ? _target!
            : 'COMPUTER_ID';
        final comments = (
          list: l10n.agentsRestList,
          screenshot: l10n.agentsRestScreenshot,
          click: l10n.agentsRestClick,
          file: l10n.agentsRestFile,
        );
        return Padding(
          key: const Key('agents-connect-panel'),
          padding: const EdgeInsets.fromLTRB(24, 20, 24, 24),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            mainAxisSize: MainAxisSize.min,
            children: [
              PanelHeader(
                title: l10n.agentsConnect,
                size: 18,
                closeKey: const Key('agents-connect-close'),
              ),
              const SizedBox(height: 6),
              Text(
                l10n.agentsConnectIntro,
                style: TextStyle(
                  fontSize: 13,
                  height: 1.5,
                  color: quietText(scheme),
                ),
              ),
              if (url == null ||
                  mcpUrl == null ||
                  token == null ||
                  shown == null)
                Padding(
                  padding: const EdgeInsets.only(top: 16),
                  child: Text(l10n.agentsStateOff),
                )
              else ...[
                const SizedBox(height: 14),
                GlassSegmented<String>(
                  key: const Key('agents-connect-way'),
                  height: 36,
                  selected: _way,
                  onChanged: (way) => setState(() => _way = way),
                  segments: const [
                    GlassSegment(value: 'claude', label: 'Claude Code'),
                    GlassSegment(
                      key: Key('agents-way-mcp'),
                      value: 'mcp',
                      label: 'MCP',
                    ),
                    GlassSegment(
                      key: Key('agents-way-rest'),
                      value: 'rest',
                      label: 'REST',
                    ),
                  ],
                ),
                const SizedBox(height: 16),
                if (_way == 'claude')
                  _Snippet(
                    id: 'claude',
                    help: l10n.agentsSnippetClaudeHelp,
                    shown: AgentSnippets.claudeCode(
                      mcpUrl: mcpUrl,
                      token: shown,
                    ),
                    copied: AgentSnippets.claudeCode(
                      mcpUrl: mcpUrl,
                      token: token,
                    ),
                  ),
                if (_way == 'mcp')
                  _Snippet(
                    id: 'mcp',
                    help: l10n.agentsSnippetMcpHelp,
                    shown: AgentSnippets.mcpJson(mcpUrl: mcpUrl, token: shown),
                    copied: AgentSnippets.mcpJson(mcpUrl: mcpUrl, token: token),
                  ),
                if (_way == 'rest') ...[
                  if (store.computers.isNotEmpty) ...[
                    DropdownButtonFormField<String>(
                      icon: const Icon(AppIcons.chevronDown, size: 18),
                      key: ValueKey(computerId),
                      isExpanded: true,
                      initialValue: computerId,
                      decoration: InputDecoration(
                        labelText: l10n.workbenchSendTarget,
                        border: const OutlineInputBorder(),
                      ),
                      items: [
                        const DropdownMenuItem(
                          value: 'COMPUTER_ID',
                          child: Text('COMPUTER_ID'),
                        ),
                        for (final c in store.computers)
                          DropdownMenuItem(
                            value: c.id,
                            child: Text(
                              '${c.name}  ·  ${c.id}',
                              overflow: TextOverflow.ellipsis,
                            ),
                          ),
                      ],
                      onChanged: (id) => setState(() => _target = id),
                    ),
                    const SizedBox(height: 16),
                  ],
                  _Snippet(
                    id: 'rest',
                    help: l10n.agentsSnippetRestHelp,
                    shown: AgentSnippets.rest(
                      url: url,
                      token: shown,
                      computerId: computerId,
                      comments: comments,
                    ),
                    copied: AgentSnippets.rest(
                      url: url,
                      token: token,
                      computerId: computerId,
                      comments: comments,
                    ),
                  ),
                ],
                Align(
                  alignment: AlignmentDirectional.centerStart,
                  child: TextButton.icon(
                    key: const Key('agents-snippets-reveal'),
                    style: TextButton.styleFrom(
                      padding: const EdgeInsets.symmetric(horizontal: 6),
                    ),
                    onPressed: () => setState(() => _showToken = !_showToken),
                    icon: Icon(
                      _showToken ? AppIcons.hide : AppIcons.show,
                      size: AppIconSize.inline,
                    ),
                    label: Text(
                      _showToken ? l10n.agentsHideToken : l10n.agentsShowToken,
                    ),
                  ),
                ),
              ],
            ],
          ),
        );
      },
    );
  }
}

/// One way to set an agent up: what it is for, and the text in a code
/// plate, wrapped so all of it shows; Copy takes it as it is.
class _Snippet extends StatelessWidget {
  const _Snippet({
    required this.id,
    required this.help,
    required this.shown,
    required this.copied,
  });

  final String id, help;

  /// [shown] carries the token as the panel shows it; [copied] the real one.
  final String shown, copied;

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final scheme = Theme.of(context).colorScheme;
    return Column(
      key: Key('agents-snippet-$id'),
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        Row(
          crossAxisAlignment: CrossAxisAlignment.end,
          children: [
            Expanded(
              child: Text(
                help,
                style: TextStyle(
                  fontSize: 12.5,
                  height: 1.45,
                  color: quietText(scheme),
                ),
              ),
            ),
            const SizedBox(width: 10),
            OutlinedButton.icon(
              key: Key('agents-snippet-$id-copy'),
              style: OutlinedButton.styleFrom(
                minimumSize: const Size(0, 32),
                padding: const EdgeInsets.symmetric(horizontal: 10),
                shape: RoundedRectangleBorder(
                  borderRadius: BorderRadius.circular(kControlRadius),
                ),
                textStyle: buttonLabel(context, 13, weight: FontWeight.w400),
                tapTargetSize: MaterialTapTargetSize.shrinkWrap,
              ),
              onPressed: () => unawaited(
                copySecret(context, copied, l10n.agentsSnippetCopied),
              ),
              icon: const Icon(AppIcons.copy, size: AppIconSize.inline),
              label: Text(l10n.copy),
            ),
          ],
        ),
        const SizedBox(height: 8),
        Container(
          padding: const EdgeInsets.all(12),
          decoration: BoxDecoration(
            color: codeSurface(scheme),
            borderRadius: BorderRadius.circular(kRowRadius),
          ),
          child: Text(
            shown,
            key: Key('agents-snippet-$id-text'),
            style: mono(fontSize: 12, height: 1.55),
          ),
        ),
      ],
    );
  }
}

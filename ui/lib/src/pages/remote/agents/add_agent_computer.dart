import 'dart:async';

import 'package:flutter/material.dart';
import 'package:pb_mapper_ui/src/common/app_toast.dart';
import 'package:pb_mapper_ui/src/common/l10n_extension.dart';
import 'package:pb_mapper_ui/src/pages/remote/add_computer.dart'
    show InvitePasteField, PanelHeader, readClipboard;
import 'package:pb_mapper_ui/src/pages/remote/agents/agent_widgets.dart';
import 'package:pb_mapper_ui/src/pages/remote/remote_actions.dart'
    show computerNameLimit;
import 'package:pb_mapper_ui/src/pages/remote/remote_format.dart';
import 'package:pb_mapper_ui/src/shell/app_scope.dart';
import 'package:pb_mapper_ui/src/state/computer_use_store.dart';
import 'package:pb_mapper_ui/src/state/desktop_store.dart';
import 'package:pb_mapper_ui/src/theme/app_icons.dart';
import 'package:pb_mapper_ui/src/theme/app_theme.dart';
import 'package:pb_mapper_ui/src/widgets/surfaces.dart';

/// Adds a computer with a native `pbc1`, scoped agent `pba1` or desktop
/// `pbd1` invitation. The last two are read first so the computer's name
/// shows before anything is added. The panel opens over the app's scope, so
/// it is handed the stores.
Future<void> showAddAgentComputer(BuildContext context) {
  final scope = AppScope.of(context);
  return showAdaptivePanel<void>(
    context: context,
    maxWidth: 560,
    builder: (_) => AddAgentComputerPanel(
      store: scope.computerUse,
      desktop: scope.store.desktop,
    ),
  );
}

enum _Kind { computer, desktop }

class AddAgentComputerPanel extends StatefulWidget {
  const AddAgentComputerPanel({
    super.key,
    required this.store,
    required this.desktop,
  });

  final ComputerUseStore store;

  /// Reads a remote desktop's invitation before it is added.
  final DesktopStore desktop;

  @override
  State<AddAgentComputerPanel> createState() => _AddAgentComputerPanelState();
}

class _AddAgentComputerPanelState extends State<AddAgentComputerPanel> {
  final _field = TextEditingController();
  final _name = TextEditingController();

  /// The name this panel filled in from an invitation: replaced by the
  /// next one's, and cleared with it, unless the owner typed another.
  String? _autoName;

  /// The invitation, kept here and shown only masked once recognised.
  String _raw = '';
  _Kind? _kind;
  DesktopInvitationInfo? _info;
  String? _error;
  Timer? _debounce;
  int _serial = 0;

  @override
  void dispose() {
    _debounce?.cancel();
    _field.dispose();
    _name.dispose();
    super.dispose();
  }

  void _edit(String text) {
    _debounce?.cancel();
    _debounce = Timer(
      const Duration(milliseconds: 250),
      () => unawaited(_recognise(text)),
    );
  }

  Future<void> _paste() async {
    final text = await readClipboard();
    if (text == null || !mounted) return;
    // A pasted secret is recognised, never written into the field.
    _field.clear();
    await _recognise(text);
  }

  void _clear() {
    _debounce?.cancel();
    _serial++;
    _field.clear();
    if (_autoName != null && _name.text.trim() == _autoName) _name.clear();
    _autoName = null;
    setState(() {
      _raw = '';
      _kind = null;
      _info = null;
      _error = null;
    });
  }

  /// A native invitation is taken as it is. Other formats are checked by
  /// Rust, which reads a remote desktop's and names a setup string.
  Future<void> _recognise(String text) async {
    final serial = ++_serial;
    final l10n = context.l10n;
    final invitation = text.trim();
    setState(() {
      _raw = invitation;
      _kind = null;
      _info = null;
      _error = null;
    });
    if (invitation.isEmpty) return;
    if (invitation.startsWith('pbc1.')) {
      // Its service, fingerprint and token are Rust's to read when it is
      // added; one too short to hold them is refused now.
      if (invitation.length < 17) {
        setState(() => _error = l10n.agentsAddInvalid);
        return;
      }
      _field.clear();
      setState(() => _kind = _Kind.computer);
      return;
    }
    try {
      final info = await widget.desktop.inspectInvitation(invitation);
      if (!mounted || serial != _serial) return;
      if (info.format == DesktopInvitationFormat.owner) {
        setState(() => _error = l10n.agentsAddOwner);
        return;
      }
      _field.clear();
      setState(() {
        _kind = _Kind.desktop;
        _info = info;
      });
      final typed = _name.text.trim();
      if (typed.isEmpty || typed == _autoName) _name.text = info.name;
      _autoName = info.name;
    } catch (error) {
      if (!mounted || serial != _serial) return;
      final code = error is DesktopCallException ? error.code : null;
      setState(
        () => _error = code == 'SETUP_STRING'
            ? l10n.agentsAddSetupString
            : l10n.agentsAddInvalid,
      );
    }
  }

  Future<void> _add(ComputerUseStore store) async {
    final l10n = context.l10n;
    final before = {for (final c in store.computers) c.id};
    final name = _name.text.trim();
    setState(() => _error = null);
    try {
      await store.add(_raw, name: name.isEmpty ? null : name);
      if (!mounted) return;
      final added = store.computers
          .where((c) => !before.contains(c.id))
          .firstOrNull;
      showToast(
        context,
        l10n.agentsAdded(added?.name ?? name),
        kind: ToastKind.success,
      );
      Navigator.of(context).pop();
    } catch (error) {
      if (mounted) setState(() => _error = agentErrorText(l10n, error));
    }
  }

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final scheme = Theme.of(context).colorScheme;
    final store = widget.store;
    return ListenableBuilder(
      listenable: store,
      builder: (context, _) {
        final adding = store.isBusy(ComputerUseAction.add);
        final kind = _kind;
        final info = _info;
        return Padding(
          key: const Key('agents-add-panel'),
          padding: const EdgeInsets.fromLTRB(24, 20, 24, 24),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            mainAxisSize: MainAxisSize.min,
            children: [
              PanelHeader(
                title: l10n.agentsAddTitle,
                size: 18,
                closeKey: const Key('agents-add-close'),
              ),
              const SizedBox(height: 6),
              Text(
                l10n.agentsAddBody,
                style: TextStyle(
                  fontSize: 13,
                  height: 1.5,
                  color: quietText(scheme),
                ),
              ),
              const SizedBox(height: 16),
              Text(
                l10n.agentsAddInvite,
                style: TextStyle(fontSize: 13, color: scheme.onSurfaceVariant),
              ),
              const SizedBox(height: 8),
              if (kind != null)
                AgentWell(
                  value: maskInvitation(_raw),
                  valueKey: const Key('agents-add-masked'),
                  buttons: [
                    AgentWellButton(
                      key: const Key('agents-add-clear'),
                      icon: AppIcons.close,
                      label: MaterialLocalizations.of(
                        context,
                      ).clearButtonTooltip,
                      onPressed: adding ? null : _clear,
                    ),
                  ],
                )
              else
                InvitePasteField(
                  fieldKey: const Key('agents-add-invite'),
                  pasteKey: const Key('agents-add-paste'),
                  controller: _field,
                  autofocus: true,
                  onChanged: _edit,
                  onPaste: () => unawaited(_paste()),
                ),
              if (kind != null) ...[
                const SizedBox(height: 8),
                Text(
                  switch (kind) {
                    _Kind.computer => l10n.agentsAddKindComputer,
                    _Kind.desktop
                        when info?.format == DesktopInvitationFormat.agent =>
                      l10n.agentsAddKindPaired(info!.service),
                    _Kind.desktop => l10n.agentsAddKindDesktop(
                      info?.service ?? '',
                    ),
                  },
                  key: const Key('agents-add-kind'),
                  style: TextStyle(fontSize: 12.5, color: quietText(scheme)),
                ),
                if (info != null)
                  Text(
                    l10n.addRecognized(info.fingerprint),
                    style: TextStyle(fontSize: 12.5, color: quietText(scheme)),
                  ),
              ],
              if (_error case final error?) ...[
                const SizedBox(height: 8),
                Text(
                  error,
                  key: const Key('agents-add-error'),
                  style: TextStyle(fontSize: 12.5, color: scheme.error),
                ),
              ],
              const SizedBox(height: 16),
              TextField(
                key: const Key('agents-add-name'),
                controller: _name,
                // Names are shown in clear: an invitation pasted in is
                // refused.
                inputFormatters: [computerNameLimit],
                decoration: InputDecoration(
                  labelText: l10n.agentsAddName,
                  helperText: l10n.agentsAddNameHelp,
                  helperMaxLines: 2,
                ),
                onSubmitted: (_) {
                  if (kind != null && !adding) unawaited(_add(store));
                },
              ),
              const SizedBox(height: 20),
              Row(
                mainAxisAlignment: MainAxisAlignment.end,
                children: [
                  TextButton(
                    onPressed: () => Navigator.of(context).pop(),
                    child: Text(l10n.cancel),
                  ),
                  const SizedBox(width: 10),
                  FilledButton(
                    key: const Key('agents-add-submit'),
                    onPressed: kind == null || adding
                        ? null
                        : () => unawaited(_add(store)),
                    child: adding
                        ? const SizedBox.square(
                            dimension: 18,
                            child: CircularProgressIndicator(strokeWidth: 2),
                          )
                        : Text(l10n.agentsAdd),
                  ),
                ],
              ),
            ],
          ),
        );
      },
    );
  }
}

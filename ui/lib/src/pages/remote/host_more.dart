import 'dart:async';
import 'dart:io' show Platform;

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:pb_mapper_ui/src/common/l10n_extension.dart';
import 'package:pb_mapper_ui/src/pages/remote/agents/agent_widgets.dart';
import 'package:pb_mapper_ui/src/pages/remote/host_parts.dart';
import 'package:pb_mapper_ui/src/pages/remote/operator_settings.dart';
import 'package:pb_mapper_ui/src/pages/remote/remote_format.dart';
import 'package:pb_mapper_ui/src/shell/app_scope.dart';
import 'package:pb_mapper_ui/src/state/computer_use_store.dart';
import 'package:pb_mapper_ui/src/state/desktop_store.dart';
import 'package:pb_mapper_ui/src/theme/app_icons.dart';
import 'package:pb_mapper_ui/src/theme/app_theme.dart';
import 'package:pb_mapper_ui/src/theme/fonts.dart';
import 'package:pb_mapper_ui/src/theme/metrics.dart';
import 'package:pb_mapper_ui/src/widgets/surfaces.dart';

/// What the card folds away under More settings: the display, how far
/// agents may go, who may operate at once, the invitations by role, the
/// name, Windows' background service, and revoking the invitation. A phone
/// has one display and no service: its More keeps the limits, the name and
/// the revoking, which gives the phone a new identity, so its agents'
/// invitation goes too.
class HostMore extends StatelessWidget {
  const HostMore({super.key, required this.view});

  final DesktopHostView view;

  Future<void> _switchDisplay(BuildContext context, int id) async {
    if (id == view.displayId) return;
    final l10n = context.l10n;
    final desktop = AppScope.of(context).store.desktop;
    final yes = await confirmDestructive(
      context,
      title: l10n.hostDisplaySwitchTitle,
      body: l10n.hostDisplaySwitchBody,
      action: l10n.hostDisplaySwitchAction,
    );
    if (yes) await desktop.setHostDisplay(id);
  }

  Future<void> _powers(BuildContext context, {bool? shell, bool? files}) async {
    final l10n = context.l10n;
    try {
      await AppScope.of(
        context,
      ).computerUse.setHost(shell: shell, files: files);
    } catch (error) {
      if (context.mounted) {
        showAgentFailure(context, l10n.agentsHostFailed, error);
      }
    }
  }

  /// Replacing legacy trust is explicit. The app never saves a temporary
  /// grant.
  Future<void> _separate(BuildContext context) async {
    final l10n = context.l10n;
    final desktop = AppScope.of(context).store.desktop;
    final yes = await confirmDestructive(
      context,
      title: l10n.separateGrants,
      body: l10n.separateGrantsConfirm,
      action: l10n.separateGrantsEnable,
    );
    if (yes) await desktop.pairHost();
  }

  Future<void> _rename(BuildContext context) async {
    final desktop = AppScope.of(context).store.desktop;
    final service = await showDialog<String>(
      context: context,
      builder: (_) => _RenameServiceDialog(
        current:
            view.service ??
            view.defaultService ??
            defaultServiceName(Platform.localHostname),
      ),
    );
    if (service != null && service != view.service) {
      await desktop.renameHostService(service);
    }
  }

  /// The service takes the grant over with its invitation, which setting it
  /// up may restart the app for.
  void _useService(DesktopStore desktop) {
    final display = view.displayId ?? view.displays.firstOrNull?.id;
    if (display == null) return;
    unawaited(
      desktop.enableHost(
        displayId: display,
        allowControl: view.controlAllowed,
        service: view.service,
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final scheme = Theme.of(context).colorScheme;
    final scope = AppScope.of(context);
    final desktop = scope.store.desktop, agents = scope.computerUse;
    final v = view;
    final live = v.sharing && !v.held && v.otherRelay == null;
    final busy = v.enabling || v.restarting;
    return ListenableBuilder(
      listenable: agents,
      builder: (context, _) {
        final host = agents.host;
        final powers = !v.phone && !v.background && host.enabled;
        // A rename restarts the running local host under the new name: the
        // background service's name is fixed, and a stopped host has none.
        final renameHint = v.background
            ? l10n.hostBackgroundStopFirst
            : v.sharing
            ? null
            : l10n.hostRenameStartFirst;
        return Column(
          key: const Key('host-more-settings'),
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            if (!v.phone)
              HostSettingRow(
                label: l10n.hostDisplay,
                value: DisplayPicker(
                  displays: v.displays,
                  selected: v.displayId,
                  disabledHint: v.background
                      ? l10n.hostBackgroundStopFirst
                      : null,
                  onSelected: v.sharing && !v.background
                      ? (id) => unawaited(_switchDisplay(context, id))
                      : null,
                ),
              ),
            if (powers) ...[
              AgentSwitchRow(
                switchKey: const Key('agents-shell'),
                title: l10n.agentsShell,
                subtitle: l10n.agentsShellHelp,
                value: host.shell,
                busy: agents.isBusy(ComputerUseAction.shell),
                onChanged: (on) => unawaited(_powers(context, shell: on)),
              ),
              AgentSwitchRow(
                switchKey: const Key('agents-files'),
                title: l10n.agentsFiles,
                subtitle: l10n.agentsFilesHelp,
                value: host.files,
                busy: agents.isBusy(ComputerUseAction.files),
                onChanged: (on) => unawaited(_powers(context, files: on)),
              ),
            ],
            if (live)
              HostSettingRow(
                key: const Key('host-operators'),
                label: l10n.operatorSettings,
                onTap: () => showOperatorSettings(context, desktop),
              ),
            if (live && !v.phone && !v.paired)
              HostSettingRow(
                key: const Key('host-separate'),
                label: l10n.separateGrants,
                onTap: busy ? null : () => unawaited(_separate(context)),
              ),
            HostSettingRow(
              key: const Key('host-rename'),
              label: l10n.hostServiceName,
              hint: renameHint,
              onTap: renameHint == null
                  ? () => unawaited(_rename(context))
                  : null,
            ),
            if (v.backgroundService) ...[
              if (v.background)
                HostSettingRow(
                  label: l10n.hostSecure,
                  value: _HelperValue(
                    helper: v.helper,
                    desktop: desktop,
                    offerUpdate: !v.held,
                  ),
                )
              else
                HostSettingRow(
                  key: const Key('host-use-service'),
                  label: l10n.hostUseService,
                  help: l10n.hostUseServiceHelp,
                  value: Text(
                    l10n.hostUseServiceAction,
                    style: const TextStyle(fontWeight: FontWeight.w600),
                  ),
                  onTap: busy ? null : () => _useService(desktop),
                ),
              if (v.background)
                HostSettingRow(
                  key: const Key('host-helper-install'),
                  label: l10n.hostHelperInstall,
                  onTap: busy
                      ? null
                      : () => unawaited(desktop.helperAction('install')),
                ),
              if (v.helper != DesktopHelperState.none) ...[
                HostSettingRow(
                  key: const Key('host-helper-disable'),
                  label: l10n.hostHelperDisable,
                  onTap: busy
                      ? null
                      : () => unawaited(desktop.helperAction('disable')),
                ),
                HostSettingRow(
                  key: const Key('host-helper-uninstall'),
                  label: l10n.hostHelperUninstall,
                  onTap: busy
                      ? null
                      : () => unawaited(desktop.helperAction('uninstall')),
                ),
              ],
            ],
            HostSettingRow(
              key: const Key('host-revoke'),
              label: l10n.hostRevoke,
              color: scheme.error,
              onTap: () =>
                  unawaited(revokeInvitation(context, desktop, phone: v.phone)),
            ),
          ],
        );
      },
    );
  }
}

/// One setting under More: its name, and its value, its control or where a
/// tap leads at the end.
class HostSettingRow extends StatelessWidget {
  const HostSettingRow({
    super.key,
    required this.label,
    this.help,
    this.hint,
    this.value,
    this.color,
    this.onTap,
  });

  final String label;
  final String? help;

  /// Why it cannot be tapped, as its tooltip.
  final String? hint;
  final Widget? value;
  final Color? color;
  final VoidCallback? onTap;

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    final waits = onTap == null && value == null;
    final row = InkWell(
      borderRadius: BorderRadius.circular(kControlRadius),
      mouseCursor: onTap == null ? SystemMouseCursors.basic : clickable,
      onTap: onTap,
      child: ConstrainedBox(
        constraints: const BoxConstraints(minHeight: 44),
        child: Padding(
          padding: const EdgeInsets.symmetric(vertical: 6),
          child: DefaultTextStyle.merge(
            style: TextStyle(fontSize: 13.5, color: scheme.onSurface),
            child: Row(
              children: [
                Expanded(
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      Text(
                        label,
                        style: TextStyle(
                          fontSize: 14,
                          color: waits ? onSurfaceMuted(scheme) : color,
                        ),
                      ),
                      if (help case final help?)
                        Text(
                          help,
                          style: TextStyle(
                            fontSize: 12.5,
                            height: 1.45,
                            color: quietText(scheme),
                          ),
                        ),
                    ],
                  ),
                ),
                const SizedBox(width: 12),
                if (value case final value?)
                  ConstrainedBox(
                    constraints: const BoxConstraints(maxWidth: 240),
                    child: value,
                  )
                else if (color == null)
                  Icon(
                    AppIcons.chevronRight,
                    size: AppIconSize.inline,
                    color: onSurfaceMuted(scheme),
                  ),
              ],
            ),
          ),
        ),
      ),
    );
    return hint == null ? row : Tooltip(message: hint, child: row);
  }
}

/// The helper service's state on the card, with Update when it is too old
/// for this app (D2).
class _HelperValue extends StatelessWidget {
  const _HelperValue({
    required this.helper,
    required this.desktop,
    this.offerUpdate = true,
  });

  final DesktopHelperState helper;
  final DesktopStore desktop;

  /// Off where the card offers the update already, beside why.
  final bool offerUpdate;

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final scheme = Theme.of(context).colorScheme;
    final text = switch (helper) {
      DesktopHelperState.ready => l10n.hostHelperReady,
      DesktopHelperState.stopped => l10n.hostHelperStopped,
      DesktopHelperState.none => l10n.hostHelperNone,
      DesktopHelperState.unverified => l10n.hostHelperUnverified,
      DesktopHelperState.outdated => l10n.hostHelperUpdate,
    };
    return Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        if (helper == DesktopHelperState.ready) ...[
          Icon(
            AppIcons.check,
            size: AppIconSize.inline,
            color: successColor(scheme),
          ),
          const SizedBox(width: 6),
        ],
        Flexible(child: Text(text, textAlign: TextAlign.end)),
        if (helper == DesktopHelperState.outdated && offerUpdate) ...[
          const SizedBox(width: 4),
          TextButton(
            key: const Key('host-helper-update'),
            style: TextButton.styleFrom(
              minimumSize: const Size(0, 32),
              padding: const EdgeInsets.symmetric(horizontal: 10),
              textStyle: buttonLabel(context, 13, weight: FontWeight.w600),
            ),
            onPressed: () => unawaited(desktop.helperAction('install')),
            child: Text(l10n.hostHelperUpdateAction),
          ),
        ],
      ],
    );
  }
}

/// The shared display: its number and size, never the OS's name for it.
class DisplayPicker extends StatelessWidget {
  const DisplayPicker({
    super.key,
    required this.displays,
    required this.selected,
    required this.onSelected,
    this.disabledHint,
  });

  final List<DesktopDisplay> displays;
  final int? selected;

  /// Null: the picker shows the display but cannot change it.
  final ValueChanged<int>? onSelected;

  /// Why it cannot change, as its tooltip.
  final String? disabledHint;

  String _label(BuildContext context, int index) {
    final d = displays[index];
    return context.l10n.hostDisplayValue(
      index + 1,
      '${d.width}',
      '${d.height}',
    );
  }

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    final index = displays.indexWhere((d) => d.id == selected);
    if (index < 0) return const Text('—');
    final onSelected = this.onSelected;
    const key = Key('host-display');
    if (onSelected == null || displays.length < 2) {
      final value = Text(_label(context, index), key: key);
      return disabledHint == null
          ? value
          : Tooltip(message: disabledHint, child: value);
    }
    return MenuAnchor(
      menuChildren: [
        for (final (i, d) in displays.indexed)
          MenuItemButton(
            key: Key('host-display-${d.id}'),
            leadingIcon: Icon(
              d.id == selected ? AppIcons.check : null,
              size: AppIconSize.inline,
            ),
            onPressed: () => onSelected(d.id),
            child: Text(_label(context, i)),
          ),
      ],
      builder: (context, menu, _) => TextButton(
        key: key,
        style: TextButton.styleFrom(
          minimumSize: const Size(0, 36),
          padding: const EdgeInsets.symmetric(horizontal: 8),
          foregroundColor: scheme.onSurface,
          textStyle: buttonLabel(context, 13.5, weight: FontWeight.w400),
        ),
        onPressed: () => menu.isOpen ? menu.close() : menu.open(),
        child: Row(
          mainAxisSize: MainAxisSize.min,
          children: [
            Flexible(
              child: Text(
                _label(context, index),
                overflow: TextOverflow.ellipsis,
              ),
            ),
            const SizedBox(width: 6),
            const Icon(AppIcons.chevronDown, size: AppIconSize.inline),
          ],
        ),
      ),
    );
  }
}

/// What a desktop service name may follow `desktop:` with.
final _serviceSuffix = RegExp(r'^[A-Za-z0-9._:-]{1,120}$');

class _RenameServiceDialog extends StatefulWidget {
  const _RenameServiceDialog({required this.current});

  final String current;

  @override
  State<_RenameServiceDialog> createState() => _RenameServiceDialogState();
}

class _RenameServiceDialogState extends State<_RenameServiceDialog> {
  late final _suffix = TextEditingController(
    text: widget.current.startsWith('desktop:')
        ? widget.current.substring('desktop:'.length)
        : widget.current,
  );

  @override
  void dispose() {
    _suffix.dispose();
    super.dispose();
  }

  bool get _valid => _serviceSuffix.hasMatch(_suffix.text.trim());

  void _save() {
    if (_valid) Navigator.of(context).pop('desktop:${_suffix.text.trim()}');
  }

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final scheme = Theme.of(context).colorScheme;
    return AlertDialog(
      title: Text(l10n.hostServiceName),
      content: Column(
        mainAxisSize: MainAxisSize.min,
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          TextField(
            key: const Key('host-rename-field'),
            controller: _suffix,
            autofocus: true,
            style: mono(fontSize: 13.5),
            inputFormatters: [LengthLimitingTextInputFormatter(120)],
            decoration: InputDecoration(
              prefixText: 'desktop:',
              prefixStyle: mono(fontSize: 13.5, color: quietText(scheme)),
            ),
            onSubmitted: (_) => _save(),
          ),
          const SizedBox(height: 12),
          Text(
            l10n.hostServiceRenameBody,
            style: TextStyle(fontSize: 12.5, color: scheme.onSurfaceVariant),
          ),
        ],
      ),
      actions: [
        TextButton(
          onPressed: () => Navigator.of(context).pop(),
          child: Text(l10n.cancel),
        ),
        ListenableBuilder(
          listenable: _suffix,
          builder: (context, _) => FilledButton(
            key: const Key('host-rename-save'),
            onPressed: _valid ? _save : null,
            child: Text(l10n.save),
          ),
        ),
      ],
    );
  }
}

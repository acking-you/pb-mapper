import 'dart:async';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../../common/app_toast.dart';
import '../../common/l10n_extension.dart';
import '../../state/desktop_store.dart';
import '../../theme/app_icons.dart';
import '../../widgets/surfaces.dart';
import 'operator_identity.dart';

Future<void> copyRoleGrant(
  BuildContext context,
  DesktopStore desktop,
  String role, {
  bool manager = false,
}) async {
  final l10n = context.l10n;
  final owner = role == 'owner';
  final yes = await confirmDestructive(
    context,
    title: manager
        ? l10n.copyManagerGrant
        : owner
        ? l10n.copyOwnerGrant
        : l10n.copyAgentGrant,
    body: manager
        ? l10n.managerGrantWarning
        : owner
        ? l10n.ownerGrantWarning
        : l10n.agentGrantWarning,
    action: l10n.copy,
  );
  if (!yes || !context.mounted) return;
  final grant = await desktop.issueInvitation(role, manager: manager);
  if (grant == null) {
    if (context.mounted) {
      showToast(context, l10n.operatorInviteFailed, kind: ToastKind.error);
    }
    return;
  }
  try {
    await Clipboard.setData(ClipboardData(text: grant.invitation));
  } catch (_) {
    if (context.mounted) {
      showToast(context, l10n.operatorClipboardFailed, kind: ToastKind.error);
    }
    return;
  }
  if (!context.mounted) return;
  final id = grant.participant;
  showToast(
    context,
    id == null ? l10n.hostInviteCopied : l10n.agentGrantCopied(id),
    kind: ToastKind.success,
  );
}

class OperatorSettingsButton extends StatelessWidget {
  const OperatorSettingsButton({super.key, required this.desktop});
  final DesktopStore desktop;

  @override
  Widget build(BuildContext context) => OutlinedButton.icon(
    onPressed: () => showDialog<void>(
      context: context,
      builder: (_) => _Settings(desktop: desktop),
    ),
    icon: const Icon(AppIcons.control, size: 16),
    label: Text(context.l10n.operatorSettings),
  );
}

class _Settings extends StatefulWidget {
  const _Settings({required this.desktop});
  final DesktopStore desktop;
  @override
  State<_Settings> createState() => _SettingsState();
}

class _SettingsState extends State<_Settings> {
  DesktopOperators? _live;
  DesktopLimits? _draft;
  bool _busy = false, _loading = true;
  Timer? _refresh;
  int _request = 0;

  @override
  void initState() {
    super.initState();
    _load();
  }

  @override
  void dispose() {
    _refresh?.cancel();
    super.dispose();
  }

  // Only while this dialog is open. No connection to a remote device is
  // started. A delayed refresh cannot overwrite a mutation or an edit.
  Future<void> _load() async {
    _refresh?.cancel();
    final request = ++_request;
    final live = await widget.desktop.hostOperators();
    if (!mounted || request != _request) return;
    setState(() {
      _loading = false;
      if (_live?.run != live?.run) _draft = null;
      _live = live;
    });
    if (live != null) {
      _refresh = Timer(const Duration(seconds: 2), _load);
    }
  }

  Future<void> _mutate(Future<void> Function() action) async {
    if (_busy) return;
    ++_request;
    _refresh?.cancel();
    setState(() => _busy = true);
    try {
      await action();
    } finally {
      if (mounted) {
        setState(() => _busy = false);
        await _load();
      }
    }
  }

  Future<void> _save(DesktopLimits limits) => _mutate(() async {
    final saved = await widget.desktop.hostOperators(limits: limits);
    if (!mounted) return;
    final l10n = context.l10n;
    if (saved == null) {
      showToast(context, l10n.operatorLimitsFailed, kind: ToastKind.error);
      return;
    }
    _live = saved;
    _draft = null;
    showToast(context, l10n.operatorLimitsSaved, kind: ToastKind.success);
  });

  Future<void> _revoke(String run, int id) => _mutate(() async {
    final l10n = context.l10n;
    final yes = await confirmDestructive(
      context,
      title: l10n.operatorRevokeTitle(id),
      body: l10n.operatorRevokeBody,
      action: l10n.operatorRevoke,
    );
    if (!yes || !mounted) return;
    final result = await widget.desktop.revokeAgent(run, id);
    if (!mounted) return;
    final (message, kind) = switch (result) {
      'applied' => (l10n.operatorRevoked(id), ToastKind.success),
      'pending' ||
      'unconfirmed' => (l10n.operatorRevokePending, ToastKind.warning),
      _ => (l10n.operatorRevokeFailed, ToastKind.error),
    };
    showToast(context, message, kind: kind);
  });

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final live = _live;
    final limits = _draft ?? live?.limits;
    return AlertDialog(
      backgroundColor: Theme.of(context).colorScheme.surface.withAlpha(255),
      scrollable: true,
      insetPadding: const EdgeInsets.symmetric(horizontal: 16, vertical: 24),
      title: Row(
        children: [
          Expanded(child: Text(l10n.operatorSettings)),
          IconButton(
            tooltip: l10n.refresh,
            onPressed: _busy ? null : _load,
            icon: const Icon(AppIcons.refresh, size: 18),
          ),
        ],
      ),
      content: SizedBox(
        width: 456,
        child: live == null || limits == null
            ? _loading
                  ? const LinearProgressIndicator()
                  : Text(l10n.operatorLimitsUnavailable)
            : ValueListenableBuilder(
                valueListenable: widget.desktop.hostView,
                builder: (context, host, _) =>
                    _content(context, host, live, limits),
              ),
      ),
      actions: [
        TextButton(
          onPressed: _busy ? null : () => Navigator.pop(context),
          child: Text(l10n.close),
        ),
        FilledButton(
          onPressed:
              !_busy &&
                  live != null &&
                  limits != null &&
                  limits != live.limits &&
                  live.fits(limits)
              ? () => _save(limits)
              : null,
          child: Text(l10n.save),
        ),
      ],
    );
  }

  Widget _content(
    BuildContext context,
    DesktopHostView host,
    DesktopOperators live,
    DesktopLimits limits,
  ) {
    final l10n = context.l10n;
    final theme = Theme.of(context);
    final colors = operatorColors(live.members);
    final count = live.members.length;
    final run = live.run;
    final agentCount = live.members.where((m) => m.agent).length;
    final full = count >= live.limits.total || agentCount >= live.limits.agents;
    final canIssue =
        host.paired && host.sharing && host.controlAllowed && run != null;
    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        Text(l10n.operatorLimitsHelp),
        const SizedBox(height: 16),
        Row(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            _field(
              l10n.operatorLimitsTotal,
              1,
              8,
              limits.total,
              (n) => (total: n, humans: limits.humans, agents: limits.agents),
            ),
            const SizedBox(width: 10),
            _field(
              l10n.operatorLimitsHumans,
              1,
              4,
              limits.humans,
              (n) => (total: limits.total, humans: n, agents: limits.agents),
            ),
            const SizedBox(width: 10),
            _field(
              l10n.operatorLimitsAgents,
              0,
              8,
              limits.agents,
              (n) => (total: limits.total, humans: limits.humans, agents: n),
            ),
          ],
        ),
        if (!live.fits(limits)) ...[
          const SizedBox(height: 10),
          Text(
            l10n.operatorLimitsConflict,
            style: TextStyle(color: theme.colorScheme.error),
          ),
        ],
        const Divider(height: 32),
        Text(
          l10n.operatorCount(count, live.limits.total),
          style: theme.textTheme.titleSmall,
        ),
        const SizedBox(height: 8),
        if (count == 0)
          Text(l10n.operatorEmpty, style: theme.textTheme.bodySmall),
        for (final member in live.members)
          Padding(
            padding: const EdgeInsets.symmetric(vertical: 6),
            child: Row(
              children: [
                CircleAvatar(
                  radius: 16,
                  backgroundColor: colors[member.participant],
                  child: Icon(
                    operatorIcon(member),
                    color: Colors.white,
                    size: 17,
                  ),
                ),
                const SizedBox(width: 12),
                Expanded(
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      Text(
                        operatorName(l10n, member),
                        style: theme.textTheme.titleSmall,
                      ),
                      Text(
                        [
                          member.connected
                              ? l10n.operatorOnline
                              : l10n.operatorReserved,
                          if (member.point case final point?)
                            '${point.x}, ${point.y}',
                        ].join(' · '),
                        style: theme.textTheme.bodySmall,
                      ),
                    ],
                  ),
                ),
                if (member.agent && host.paired && run != null)
                  TextButton(
                    style: TextButton.styleFrom(
                      foregroundColor: theme.colorScheme.error,
                    ),
                    onPressed: _busy
                        ? null
                        : () => _revoke(run, member.participant),
                    child: Text(l10n.operatorRevoke),
                  ),
              ],
            ),
          ),
        const SizedBox(height: 14),
        Text(
          host.phone
              ? l10n.operatorLimitsPhone
              : host.paired
              ? l10n.operatorLimitsReserved
              : l10n.operatorLimitsLegacy,
          style: theme.textTheme.bodySmall,
        ),
        if (canIssue) ...[
          const SizedBox(height: 12),
          Wrap(
            spacing: 8,
            runSpacing: 8,
            children: [
              OutlinedButton.icon(
                icon: const Icon(AppIcons.agent, size: 16),
                onPressed: _busy || full
                    ? null
                    : () => _mutate(
                        () => copyRoleGrant(context, widget.desktop, 'agent'),
                      ),
                label: Text(l10n.copyAgentGrant),
              ),
              TextButton.icon(
                icon: const Icon(AppIcons.lock, size: 16),
                onPressed: _busy
                    ? null
                    : () => _mutate(
                        () => copyRoleGrant(
                          context,
                          widget.desktop,
                          'owner',
                          manager: true,
                        ),
                      ),
                label: Text(l10n.copyManagerGrant),
              ),
            ],
          ),
        ],
      ],
    );
  }

  Widget _field(
    String label,
    int min,
    int max,
    int value,
    DesktopLimits Function(int) change,
  ) => Expanded(
    child: Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Text(label, style: Theme.of(context).textTheme.labelMedium),
        const SizedBox(height: 5),
        Semantics(
          label: label,
          child: DropdownButtonFormField<int>(
            key: ValueKey((label, value)),
            initialValue: value,
            icon: const Icon(AppIcons.chevronDown, size: 16),
            isExpanded: true,
            decoration: const InputDecoration(
              isDense: true,
              contentPadding: EdgeInsets.symmetric(
                horizontal: 10,
                vertical: 12,
              ),
              border: OutlineInputBorder(),
            ),
            items: [
              for (var i = min; i <= max; i++)
                DropdownMenuItem(value: i, child: Text('$i')),
            ],
            onChanged: _busy
                ? null
                : (n) {
                    if (n != null) setState(() => _draft = change(n));
                  },
          ),
        ),
      ],
    ),
  );
}

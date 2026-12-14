import 'dart:async';

import 'package:flutter/material.dart';
import 'package:pb_mapper_ui/l10n/app_localizations.dart';
import 'package:pb_mapper_ui/src/common/app_toast.dart';
import 'package:pb_mapper_ui/src/common/l10n_extension.dart';
import 'package:pb_mapper_ui/src/ffi/desktop_api.dart';
import 'package:pb_mapper_ui/src/pages/remote/agents/add_agent_computer.dart';
import 'package:pb_mapper_ui/src/pages/remote/agents/agent_widgets.dart';
import 'package:pb_mapper_ui/src/pages/remote/agents/agent_workbench.dart';
import 'package:pb_mapper_ui/src/pages/remote/add_computer.dart'
    show PanelHeader;
import 'package:pb_mapper_ui/src/pages/remote/remote_actions.dart'
    show askComputerName;
import 'package:pb_mapper_ui/src/pages/remote/remote_format.dart';
import 'package:pb_mapper_ui/src/shell/app_scope.dart';
import 'package:pb_mapper_ui/src/state/computer_use_store.dart';
import 'package:pb_mapper_ui/src/theme/app_icons.dart';
import 'package:pb_mapper_ui/src/theme/app_theme.dart';
import 'package:pb_mapper_ui/src/theme/metrics.dart';
import 'package:pb_mapper_ui/src/widgets/status.dart';
import 'package:pb_mapper_ui/src/widgets/surfaces.dart';

/// The computers agents can use: each with where it comes from, the way
/// agents have to it and whether one is connected, with Test and Preview,
/// and Rename and Remove for the ones added here. Add by invitation; and
/// while a remote desktop is open, its computer for agents too.
class AgentComputersCard extends StatelessWidget {
  const AgentComputersCard({super.key});

  @override
  Widget build(BuildContext context) {
    final scope = AppScope.of(context);
    final store = scope.computerUse;
    final session = scope.store.desktop.session;
    return ListenableBuilder(
      listenable: Listenable.merge([store, session]),
      builder: (context, _) {
        final l10n = context.l10n;
        final scheme = Theme.of(context).colorScheme;
        final computers = store.computers;
        final offer = _sessionOffer(session.value, store);
        return GroupCard(
          title: l10n.agentsComputersTitle,
          icon: AppIcons.remote,
          padding: const EdgeInsets.fromLTRB(20, 18, 20, 18),
          trailing: TextButton.icon(
            key: const Key('agents-add'),
            style: TextButton.styleFrom(
              minimumSize: const Size(0, 34),
              padding: const EdgeInsets.symmetric(horizontal: 10),
              textStyle: buttonLabel(context, 13.5),
            ),
            onPressed: () => unawaited(showAddAgentComputer(context)),
            icon: const Icon(AppIcons.add, size: AppIconSize.inline),
            label: Text(l10n.agentsAdd),
          ),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              if (!store.status.supported.remember) ...[
                Text(
                  l10n.agentsSessionOnly,
                  key: const Key('agents-session-only'),
                  style: TextStyle(fontSize: 12.5, color: quietText(scheme)),
                ),
                const SizedBox(height: 10),
              ],
              if (store.status.addedUnavailable) ...[
                AgentNotice(
                  key: const Key('agents-added-unavailable'),
                  icon: AppIcons.lock,
                  text: l10n.agentsAddedUnavailable,
                ),
                const SizedBox(height: 10),
              ],
              if (!store.gateway.enabled) ...[
                Text(
                  l10n.agentsAccessOffNote,
                  key: const Key('agents-access-off'),
                  style: TextStyle(fontSize: 12.5, color: quietText(scheme)),
                ),
                const SizedBox(height: 10),
              ],
              if (offer != null) ...[
                _SessionOffer(target: offer, store: store),
                const SizedBox(height: 10),
              ],
              if (computers.isNotEmpty) ...[
                Wrap(
                  crossAxisAlignment: WrapCrossAlignment.center,
                  spacing: 10,
                  children: [
                    TextButton.icon(
                      onPressed: () => unawaited(store.refresh()),
                      icon: const Icon(
                        AppIcons.refresh,
                        size: AppIconSize.inline,
                      ),
                      label: Text(l10n.agentsPassiveRefresh),
                    ),
                    Text(
                      l10n.agentsActiveHint,
                      style: TextStyle(
                        fontSize: 12.5,
                        color: quietText(scheme),
                      ),
                    ),
                  ],
                ),
                const SizedBox(height: 12),
              ],
              if (computers.isEmpty)
                EmptyNote(
                  icon: AppIcons.agent,
                  // Only where agents may use this computer is it one to add.
                  text: store.status.supported.host
                      ? l10n.agentsComputersEmpty
                      : l10n.agentsComputersEmptyRemote,
                )
              else
                for (final (i, c) in computers.indexed) ...[
                  if (i > 0) Divider(height: 17, color: scheme.outlineVariant),
                  _ComputerRow(key: ValueKey(c.id), computer: c, store: store),
                ],
            ],
          ),
        );
      },
    );
  }

  /// The computer the remote-desktop viewer shows, while it is connected
  /// or paused and agents cannot use it yet: a remembered computer is
  /// listed under its vault id while the vault is open, and one added from
  /// this session is done.
  static DesktopTarget? _sessionOffer(
    DesktopSessionView session,
    ComputerUseStore store,
  ) {
    final target = session.target;
    // Paused behind Back, the viewer still holds its connection.
    final live = session.connected || session.phase == DesktopPhase.paused;
    if (target == null || !live) return null;
    final id = target.computerId;
    if (id != null && store.computers.any((c) => c.id == id)) return null;
    if (store.sessionAdded(sessionKey(target))) return null;
    return target;
  }

  /// Tells one viewer session's computer from another's.
  static String sessionKey(DesktopTarget target) =>
      target.computerId ?? 'name:${target.name}';
}

/// You are viewing this computer: agents can use it too.
class _SessionOffer extends StatelessWidget {
  const _SessionOffer({required this.target, required this.store});

  final DesktopTarget target;
  final ComputerUseStore store;

  Future<void> _add(BuildContext context) async {
    final l10n = context.l10n;
    try {
      await store.addSession(
        session: AgentComputersCard.sessionKey(target),
        name: target.name,
      );
      if (context.mounted) {
        showToast(
          context,
          l10n.agentsAdded(target.name),
          kind: ToastKind.success,
        );
      }
    } on DesktopCallException catch (error) {
      if (!context.mounted) return;
      if (error.code == 'ALREADY_EXISTS') {
        showToast(context, l10n.agentsAddExists, kind: ToastKind.info);
      } else {
        showAgentFailure(
          context,
          l10n.agentsSessionFailed(target.name),
          error,
          session: true,
        );
      }
    } catch (error) {
      if (context.mounted) {
        showAgentFailure(context, l10n.agentsSessionFailed(target.name), error);
      }
    }
  }

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final scheme = Theme.of(context).colorScheme;
    final busy = store.isBusy(ComputerUseAction.session);
    return Container(
      key: const Key('agents-session-offer'),
      padding: const EdgeInsets.fromLTRB(14, 10, 10, 10),
      decoration: BoxDecoration(
        color: scheme.tertiaryContainer.withValues(alpha: 0.45),
        borderRadius: BorderRadius.circular(kRowRadius),
      ),
      child: Wrap(
        alignment: WrapAlignment.spaceBetween,
        crossAxisAlignment: WrapCrossAlignment.center,
        spacing: 10,
        runSpacing: 6,
        children: [
          Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              Icon(
                AppIcons.remote,
                size: AppIconSize.inline,
                color: signalColor(scheme),
              ),
              const SizedBox(width: 10),
              Flexible(
                child: Text(
                  l10n.agentsSessionOffer(target.name),
                  style: const TextStyle(fontSize: 13, height: 1.45),
                ),
              ),
            ],
          ),
          FilledButton.tonalIcon(
            key: const Key('agents-session-add'),
            style: FilledButton.styleFrom(
              minimumSize: const Size(0, 34),
              padding: const EdgeInsets.symmetric(horizontal: 14),
              textStyle: buttonLabel(context, 13),
            ),
            onPressed: busy ? null : () => unawaited(_add(context)),
            icon: busy
                ? const SizedBox.square(
                    dimension: 14,
                    child: CircularProgressIndicator(strokeWidth: 2),
                  )
                : const Icon(AppIcons.add, size: AppIconSize.inline),
            label: Text(l10n.agentsSessionAdd),
          ),
        ],
      ),
    );
  }
}

/// Where [c] comes from, in words; nothing for a source this build does
/// not know.
String? _source(AppLocalizations l10n, AgentComputer c) => switch (c.source) {
  AgentComputerSource.thisComputer => l10n.hostThisComputer,
  AgentComputerSource.remembered => l10n.agentsSourceRemembered,
  AgentComputerSource.added => l10n.agentsSourceAdded,
  AgentComputerSource.other => null,
};

/// The way agents have to [c], from the invitations known for it.
(String, String) _path(AppLocalizations l10n, AgentComputer c) => c.native
    ? (
        c.desktop ? l10n.agentsPathNativeFallback : l10n.agentsPathNative,
        l10n.agentsPathNativeHint,
      )
    : (l10n.agentsPathDesktop, l10n.agentsPathDesktopHint);

/// One computer: its tile, name, where it comes from and the way agents
/// have to it, whether an agent is connected, and its actions; under them
/// what its last test found.
class _ComputerRow extends StatelessWidget {
  const _ComputerRow({super.key, required this.computer, required this.store});

  final AgentComputer computer;
  final ComputerUseStore store;

  /// What it finds shows under the row, where it stays; only a test that
  /// could not be made is a toast.
  Future<void> _test(BuildContext context) async {
    final l10n = context.l10n;
    final c = computer;
    try {
      await store.check(c.id);
    } catch (error) {
      if (context.mounted) {
        showAgentFailure(context, l10n.agentsTestFailed(c.name), error);
      }
    }
  }

  Future<void> _legacy(BuildContext context) async {
    final l10n = context.l10n;
    final yes = await confirmDestructive(
      context,
      title: l10n.agentsLegacyTitle(computer.name),
      body: l10n.agentsLegacyWarning,
      action: l10n.agentsLegacyAction,
    );
    if (!yes || !context.mounted) return;
    try {
      await store.legacyVideo(computer.id);
    } catch (error) {
      if (context.mounted) {
        showAgentFailure(context, l10n.agentsTestFailed(computer.name), error);
      }
    }
  }

  Future<void> _preview(BuildContext context) async {
    final l10n = context.l10n;
    final c = computer;
    try {
      final picture = await store.preview(c.id);
      if (!context.mounted) return;
      await showAdaptivePanel<void>(
        context: context,
        maxWidth: 760,
        builder: (_) => _PreviewPanel(name: c.name, picture: picture),
      );
    } catch (error) {
      if (context.mounted) {
        showAgentFailure(context, l10n.agentsPreviewFailed(c.name), error);
      }
    }
  }

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final scheme = Theme.of(context).colorScheme;
    final c = computer;
    final here = c.source == AgentComputerSource.thisComputer;
    final (path, pathHint) = _path(l10n, c);
    final check = store.lastCheck(c.id);
    final checking = store.checking(c.id), previewing = store.previewing(c.id);
    final small = OutlinedButton.styleFrom(
      minimumSize: const Size(0, 32),
      padding: const EdgeInsets.symmetric(horizontal: 12),
      shape: RoundedRectangleBorder(
        borderRadius: BorderRadius.circular(kControlRadius),
      ),
      textStyle: buttonLabel(context, 13, weight: FontWeight.w400),
      tapTargetSize: MaterialTapTargetSize.shrinkWrap,
    );
    Widget spinnerOr(bool busy, IconData icon) => busy
        ? const SizedBox.square(
            dimension: 14,
            child: CircularProgressIndicator(strokeWidth: 2),
          )
        : Icon(icon, size: AppIconSize.inline);
    final tile = Container(
      width: 40,
      height: 40,
      decoration: BoxDecoration(
        color: here ? scheme.tertiaryContainer : cardFieldFill(scheme),
        borderRadius: BorderRadius.circular(11),
      ),
      child: Icon(
        here ? AppIcons.computer : AppIcons.remote,
        size: AppIconSize.nav,
        color: here ? signalColor(scheme) : scheme.onSurfaceVariant,
      ),
    );
    final info = Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Text(
          c.name,
          key: Key('agents-computer-${c.id}'),
          maxLines: 1,
          overflow: TextOverflow.ellipsis,
          style: const TextStyle(fontSize: 15, fontWeight: FontWeight.w600),
        ),
        const SizedBox(height: 2),
        Tooltip(
          message: pathHint,
          child: Text(
            [?_source(l10n, c), path].join(' · '),
            maxLines: 2,
            overflow: TextOverflow.ellipsis,
            style: TextStyle(fontSize: 12.5, color: quietText(scheme)),
          ),
        ),
        const SizedBox(height: 3),
        Row(
          children: [
            StatusDot(
              color: c.connected
                  ? successColor(scheme)
                  : onSurfaceMuted(scheme),
              size: 6,
            ),
            const SizedBox(width: 6),
            Flexible(
              child: Text(
                c.connected ? l10n.agentsConnected : l10n.agentsIdle,
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: TextStyle(
                  fontSize: 12.5,
                  color: scheme.onSurfaceVariant,
                ),
              ),
            ),
          ],
        ),
      ],
    );
    final actions = Wrap(
      spacing: 8,
      runSpacing: 8,
      crossAxisAlignment: WrapCrossAlignment.center,
      children: [
        OutlinedButton.icon(
          key: Key('agents-test-${c.id}'),
          style: small,
          onPressed: checking ? null : () => unawaited(_test(context)),
          icon: spinnerOr(checking, AppIcons.agentTest),
          label: Text(l10n.agentsTest),
        ),
        OutlinedButton.icon(
          key: Key('agents-preview-${c.id}'),
          style: small,
          onPressed: previewing ? null : () => unawaited(_preview(context)),
          icon: spinnerOr(previewing, AppIcons.agentPreview),
          label: Text(l10n.agentsPreview),
        ),
        FilledButton.tonalIcon(
          key: Key('agents-workbench-${c.id}'),
          style: small,
          onPressed: () => showAgentWorkbench(
            context,
            store.api,
            c,
            AppScope.of(context).store.desktop.agentExchange,
          ),
          icon: const Icon(AppIcons.workbench, size: 16),
          label: Text(l10n.workbenchTitle),
        ),
        if (c.editable) _RowMenu(computer: c, store: store),
      ],
    );
    return LayoutBuilder(
      builder: (context, box) {
        final wide = box.maxWidth >= 740;
        return Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Row(
              children: [
                tile,
                const SizedBox(width: 14),
                Expanded(child: info),
                if (wide) ...[const SizedBox(width: 12), actions],
              ],
            ),
            if (!wide)
              Padding(
                padding: const EdgeInsetsDirectional.only(start: 54, top: 10),
                child: actions,
              ),
            if (c.recovery case final recovery?) _RecoveryNote(recovery),
            if (check?.desktop.code == 'LEGACY_VIDEO')
              Align(
                alignment: AlignmentDirectional.centerStart,
                child: TextButton(
                  onPressed: checking
                      ? null
                      : () => unawaited(_legacy(context)),
                  child: Text(l10n.agentsLegacyAction),
                ),
              ),
            if (check != null)
              Padding(
                padding: const EdgeInsetsDirectional.only(start: 54, top: 10),
                child: _CheckResult(computer: c, check: check),
              ),
          ],
        );
      },
    );
  }
}

class _RecoveryNote extends StatelessWidget {
  const _RecoveryNote(this.recovery);

  final AgentRecovery recovery;

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final now = DateTime.now();
    final application = switch (recovery.application) {
      'timeout' => l10n.agentsAppTimeout,
      'unreachable' => l10n.agentsAppUnreachable,
      'available' => l10n.agentsAppAvailable,
      _ => null,
    };
    final picture = switch (recovery.picture) {
      'waiting' => l10n.agentsWaitingPicture,
      'secure_desktop' => l10n.agentsSecurePicture,
      'unavailable' => l10n.agentsNoPicture,
      'revoked' => l10n.agentsAccessRevoked,
      _ => null,
    };
    final lines = [
      ?picture,
      if (recovery.lastPicture case final observed?)
        l10n.agentsLastPicture(formatLastSeen(context, observed, now)),
      if (recovery.retry case final seconds?) l10n.agentsRetryNative(seconds),
      if (recovery.desktopIdle case final seconds?)
        l10n.agentsDesktopIdle(seconds),
      if (recovery.nativeIdle case final seconds?)
        l10n.agentsNativeIdle(seconds),
      if (application != null) ...[
        application,
        if (recovery.reportedAt case final observed?)
          formatLastSeen(context, observed, now),
      ],
    ];
    if (lines.isEmpty) return const SizedBox.shrink();
    return Padding(
      padding: const EdgeInsetsDirectional.only(start: 54, top: 6),
      child: Text(
        lines.join(' · '),
        style: TextStyle(
          fontSize: 12.5,
          height: 1.5,
          color: quietText(Theme.of(context).colorScheme),
        ),
      ),
    );
  }
}

/// Which way agents reach [c], as [check] found it.
String _checkTitle(
  AppLocalizations l10n,
  AgentComputer c,
  ComputerUseCheck check,
) => switch (check.path) {
  ComputerUsePath.native => l10n.agentsCheckNative(c.name),
  ComputerUsePath.desktop => l10n.agentsCheckDesktop(c.name),
  ComputerUsePath.none => l10n.agentsCheckNone(c.name),
};

/// What the last test of a computer found: which way works, and why the
/// other does not.
class _CheckResult extends StatelessWidget {
  const _CheckResult({required this.computer, required this.check});

  final AgentComputer computer;
  final ComputerUseCheck check;

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final scheme = Theme.of(context).colorScheme;
    final none = check.path == ComputerUsePath.none;
    final color = none ? scheme.error : successColor(scheme);
    Widget line(bool ok, String text) => Padding(
      padding: const EdgeInsets.only(top: 3),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Padding(
            padding: const EdgeInsets.only(top: 5),
            child: StatusDot(
              color: ok ? successColor(scheme) : onSurfaceMuted(scheme),
              size: 6,
            ),
          ),
          const SizedBox(width: 8),
          Expanded(
            child: Text(
              text,
              style: TextStyle(
                fontSize: 12.5,
                height: 1.45,
                color: scheme.onSurfaceVariant,
              ),
            ),
          ),
        ],
      ),
    );
    return Container(
      key: Key('agents-check-${computer.id}'),
      padding: const EdgeInsets.fromLTRB(12, 8, 12, 10),
      decoration: BoxDecoration(
        color: color.withValues(alpha: 0.09),
        borderRadius: BorderRadius.circular(kControlRadius),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          if (check.observedAt case final observed?)
            Text(
              l10n.agentsLastCheck(
                formatLastSeen(context, observed, DateTime.now()),
              ),
              style: TextStyle(fontSize: 12, color: quietText(scheme)),
            ),
          Text(
            _checkTitle(l10n, computer, check),
            style: TextStyle(
              fontSize: 12.5,
              fontWeight: FontWeight.w600,
              color: color,
            ),
          ),
          line(
            check.native.ok,
            l10n.agentsProbeNative(agentProbeResult(l10n, check.native)),
          ),
          line(
            check.desktop.ok,
            l10n.agentsProbeDesktop(agentProbeResult(l10n, check.desktop)),
          ),
        ],
      ),
    );
  }
}

/// Rename and Remove, for a computer added here.
class _RowMenu extends StatelessWidget {
  const _RowMenu({required this.computer, required this.store});

  final AgentComputer computer;
  final ComputerUseStore store;

  Future<void> _rename(BuildContext context) async {
    final l10n = context.l10n;
    final c = computer;
    final name = await askComputerName(context, c.name);
    if (name == null || name == c.name || !context.mounted) return;
    try {
      await store.rename(c.id, name);
    } catch (error) {
      if (context.mounted) {
        showAgentFailure(context, l10n.agentsRenameFailed(c.name), error);
      }
    }
  }

  Future<void> _remove(BuildContext context) async {
    final l10n = context.l10n;
    final c = computer;
    final yes = await confirmDestructive(
      context,
      title: l10n.agentsRemoveTitle(c.name),
      body: l10n.agentsRemoveBody,
      action: l10n.remoteRemoveAction,
    );
    if (!yes || !context.mounted) return;
    try {
      await store.remove(c.id);
    } catch (error) {
      if (context.mounted) {
        showAgentFailure(context, l10n.agentsRemoveFailed(c.name), error);
      }
    }
  }

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final error = Theme.of(context).colorScheme.error;
    final id = computer.id;
    return MenuAnchor(
      menuChildren: [
        MenuItemButton(
          key: Key('agents-rename-$id'),
          leadingIcon: const Icon(AppIcons.edit, size: AppIconSize.inline),
          onPressed: () => unawaited(_rename(context)),
          child: Text(l10n.remoteRename),
        ),
        MenuItemButton(
          key: Key('agents-remove-$id'),
          leadingIcon: Icon(
            AppIcons.delete,
            size: AppIconSize.inline,
            color: error,
          ),
          style: MenuItemButton.styleFrom(foregroundColor: error),
          onPressed: () => unawaited(_remove(context)),
          child: Text(l10n.agentsRemove),
        ),
      ],
      builder: (context, menu, _) => IconButton(
        key: Key('agents-more-$id'),
        tooltip: l10n.more,
        style: IconButton.styleFrom(minimumSize: const Size(32, 32)),
        onPressed: () => menu.isOpen ? menu.close() : menu.open(),
        icon: const Icon(AppIcons.more, size: AppIconSize.button),
      ),
    );
  }
}

/// A screenshot of a computer, as an agent would get it.
class _PreviewPanel extends StatelessWidget {
  const _PreviewPanel({required this.name, required this.picture});

  final String name;
  final ComputerUsePreview picture;

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final scheme = Theme.of(context).colorScheme;
    final w = picture.width, h = picture.height;
    return Padding(
      key: const Key('agents-preview-panel'),
      padding: const EdgeInsets.fromLTRB(24, 20, 24, 24),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        mainAxisSize: MainAxisSize.min,
        children: [
          PanelHeader(title: l10n.agentsPreviewTitle(name), size: 17),
          const SizedBox(height: 12),
          ClipRRect(
            borderRadius: BorderRadius.circular(kRowRadius),
            child: AspectRatio(
              aspectRatio: w > 0 && h > 0 ? w / h : 16 / 9,
              child: ColoredBox(
                color: Colors.black,
                child: Image(
                  // Decoded no larger than the panel shows it.
                  image: ResizeImage(
                    MemoryImage(picture.bytes),
                    width: 1920,
                    height: 1920,
                    policy: ResizeImagePolicy.fit,
                  ),
                  key: const Key('agents-preview-image'),
                  fit: BoxFit.contain,
                  gaplessPlayback: true,
                  errorBuilder: (context, error, stack) => Center(
                    child: Icon(
                      AppIcons.agentPreview,
                      size: AppIconSize.tile,
                      color: onSurfaceMuted(scheme),
                    ),
                  ),
                ),
              ),
            ),
          ),
          const SizedBox(height: 8),
          if (picture.observedAt case final observed?)
            Text(
              l10n.agentsLastPicture(
                formatLastSeen(context, observed, DateTime.now()),
              ),
              style: TextStyle(fontSize: 12, color: quietText(scheme)),
            ),
          Text(
            l10n.agentsPreviewMeta(
              w,
              h,
              picture.tier == ComputerUsePath.native
                  ? l10n.agentsPathNative
                  : l10n.agentsPathDesktop,
            ),
            style: TextStyle(fontSize: 12.5, color: quietText(scheme)),
          ),
        ],
      ),
    );
  }
}

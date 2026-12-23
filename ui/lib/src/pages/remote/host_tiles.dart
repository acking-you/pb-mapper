import 'dart:async';
import 'dart:io' show Platform;

import 'package:flutter/material.dart';
import 'package:pb_mapper_ui/src/common/app_toast.dart';
import 'package:pb_mapper_ui/src/common/l10n_extension.dart';
import 'package:pb_mapper_ui/src/pages/remote/agents/agent_widgets.dart';
import 'package:pb_mapper_ui/src/pages/remote/exchange_panel.dart';
import 'package:pb_mapper_ui/src/pages/remote/exchange_ssh.dart';
import 'package:pb_mapper_ui/src/pages/remote/host_parts.dart';
import 'package:pb_mapper_ui/src/pages/remote/remote_format.dart';
import 'package:pb_mapper_ui/src/shell/app_scope.dart';
import 'package:pb_mapper_ui/src/state/computer_use_store.dart';
import 'package:pb_mapper_ui/src/state/desktop_store.dart';
import 'package:pb_mapper_ui/src/theme/app_icons.dart';
import 'package:pb_mapper_ui/src/theme/app_theme.dart';
import 'package:pb_mapper_ui/src/theme/metrics.dart';
import 'package:pb_mapper_ui/src/theme/motion.dart';
import 'package:pb_mapper_ui/src/widgets/surfaces.dart';

/// Everything an invitation to this device can open, chosen in one go:
/// files and messages, the clipboard, SSH and, on a computer, agents' own
/// tools with commands and files. Control is the share's own.
Future<void> chooseEverything(BuildContext context) async {
  final l10n = context.l10n;
  final scope = AppScope.of(context);
  final phone = scope.store.desktop.hostView.value.phone;
  await scope.store.desktop.sharing.set(
    files: true,
    clipboard: true,
    ssh: true,
  );
  // A phone's agents have an invitation and a switch of their own.
  if (phone || !scope.computerUse.status.supported.host) return;
  try {
    await scope.computerUse.setHost(enabled: true, shell: true, files: true);
  } catch (error) {
    if (context.mounted) {
      showAgentFailure(context, l10n.agentsHostFailed, error);
    }
  }
}

/// How one tile stands.
enum TileState {
  /// Nobody can use it.
  off,

  /// It works.
  on,

  /// Chosen, but something is still in its way.
  waiting,
}

/// What an invitation opens on this device, a tile each: lit while it
/// works. A tile turns its own on and off; files and SSH, once on, open.
/// Under them only what is in the way, with the action that clears it.
class HostTiles extends StatefulWidget {
  const HostTiles({super.key, required this.view});

  final DesktopHostView view;

  @override
  State<HostTiles> createState() => _HostTilesState();
}

class _HostTilesState extends State<HostTiles> {
  late final AppLifecycleListener _lifecycle;
  bool _busy = false;

  @override
  void initState() {
    super.initState();
    // Back from the system's settings, where SSH is turned on.
    _lifecycle = AppLifecycleListener(onResume: _checkSsh);
    WidgetsBinding.instance.addPostFrameCallback((_) => _checkSsh());
  }

  void _checkSsh() {
    if (!mounted || widget.view.phone || widget.view.background) return;
    final exchange = AppScope.of(context).store.desktop.hostExchange;
    unawaited(exchange.checkSsh().catchError((Object _) {}));
  }

  @override
  void didUpdateWidget(HostTiles old) {
    super.didUpdateWidget(old);
    final v = widget.view;
    // Accessibility was granted from this very card: control is what for.
    if (old.view.permissions?.input == false &&
        v.permissions?.input == true &&
        v.sharing &&
        !v.controlAllowed) {
      unawaited(AppScope.of(context).store.desktop.allowControl(true));
    }
  }

  @override
  void dispose() {
    _lifecycle.dispose();
    super.dispose();
  }

  Future<void> _setAgents(bool on) async {
    final l10n = context.l10n;
    try {
      await AppScope.of(context).computerUse.setHost(enabled: on);
    } catch (error) {
      if (mounted) showAgentFailure(context, l10n.agentsHostFailed, error);
    }
  }

  Future<void> _all() async {
    final desktop = AppScope.of(context).store.desktop;
    await chooseEverything(context);
    if (!widget.view.controlAllowed) await desktop.allowControl(true);
    _checkSsh();
  }

  /// The background service's grant is revoked first: while it holds one,
  /// this app may not share, stopped or not. That changes the invitation,
  /// which the question says.
  Future<void> _shareFromApp() async {
    final l10n = context.l10n;
    final desktop = AppScope.of(context).store.desktop;
    final confirmed = desktop.hostView.value;
    final yes = await confirmDestructive(
      context,
      title: l10n.agentsShareFromAppTitle,
      body: l10n.agentsShareFromAppBody,
      action: l10n.agentsShareFromAppAction,
    );
    if (!yes || !mounted) return;
    setState(() => _busy = true);
    try {
      await chooseEverything(context);
      final done = await desktop.shareFromApp(confirmed);
      final error = desktop.hostView.value.error;
      if (!done && error != null && mounted) {
        showToast(
          context,
          l10n.agentsShareFailed,
          kind: ToastKind.error,
          description: '$error',
        );
      }
    } finally {
      if (mounted) setState(() => _busy = false);
    }
  }

  @override
  Widget build(BuildContext context) {
    final scope = AppScope.of(context);
    final desktop = scope.store.desktop;
    final exchange = desktop.hostExchange, choice = desktop.sharing;
    final agents = scope.computerUse;
    return ListenableBuilder(
      listenable: Listenable.merge([exchange, choice, agents]),
      builder: (context, _) {
        final l10n = context.l10n;
        final v = widget.view;
        final live = v.sharing && !v.held;
        final control = v.controlAllowed;
        // What the app itself serves, only while it shares with control.
        final served = live && control && !v.background;
        final files = served && choice.files;
        final host = agents.host;
        final canAgents = !v.phone && agents.status.supported.host;
        final sshWaits = files && choice.ssh && exchange.sshListening == false;
        TileState state(bool chosen, bool works) => !chosen
            ? TileState.off
            : works
            ? TileState.on
            : TileState.waiting;
        final tiles = [
          HostTile(
            key: const Key('host-tile-control'),
            icon: AppIcons.control,
            label: l10n.capControl,
            state: live && control ? TileState.on : TileState.off,
            onTap: live && (control || (v.permissions?.input ?? true))
                ? () => unawaited(desktop.allowControl(!control))
                : null,
          ),
          if (canAgents)
            HostTile(
              key: const Key('host-tile-agents'),
              icon: AppIcons.agent,
              label: l10n.capAgents,
              state: served ? state(host.enabled, host.running) : TileState.off,
              busy: agents.isBusy(ComputerUseAction.host),
              onTap: served ? () => unawaited(_setAgents(!host.enabled)) : null,
            ),
          HostTile(
            key: const Key('host-tile-files'),
            icon: AppIcons.attach,
            label: l10n.capFiles,
            state: state(files, exchange.active),
            unread: exchange.unread,
            opens: exchange.active,
            onTap: !served
                ? null
                : exchange.active
                ? () => unawaited(showExchange(context, exchange))
                : () => unawaited(choice.set(files: !choice.files)),
          ),
          HostTile(
            key: const Key('host-tile-clipboard'),
            icon: AppIcons.clipboard,
            label: l10n.capClipboard,
            state: state(files && choice.clipboard, exchange.active),
            onTap: served
                ? () => unawaited(
                    files
                        ? choice.set(clipboard: !choice.clipboard)
                        : choice.set(files: true, clipboard: true),
                  )
                : null,
          ),
          if (!v.phone)
            HostTile(
              key: const Key('host-tile-ssh'),
              icon: AppIcons.key,
              label: 'SSH',
              state: state(
                files && choice.ssh,
                exchange.active && exchange.sshListening == true,
              ),
              opens: files && choice.ssh,
              onTap: !served
                  ? null
                  : files && choice.ssh
                  ? () => unawaited(showHostSsh(context, exchange))
                  : () {
                      unawaited(choice.set(files: true, ssh: true));
                      _checkSsh();
                    },
            ),
        ];
        final all =
            control &&
            choice.files &&
            choice.clipboard &&
            (v.phone || choice.ssh) &&
            (!canAgents || host.enabled);
        return Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            HostTileRow(tiles: tiles),
            if (live && v.background) ...[
              const SizedBox(height: 10),
              HostHint(
                key: const Key('host-service-mode'),
                icon: AppIcons.info,
                quiet: true,
                text: l10n.capService,
                busy: _busy,
                action: v.otherRelay == null ? l10n.agentsShareFromApp : null,
                actionKey: const Key('host-share-from-app'),
                onPressed: () => unawaited(_shareFromApp()),
              ),
            ],
            if (served && host.enabled && host.error != null) ...[
              const SizedBox(height: 10),
              HostHint(
                key: const Key('host-agents-error'),
                icon: AppIcons.agent,
                text: agentStartError(l10n, host.error!, code: host.errorCode),
              ),
            ],
            if (files && !exchange.active && exchange.error != null) ...[
              const SizedBox(height: 10),
              HostHint(
                key: const Key('host-files-error'),
                icon: AppIcons.attach,
                text: l10n.capFilesFailed,
              ),
            ],
            if (sshWaits) ...[
              const SizedBox(height: 10),
              HostHint(
                key: const Key('host-ssh-setup'),
                icon: AppIcons.key,
                text: Platform.isWindows ? l10n.capSshWindows : l10n.capSshMac,
                busy: _busy,
                action: Platform.isWindows
                    ? l10n.capSshWindowsAction
                    : l10n.capSshMacAction,
                onPressed: () async {
                  setState(() => _busy = true);
                  await prepareSshServer(context);
                  if (!mounted) return;
                  setState(() => _busy = false);
                  _checkSsh();
                },
              ),
            ],
            if (live && !v.background && !all)
              Align(
                alignment: AlignmentDirectional.centerEnd,
                child: TextButton(
                  key: const Key('host-tiles-all'),
                  style: TextButton.styleFrom(
                    minimumSize: const Size(0, 34),
                    padding: const EdgeInsets.symmetric(horizontal: 8),
                    textStyle: buttonLabel(
                      context,
                      13,
                      weight: FontWeight.w600,
                    ),
                  ),
                  onPressed: () => unawaited(_all()),
                  child: Text(l10n.capAll),
                ),
              ),
          ],
        );
      },
    );
  }
}

/// The tiles side by side, each as wide as the next.
class HostTileRow extends StatelessWidget {
  const HostTileRow({super.key, required this.tiles});

  final List<Widget> tiles;

  @override
  Widget build(BuildContext context) => Row(
    children: [
      for (final (i, tile) in tiles.indexed) ...[
        if (i > 0) const SizedBox(width: 8),
        Expanded(child: tile),
      ],
    ],
  );
}

/// One capability: lit while it works, amber-dotted while something is in
/// its way, plain while off.
class HostTile extends StatelessWidget {
  const HostTile({
    super.key,
    required this.icon,
    required this.label,
    this.state = TileState.off,
    this.busy = false,
    this.opens = false,
    this.unread = 0,
    this.onTap,
  });

  final IconData icon;
  final String label;
  final TileState state;
  final bool busy;

  /// A tap opens it rather than turning it off.
  final bool opens;
  final int unread;

  /// Null: shown, not changed.
  final VoidCallback? onTap;

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final scheme = Theme.of(context).colorScheme;
    final lit = state == TileState.on;
    final said = switch (state) {
      TileState.on => l10n.capOn,
      TileState.off => l10n.capOff,
      TileState.waiting => l10n.capAttention,
    };
    final ink = lit
        ? signalColor(scheme)
        : state == TileState.waiting
        ? scheme.onSurface
        : quietText(scheme);
    return Semantics(
      button: true,
      toggled: opens ? null : lit,
      enabled: onTap != null,
      label: '$label, $said',
      excludeSemantics: true,
      child: AnimatedContainer(
        duration: Motion.of(context, Motion.medium),
        decoration: BoxDecoration(
          color: lit ? scheme.tertiaryContainer : cardFieldFill(scheme),
          borderRadius: BorderRadius.circular(kRowRadius),
        ),
        child: Material(
          type: MaterialType.transparency,
          child: InkWell(
            borderRadius: BorderRadius.circular(kRowRadius),
            mouseCursor: onTap == null ? SystemMouseCursors.basic : clickable,
            onTap: busy ? null : onTap,
            child: ConstrainedBox(
              constraints: const BoxConstraints(minHeight: 72),
              child: Stack(
                alignment: Alignment.center,
                children: [
                  Padding(
                    padding: const EdgeInsets.fromLTRB(4, 14, 4, 10),
                    child: Column(
                      mainAxisSize: MainAxisSize.min,
                      children: [
                        SizedBox.square(
                          dimension: 22,
                          child: busy
                              ? const Padding(
                                  padding: EdgeInsets.all(3),
                                  child: CircularProgressIndicator(
                                    strokeWidth: 2,
                                  ),
                                )
                              : Badge.count(
                                  count: unread,
                                  isLabelVisible: unread > 0,
                                  child: Icon(icon, size: 21, color: ink),
                                ),
                        ),
                        const SizedBox(height: 7),
                        // Five to a phone's width: a long word gives a
                        // little rather than losing its end.
                        FittedBox(
                          fit: BoxFit.scaleDown,
                          child: Text(
                            label,
                            maxLines: 1,
                            style: TextStyle(
                              fontSize: 12.5,
                              fontWeight: lit
                                  ? FontWeight.w600
                                  : FontWeight.w400,
                              color: ink,
                            ),
                          ),
                        ),
                      ],
                    ),
                  ),
                  if (state == TileState.waiting)
                    PositionedDirectional(
                      top: 9,
                      end: 9,
                      child: Container(
                        width: 7,
                        height: 7,
                        decoration: BoxDecoration(
                          color: cautionColor(scheme),
                          shape: BoxShape.circle,
                        ),
                      ),
                    ),
                ],
              ),
            ),
          ),
        ),
      ),
    );
  }
}

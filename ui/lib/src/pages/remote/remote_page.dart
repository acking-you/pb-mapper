import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:pb_mapper_ui/src/common/l10n_extension.dart';
import 'package:pb_mapper_ui/src/pages/remote/computer_list.dart';
import 'package:pb_mapper_ui/src/pages/remote/computer_list_compact.dart';
import 'package:pb_mapper_ui/src/pages/remote/device_orbit.dart';
import 'package:pb_mapper_ui/src/pages/remote/exchange_panel.dart';
import 'package:pb_mapper_ui/src/pages/remote/remote_format.dart';
import 'package:pb_mapper_ui/src/shell/app_scope.dart';
import 'package:pb_mapper_ui/src/shell/page_frame.dart';
import 'package:pb_mapper_ui/src/state/app_store.dart';
import 'package:pb_mapper_ui/src/state/computer_use_store.dart';
import 'package:pb_mapper_ui/src/state/desktop_store.dart';
import 'package:pb_mapper_ui/src/theme/app_icons.dart';
import 'package:pb_mapper_ui/src/theme/app_theme.dart';

/// Remote desktop: the computers this device views (Main, MobileHome).
/// What the device itself offers, sharing it and letting AI agents use it,
/// circles the orb in the title bar ([DeviceOrb]): its orbit is the first
/// level and a planet's panel the second, so the page stays the list. The
/// page itself rebuilds only for its layout, whether this device can host,
/// and whether any computer is remembered; each part listens to its own
/// sources.
class RemotePage extends StatefulWidget {
  const RemotePage({super.key});

  @override
  State<RemotePage> createState() => _RemotePageState();
}

class _RemotePageState extends State<RemotePage> {
  AppStore? _store;

  /// Read on a clock while the page is on screen.
  ComputerUseStore? _computerUse;

  /// The store polls the host for this page while it is mounted, where this
  /// device can host.
  DesktopDemandHandle? _demand;
  bool _hostUnsupported = false, _hasComputers = false;

  /// Why this computer cannot host, as Rust says it.
  String? _unsupportedReason;

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    final computerUse = AppScope.of(context).computerUse;
    if (!identical(computerUse, _computerUse)) {
      _computerUse?.unwatch();
      _computerUse = computerUse..watch();
    }
    final store = AppScope.of(context).store;
    if (identical(store, _store)) return;
    _detach();
    _store = store;
    _demand = store.desktop.demand(DesktopDemand.page);
    store.desktop.hostView.addListener(_changed);
    store.computers.addListener(_changed);
    _changed();
    // Fresh online dots (D22); the relay check is not forced.
    unawaited(store.checkRelay());
  }

  void _detach() {
    final store = _store;
    if (store == null) return;
    store.desktop.hostView.removeListener(_changed);
    store.computers.removeListener(_changed);
    _demand?.dispose();
    _demand = null;
  }

  void _changed() {
    final store = _store;
    if (store == null) return;
    final host = store.desktop.hostView.value;
    // A missing permission keeps the host card, which asks for it.
    final unsupported = host.loaded && !host.supported && !host.needsPermission;
    final any = store.computers.computers.isNotEmpty;
    final reason = host.unsupportedReason;
    if (unsupported == _hostUnsupported &&
        any == _hasComputers &&
        reason == _unsupportedReason) {
      return;
    }
    if (!mounted) return;
    setState(() {
      _hostUnsupported = unsupported;
      _hasComputers = any;
      _unsupportedReason = reason;
    });
  }

  @override
  void dispose() {
    _detach();
    _computerUse?.unwatch();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final wide = ShellLayout.wideOf(context);
    final store = AppScope.of(context).store;
    return PageFrame(
      title: wide ? l10n.navRemoteDesktop : l10n.navRemote,
      actions: [
        for (final exchange in [
          store.desktop.hostExchange,
          store.desktop.agentExchange,
        ])
          ExchangeIndicator(
            store: exchange,
            open: () => unawaited(showExchange(context, exchange)),
          ),
        if (wide && _hasComputers)
          IconButton(
            key: const Key('remote-refresh'),
            tooltip: l10n.refresh,
            onPressed: () => unawaited(store.checkRelay(force: true)),
            icon: const Icon(AppIcons.refresh),
          ),
        const SizedBox(width: 6),
        const DeviceOrb(),
      ],
      body: wide ? _wide() : _compact(),
    );
  }

  Widget _wide() => ListView(
    key: const PageStorageKey('remote-page'),
    padding: const EdgeInsets.fromLTRB(32, 4, 32, 32),
    children: [
      Center(
        child: ConstrainedBox(
          constraints: const BoxConstraints(maxWidth: 920),
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              const RemoteComputerList(emptyMinHeight: 520),
              if (_hostUnsupported) ...[
                const SizedBox(height: 14),
                _HostUnsupportedNote(_unsupportedReason),
              ],
            ],
          ),
        ),
      ),
    ],
  );

  /// The computers; a device that cannot be shared says why under them.
  Widget _compact() => ListView(
    key: const PageStorageKey('remote-page'),
    padding: const EdgeInsets.fromLTRB(16, 4, 16, 24),
    children: [
      const CompactComputerList(),
      if (_hostUnsupported) ...[
        const SizedBox(height: 12),
        _HostUnsupportedNote(_unsupportedReason),
      ],
    ],
  );
}

/// Why there is no host card, as Rust says it ([reason]): Windows shares
/// only where Media Foundation is installed and a display is there, macOS
/// from 12.3, Android from 11; an iPhone or iPad views and controls but is
/// not controlled, and Linux cannot share yet.
class _HostUnsupportedNote extends StatelessWidget {
  const _HostUnsupportedNote(this.reason);

  /// `platform`, `media_foundation_missing`, `no_display` or
  /// `permission_missing`.
  final String? reason;

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final scheme = Theme.of(context).colorScheme;
    final platform = defaultTargetPlatform;
    final phone =
        platform == TargetPlatform.android || platform == TargetPlatform.iOS;
    final note = hostUnsupportedText(l10n, reason, platform: platform);
    final style = TextStyle(fontSize: 12.5, color: quietText(scheme));
    return Padding(
      padding: const EdgeInsets.symmetric(horizontal: 4),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          if (phone) ...[
            Icon(
              AppIcons.phone,
              size: AppIconSize.inline,
              color: quietText(scheme),
            ),
            const SizedBox(width: 8),
          ],
          Expanded(
            child: Text(note, key: const Key('remote-host-note'), style: style),
          ),
        ],
      ),
    );
  }
}

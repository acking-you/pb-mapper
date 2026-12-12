import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:pb_mapper_ui/src/common/app_toast.dart';
import 'package:pb_mapper_ui/src/common/l10n_extension.dart';
import 'package:pb_mapper_ui/src/common/setup_string.dart';
import 'package:pb_mapper_ui/src/ffi/pb_mapper_api.dart';
import 'package:pb_mapper_ui/src/shell/app_prefs.dart';
import 'package:pb_mapper_ui/src/shell/app_scope.dart';
import 'package:pb_mapper_ui/src/shell/page_frame.dart';
import 'package:pb_mapper_ui/src/shell/window_chrome.dart';
import 'package:pb_mapper_ui/src/state/app_store.dart';
import 'package:pb_mapper_ui/src/state/tunnel.dart';
import 'package:pb_mapper_ui/src/theme/app_icons.dart';
import 'package:pb_mapper_ui/src/theme/app_theme.dart';
import 'package:pb_mapper_ui/src/theme/fonts.dart';
import 'package:pb_mapper_ui/src/theme/glass.dart';
import 'package:pb_mapper_ui/src/theme/motion.dart';
import 'package:pb_mapper_ui/src/updates/update_controller.dart';
import 'package:pb_mapper_ui/src/updates/update_dialog.dart';
import 'package:pb_mapper_ui/src/updates/update_proxy_dialog.dart';
import 'package:pb_mapper_ui/src/widgets/brand_mark.dart';
import 'package:pb_mapper_ui/src/widgets/carrier.dart';
import 'package:pb_mapper_ui/src/widgets/status.dart';
import 'package:pb_mapper_ui/src/widgets/surfaces.dart';
import 'package:package_info_plus/package_info_plus.dart';
import 'package:url_launcher/url_launcher.dart';

const String kRepositoryUrl = 'https://github.com/acking-you/pb-mapper';

class SettingsPage extends StatelessWidget {
  const SettingsPage({super.key});

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final scope = AppScope.of(context);
    return PageFrame(
      title: l10n.navSettings,
      body: Align(
        alignment: Alignment.topCenter,
        child: ConstrainedBox(
          constraints: const BoxConstraints(maxWidth: 720),
          child: ListView(
            key: const Key('settings-list'),
            padding: const EdgeInsets.fromLTRB(18, 4, 18, 28),
            children: [
              RelayCard(store: scope.store),
              const SizedBox(height: 16),
              _DirectCard(store: scope.store),
              const SizedBox(height: 16),
              if (isFramelessDesktop) ...[
                _PowerCard(store: scope.store),
                const SizedBox(height: 16),
              ],
              _AppearanceCard(prefs: scope.prefs),
              // A compact window's bar has no Logs: it lives here.
              if (!ShellLayout.wideOf(context)) ...[
                const SizedBox(height: 16),
                const _LogsRow(),
              ],
              const SizedBox(height: 16),
              _AboutCard(updates: scope.updates, prefs: scope.prefs),
            ],
          ),
        ),
      ),
    );
  }
}

/// Where the relay is and how this computer proves itself to it. Shared by
/// Settings and first-run setup.
class RelayCard extends StatefulWidget {
  const RelayCard({super.key, required this.store});

  final AppStore store;

  @override
  State<RelayCard> createState() => _RelayCardState();
}

class _RelayCardState extends State<RelayCard> {
  final TextEditingController _address = TextEditingController();
  final TextEditingController _credential = TextEditingController();
  bool _keepAlive = true;
  RelayTransport _transport = RelayTransport.tcp;
  bool _showCredential = false;
  bool _busy = false;
  bool _testing = false;
  String? _addressError;
  String? _credentialError;

  /// The config the fields were last filled from. A change made elsewhere (a
  /// terminal, another window) refills them unless the user is mid-edit.
  ConfigStatus? _seed;
  bool _edited = false;

  AppStore get _store => widget.store;

  @override
  void initState() {
    super.initState();
    _store.addListener(_reseed);
    _reseed();
  }

  @override
  void dispose() {
    _store.removeListener(_reseed);
    _address.dispose();
    _credential.dispose();
    super.dispose();
  }

  void _reseed() {
    final config = _store.config;
    if (identical(config, _seed) || _edited) return;
    _seed = config;
    _address.text = config.serverAddress;
    _credential.text = config.msgHeaderKey;
    void seed() {
      _keepAlive = config.keepAliveEnabled;
      _transport = config.relayTransport;
    }

    if (mounted) {
      setState(seed);
    } else {
      seed();
    }
  }

  bool _validate() {
    final l10n = context.l10n;
    setState(() {
      _addressError = looksLikeHostPort(_address.text)
          ? null
          : l10n.errorAddress;
      _credentialError = looksLikeCredential(_credential.text)
          ? null
          : l10n.errorCredential;
    });
    return _addressError == null && _credentialError == null;
  }

  Future<void> _save() async {
    if (_busy || !_validate()) return;
    final l10n = context.l10n;
    setState(() => _busy = true);
    final from = _store.config.relayTransport;
    final result = await _store.saveRelay(
      address: _address.text,
      credential: _credential.text,
      keepAlive: _keepAlive,
      relayTransport: _transport,
    );
    if (!mounted) return;
    setState(() {
      _busy = false;
      _edited = false;
    });
    _reseed();
    if (!result.success) {
      showToast(context, result.message, kind: ToastKind.error);
    } else if (_store.relayState == RelayState.online) {
      showToast(
        context,
        l10n.relaySaved,
        kind: ToastKind.success,
        description: _answered(),
      );
    } else {
      showToast(
        context,
        l10n.relaySavedOffline,
        kind: ToastKind.warning,
        description: l10n.relayTestFailed(
          _store.relay?.error ?? l10n.relayNoReason,
        ),
      );
    }
    // Tunnels keep the carrier they started with: offered only once the
    // relay has answered over the new one.
    final move = CarrierMove.fromMap(result.data['move']);
    if (result.success &&
        !move.isEmpty &&
        _store.relayState == RelayState.online) {
      await offerCarrierMove(
        context,
        _store,
        move,
        from: from,
        to: _store.config.relayTransport,
      );
    }
  }

  String _answered() => context.l10n.relayTestOk(
    _store.relay?.latencyMs ?? 0,
    _store.relayServices.length,
  );

  /// Ask the relay now, and say what it answered. Unsaved changes are saved
  /// first: testing the old values while new ones sit in the fields would
  /// answer a question nobody asked.
  Future<void> _test() async {
    if (_edited) return _save();
    final l10n = context.l10n;
    setState(() => _testing = true);
    await _store.checkRelay(force: true);
    if (!mounted) return;
    setState(() => _testing = false);
    if (_store.relayState == RelayState.online) {
      showToast(context, _answered(), kind: ToastKind.success);
    } else {
      showToast(
        context,
        l10n.relayTestFailed(_store.relay?.error ?? l10n.relayNoReason),
        kind: ToastKind.error,
      );
    }
  }

  Future<void> _copySetup() async {
    final payload = encodeSetupString(
      SetupPayload(
        address: _address.text,
        credential: _credential.text,
        keepAlive: _keepAlive,
        relayTransport: _transport,
      ),
    );
    await Clipboard.setData(ClipboardData(text: payload));
    if (!mounted) return;
    showToast(context, context.l10n.setupStringCopied, kind: ToastKind.success);
  }

  Future<void> _pasteSetup() async {
    final l10n = context.l10n;
    final raw = await _askForSetupString();
    if (raw == null || !mounted) return;
    try {
      final setup = decodeSetupString(raw);
      final address = setup.address;
      final credential = setup.credential;
      final keepAlive = setup.keepAlive;
      if (!looksLikeHostPort(address)) {
        throw FormatException(l10n.errorAddress);
      }
      if (!looksLikeCredential(credential)) {
        throw FormatException(l10n.errorCredential);
      }
      setState(() {
        _address.text = address;
        _credential.text = credential;
        _keepAlive = keepAlive;
        _transport = setup.relayTransport;
        _edited = true;
      });
      await _save();
    } catch (e) {
      if (!mounted) return;
      final message = e is FormatException ? e.message : '$e';
      showToast(
        context,
        l10n.setupStringInvalid(message),
        kind: ToastKind.error,
      );
    }
  }

  Future<String?> _askForSetupString() => showDialog<String>(
    context: context,
    builder: (_) => const _SetupStringDialog(),
  );

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final theme = Theme.of(context);
    final scheme = theme.colorScheme;
    return GroupCard(
      title: l10n.settingsRelay,
      icon: AppIcons.relay,
      trailing: ListenableBuilder(
        listenable: _store,
        builder: (context, _) => RelayChip(state: _store.relayState),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Text(
            l10n.settingsRelayBody,
            style: theme.textTheme.bodySmall?.copyWith(
              color: scheme.onSurfaceVariant,
              fontSize: 13,
            ),
          ),
          const SizedBox(height: 14),
          TextField(
            key: const Key('settings-address'),
            controller: _address,
            autocorrect: false,
            style: mono(fontSize: 13.5),
            onChanged: (_) => _edited = true,
            onSubmitted: (_) => _save(),
            decoration: InputDecoration(
              labelText: l10n.relayAddress,
              hintText: 'example.com:7666',
              helperText: l10n.relayAddressHelp,
              errorText: _addressError,
              prefixIcon: const Icon(AppIcons.relay, size: 18),
            ),
          ),
          const SizedBox(height: 12),
          TextField(
            key: const Key('settings-credential'),
            controller: _credential,
            autocorrect: false,
            enableSuggestions: false,
            obscureText: !_showCredential,
            style: mono(fontSize: 13.5),
            onChanged: (_) => _edited = true,
            onSubmitted: (_) => _save(),
            decoration: InputDecoration(
              labelText: l10n.credential,
              helperText: l10n.credentialHelp,
              errorText: _credentialError,
              prefixIcon: const Icon(AppIcons.key, size: 18),
              suffixIcon: IconButton(
                tooltip: _showCredential ? l10n.hideSecret : l10n.showSecret,
                onPressed: () =>
                    setState(() => _showCredential = !_showCredential),
                icon: Icon(
                  _showCredential ? AppIcons.hide : AppIcons.show,
                  size: AppIconSize.button,
                ),
              ),
            ),
          ),
          const SizedBox(height: 14),
          _CarrierChoice(
            store: _store,
            value: _transport,
            // The hint speaks for the relay last asked, so only while the
            // address field still names it.
            sameRelay: () => _address.text.trim() == _store.relayAddress,
            onChanged: (value) => setState(() {
              _transport = value;
              _edited = true;
            }),
          ),
          const SizedBox(height: 4),
          SwitchListTile(
            key: const Key('settings-keepalive'),
            contentPadding: const EdgeInsets.symmetric(horizontal: 4),
            title: Text(l10n.keepAliveDefault),
            subtitle: Text(l10n.keepAliveHelp),
            value: _keepAlive,
            onChanged: (v) => setState(() {
              _keepAlive = v;
              _edited = true;
            }),
          ),
          const SizedBox(height: 10),
          Wrap(
            spacing: 8,
            runSpacing: 8,
            crossAxisAlignment: WrapCrossAlignment.center,
            children: [
              FilledButton(
                key: const Key('settings-save'),
                onPressed: _busy ? null : _save,
                child: _busy
                    ? const SizedBox.square(
                        dimension: 18,
                        child: CircularProgressIndicator(strokeWidth: 2),
                      )
                    : Text(l10n.save),
              ),
              OutlinedButton(
                key: const Key('settings-test'),
                onPressed: _testing || !_store.hasRelay ? null : _test,
                child: _testing
                    ? const SizedBox.square(
                        dimension: 16,
                        child: CircularProgressIndicator(strokeWidth: 2),
                      )
                    : Text(l10n.testRelay),
              ),
              TextButton.icon(
                key: const Key('settings-copy-setup'),
                onPressed: _copySetup,
                icon: const Icon(AppIcons.export, size: 16),
                label: Text(l10n.copySetup),
              ),
              TextButton.icon(
                key: const Key('settings-paste-setup'),
                onPressed: _pasteSetup,
                icon: const Icon(AppIcons.import, size: 16),
                label: Text(l10n.pasteSetup),
              ),
            ],
          ),
        ],
      ),
    );
  }
}

/// How this computer reaches the relay, and under it, in words, what the
/// relay last said it offers: a dot only when it offers QUIC, the caution
/// colour only when QUIC is chosen and it does not.
class _CarrierChoice extends StatelessWidget {
  const _CarrierChoice({
    required this.store,
    required this.value,
    required this.sameRelay,
    required this.onChanged,
  });

  final AppStore store;
  final RelayTransport value;

  /// Whether the fields still name the relay [store] last asked.
  final bool Function() sameRelay;
  final ValueChanged<RelayTransport> onChanged;

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        _ChoiceRow(
          label: l10n.relayCarrier,
          child: GlassSegmented<RelayTransport>(
            key: const Key('settings-carrier'),
            expand: false,
            selected: value,
            onChanged: onChanged,
            segments: [
              for (final carrier in RelayTransport.values)
                GlassSegment(
                  key: Key('settings-carrier-${carrier.name}'),
                  value: carrier,
                  label: carrier.label,
                  icon: carrierIcon(carrier),
                ),
            ],
          ),
        ),
        const SizedBox(height: 6),
        ListenableBuilder(listenable: store, builder: _hint),
      ],
    );
  }

  Widget _hint(BuildContext context, Widget? _) {
    final l10n = context.l10n;
    final theme = Theme.of(context);
    final scheme = theme.colorScheme;
    final known = store.relayQuicKnown && sameRelay();
    final (Color? dot, String text, bool caution) = switch ((
      known,
      store.relayQuicPort,
      value,
    )) {
      (true, final int port, _) => (
        successColor(scheme),
        l10n.relayOffersQuic(port),
        false,
      ),
      (true, null, RelayTransport.quic) => (
        cautionColor(scheme),
        l10n.relayNoQuic,
        true,
      ),
      (true, null, RelayTransport.tcp) => (null, l10n.relayTcpOnly, false),
      _ => (null, l10n.relayCarrierHelp, false),
    };
    return AnimatedSwitcher(
      duration: Motion.of(context, const Duration(milliseconds: 220)),
      child: Row(
        key: ValueKey(text),
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          if (dot != null)
            Padding(
              padding: const EdgeInsetsDirectional.only(top: 5, end: 8),
              child: StatusDot(color: dot, size: 7),
            ),
          Expanded(
            child: Text(
              text,
              key: const Key('settings-carrier-hint'),
              style: theme.textTheme.bodySmall?.copyWith(
                color: caution ? dot : scheme.onSurfaceVariant,
                fontSize: 12.5,
              ),
            ),
          ),
        ],
      ),
    );
  }
}

/// Asks for a setup string. Owns its controller, so the field keeps it for
/// as long as the dialog is on screen — including its closing animation,
/// which outlives the future the caller awaits.
class _SetupStringDialog extends StatefulWidget {
  const _SetupStringDialog();

  @override
  State<_SetupStringDialog> createState() => _SetupStringDialogState();
}

class _SetupStringDialogState extends State<_SetupStringDialog> {
  final TextEditingController _text = TextEditingController();

  @override
  void dispose() {
    _text.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    return AlertDialog(
      title: Text(l10n.pasteSetup),
      content: SizedBox(
        width: 480,
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Text(l10n.pasteSetupHint),
            const SizedBox(height: 12),
            TextField(
              key: const Key('setup-string'),
              controller: _text,
              autofocus: true,
              maxLines: 4,
              style: mono(fontSize: 12.5),
            ),
          ],
        ),
      ),
      actions: [
        TextButton(
          onPressed: () => Navigator.of(context).pop(),
          child: Text(l10n.cancel),
        ),
        FilledButton(
          key: const Key('setup-string-apply'),
          onPressed: () => Navigator.of(context).pop(_text.text.trim()),
          child: Text(l10n.apply),
        ),
      ],
    );
  }
}

/// How this computer tries the paths to another: a property of this
/// computer, not of the relay, so it is saved at once and the relay is asked
/// nothing. Tunnels and the remote desktop take it as they start; the
/// running tunnels Rust names as reached by it are offered a restart.
class _DirectCard extends StatefulWidget {
  const _DirectCard({required this.store});

  final AppStore store;

  @override
  State<_DirectCard> createState() => _DirectCardState();
}

class _DirectCardState extends State<_DirectCard> {
  /// What is being saved, shown until the save and the restart it offers
  /// are done: the card takes one change at a time.
  ({bool lanFirst, LanTransport lanTransport})? _saving;

  AppStore get _store => widget.store;

  Future<void> _set(bool on) => _change((
    lanFirst: on,
    lanTransport: _store.config.lanTransport,
  ), () => _store.setLanFirst(on));

  Future<void> _setTransport(LanTransport transport) => _change((
    lanFirst: _store.config.lanFirst,
    lanTransport: transport,
  ), () => _store.setLanTransport(transport));

  Future<void> _change(
    ({bool lanFirst, LanTransport lanTransport}) shown,
    Future<OperationResult> Function() save,
  ) async {
    if (_saving != null) return;
    setState(() => _saving = shown);
    await _save(save);
    if (mounted) setState(() => _saving = null);
  }

  /// Save with [save], then offer to start again the tunnels its answer
  /// names as reached by either setting.
  Future<void> _save(Future<OperationResult> Function() save) async {
    final result = await save();
    // What the save wrote: the store read it back before answering, and
    // starts no other write until then. One queued behind a relay change
    // writes that relay, not the one there when it was asked for.
    final relay = _store.config.serverAddress;
    final credential = _store.config.msgHeaderKey;
    if (!mounted) return;
    if (!result.success) {
      showToast(context, result.message, kind: ToastKind.error);
      return;
    }
    // Only the tunnels on the relay and credential just saved: a start
    // takes those, so one still on an earlier relay or credential would be
    // moved onto them, away from whoever reaches it there.
    final reached = CarrierMove.fromMap(
      result.data['lanFirst'],
    ).union(CarrierMove.fromMap(result.data['lanTransport']));
    if (reached.isEmpty) return;
    await _offerRestart(reached, relay: relay, credential: credential);
  }

  Future<void> _offerRestart(
    CarrierMove reached, {
    required String relay,
    required String credential,
  }) async {
    final l10n = context.l10n;
    final here = Navigator.of(context).context;
    final now = await showDialog<bool>(
      context: here,
      builder: (c) => AlertDialog(
        key: const Key('lan-first-restart'),
        icon: const Icon(AppIcons.refresh),
        title: Text(l10n.lanFirstRestartTitle),
        content: SizedBox(
          width: 420,
          child: Text(l10n.lanFirstRestartBody(reached.length)),
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.of(c).pop(false),
            child: Text(l10n.later),
          ),
          FilledButton(
            key: const Key('lan-first-restart-now'),
            onPressed: () => Navigator.of(c).pop(true),
            child: Text(l10n.lanFirstRestartNow),
          ),
        ],
      ),
    );
    if (now != true || !here.mounted) return;
    final failed = await _store.restart(
      shares: reached.shares,
      connections: reached.connections,
      relay: relay,
      credential: credential,
    );
    if (!here.mounted) return;
    if (failed.isEmpty) {
      showToast(
        here,
        l10n.lanFirstRestarted(reached.length),
        kind: ToastKind.success,
      );
    } else {
      showToast(
        here,
        l10n.tunnelsRestartFailed(failed.join(', ')),
        kind: ToastKind.warning,
      );
    }
  }

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final theme = Theme.of(context);
    return GroupCard(
      title: l10n.settingsDirect,
      icon: AppIcons.direct,
      child: ListenableBuilder(
        listenable: _store,
        builder: (context, _) => Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            SwitchListTile(
              key: const Key('settings-lan-first'),
              contentPadding: const EdgeInsets.symmetric(horizontal: 4),
              title: Text(l10n.lanFirst),
              subtitle: Text(l10n.lanFirstHelp),
              value: _saving?.lanFirst ?? _store.config.lanFirst,
              onChanged: _saving == null ? _set : null,
            ),
            const SizedBox(height: 10),
            Padding(
              padding: const EdgeInsets.symmetric(horizontal: 4),
              child: _ChoiceRow(
                label: l10n.lanTransport,
                child: GlassSegmented<LanTransport>(
                  key: const Key('settings-lan-transport'),
                  expand: false,
                  selected: _saving?.lanTransport ?? _store.config.lanTransport,
                  onChanged: _setTransport,
                  segments: [
                    for (final transport in LanTransport.values)
                      GlassSegment(
                        key: Key('settings-lan-transport-${transport.name}'),
                        value: transport,
                        label: transport.label,
                        enabled: _saving == null,
                      ),
                  ],
                ),
              ),
            ),
            const SizedBox(height: 6),
            Padding(
              padding: const EdgeInsets.symmetric(horizontal: 4),
              child: Text(
                l10n.lanTransportHelp,
                style: theme.textTheme.bodySmall?.copyWith(
                  color: theme.colorScheme.onSurfaceVariant,
                  fontSize: 12.5,
                ),
              ),
            ),
          ],
        ),
      ),
    );
  }
}

class _PowerCard extends StatefulWidget {
  const _PowerCard({required this.store});
  final AppStore store;

  @override
  State<_PowerCard> createState() => _PowerCardState();
}

class _PowerCardState extends State<_PowerCard> {
  bool _saving = false;

  Future<void> _save(bool enabled) async {
    setState(() => _saving = true);
    try {
      final result = await widget.store.setKeepAwake(enabled);
      if (!result.success && mounted) {
        showToast(context, result.message, kind: ToastKind.error);
      }
    } finally {
      if (mounted) setState(() => _saving = false);
    }
  }

  @override
  Widget build(BuildContext context) => GroupCard(
    title: context.l10n.powerSettings,
    icon: AppIcons.computer,
    child: ListenableBuilder(
      listenable: widget.store,
      builder: (context, _) {
        final config = widget.store.config;
        return Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            SwitchListTile(
              key: const Key('settings-keep-awake'),
              contentPadding: const EdgeInsets.symmetric(horizontal: 4),
              title: Text(context.l10n.keepComputerAwake),
              subtitle: Text(context.l10n.keepComputerAwakeHelp),
              value: config.keepAwake,
              onChanged: _saving ? null : _save,
            ),
            if (config.keepAwakeError case final error?) ...[
              Text(
                error,
                style: TextStyle(color: Theme.of(context).colorScheme.error),
              ),
              TextButton(
                onPressed: _saving ? null : () => _save(config.keepAwake),
                child: Text(context.l10n.retry),
              ),
            ],
          ],
        );
      },
    ),
  );
}

class _AppearanceCard extends StatelessWidget {
  const _AppearanceCard({required this.prefs});

  final AppPrefs prefs;

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    return GroupCard(
      title: l10n.settingsAppearance,
      icon: AppIcons.themeSystem,
      child: ListenableBuilder(
        listenable: prefs,
        builder: (context, _) => Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            _ChoiceRow(
              label: l10n.theme,
              child: GlassSegmented<ThemeMode>(
                key: const Key('settings-theme'),
                expand: false,
                selected: prefs.themeMode,
                onChanged: prefs.setThemeMode,
                segments: [
                  GlassSegment(
                    value: ThemeMode.system,
                    label: l10n.themeSystem,
                    icon: AppIcons.themeSystem,
                  ),
                  GlassSegment(
                    value: ThemeMode.light,
                    label: l10n.themeLight,
                    icon: AppIcons.themeLight,
                  ),
                  GlassSegment(
                    key: const Key('settings-theme-dark'),
                    value: ThemeMode.dark,
                    label: l10n.themeDark,
                    icon: AppIcons.themeDark,
                  ),
                ],
              ),
            ),
            const SizedBox(height: 14),
            _ChoiceRow(
              label: l10n.language,
              child: GlassSegmented<String?>(
                key: const Key('settings-language'),
                expand: false,
                selected: prefs.locale?.languageCode,
                onChanged: (code) =>
                    prefs.setLocale(code == null ? null : Locale(code)),
                segments: [
                  GlassSegment(value: null, label: l10n.languageSystem),
                  const GlassSegment(value: 'en', label: 'English'),
                  const GlassSegment(
                    key: Key('settings-language-zh'),
                    value: 'zh',
                    label: '中文',
                  ),
                ],
              ),
            ),
          ],
        ),
      ),
    );
  }
}

/// The way to Logs on a compact window.
class _LogsRow extends StatelessWidget {
  const _LogsRow();

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final theme = Theme.of(context);
    final muted = theme.colorScheme.onSurfaceVariant;
    return GroupCard(
      padding: EdgeInsets.zero,
      child: InkWell(
        key: const Key('settings-logs'),
        onTap: () => AppScope.of(context).go(AppPage.logs),
        child: Padding(
          padding: const EdgeInsets.fromLTRB(18, 14, 14, 14),
          child: Row(
            children: [
              Icon(AppIcons.logs, size: AppIconSize.button, color: muted),
              const SizedBox(width: 10),
              Expanded(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Text(l10n.navLogs, style: theme.textTheme.titleMedium),
                    const SizedBox(height: 2),
                    Text(
                      l10n.settingsLogsHint,
                      style: theme.textTheme.bodySmall?.copyWith(color: muted),
                    ),
                  ],
                ),
              ),
              const SizedBox(width: 8),
              Icon(
                AppIcons.chevronRight,
                size: AppIconSize.inline,
                color: muted,
              ),
            ],
          ),
        ),
      ),
    );
  }
}

/// A label with its control at the end, or beneath it when the row is too
/// narrow for both.
class _ChoiceRow extends StatelessWidget {
  const _ChoiceRow({required this.label, required this.child});

  final String label;
  final Widget child;

  @override
  Widget build(BuildContext context) {
    final text = Text(label, style: Theme.of(context).textTheme.bodyMedium);
    return LayoutBuilder(
      builder: (context, box) => box.maxWidth >= 480
          ? Row(
              children: [
                Expanded(child: text),
                child,
              ],
            )
          : Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                text,
                const SizedBox(height: 8),
                SingleChildScrollView(
                  scrollDirection: Axis.horizontal,
                  child: child,
                ),
              ],
            ),
    );
  }
}

/// What this is, which version, and the way to the next one.
class _AboutCard extends StatefulWidget {
  const _AboutCard({required this.updates, required this.prefs});

  final UpdateController updates;
  final AppPrefs prefs;

  @override
  State<_AboutCard> createState() => _AboutCardState();
}

class _AboutCardState extends State<_AboutCard> {
  String? _version;

  @override
  void initState() {
    super.initState();
    PackageInfo.fromPlatform()
        .then((info) {
          if (mounted) setState(() => _version = info.version);
        })
        .catchError((_) {});
  }

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final theme = Theme.of(context);
    final muted = theme.textTheme.bodySmall?.copyWith(
      color: theme.colorScheme.onSurfaceVariant,
    );
    final updates = widget.updates;
    final prefs = widget.prefs;
    final star = OutlinedButton.icon(
      onPressed: () => launchUrl(
        Uri.parse(kRepositoryUrl),
        mode: LaunchMode.externalApplication,
      ),
      icon: const Icon(AppIcons.star, size: 16),
      label: Text(l10n.starOnGitHub),
    );
    return GroupCard(
      child: LayoutBuilder(
        builder: (context, box) {
          // On a phone the Star button does not fit beside the name; it
          // joins the buttons below instead.
          final narrow = box.maxWidth < 440;
          return Column(
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Row(
                children: [
                  const BrandMark(size: 44),
                  const SizedBox(width: 14),
                  Expanded(
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        Text(l10n.appTitle, style: theme.textTheme.titleMedium),
                        const SizedBox(height: 2),
                        Text(l10n.aboutBody, style: muted),
                        if (_version case final version?) ...[
                          const SizedBox(height: 2),
                          Text(
                            l10n.versionLabel(version),
                            key: const Key('settings-version'),
                            style: muted,
                          ),
                        ],
                      ],
                    ),
                  ),
                  if (!narrow) ...[const SizedBox(width: 10), star],
                ],
              ),
              if (updatesSupported) ...[
                const SizedBox(height: 14),
                ListenableBuilder(
                  listenable: Listenable.merge([updates, prefs]),
                  builder: (context, _) {
                    final release = updates.published;
                    final offer = updates.newer && release != null;
                    return Column(
                      crossAxisAlignment: CrossAxisAlignment.stretch,
                      children: [
                        Wrap(
                          spacing: 8,
                          runSpacing: 8,
                          children: [
                            if (offer)
                              FilledButton.tonalIcon(
                                key: const Key('settings-update'),
                                onPressed: () =>
                                    showUpdateDialog(context, updates),
                                icon: const Icon(AppIcons.update, size: 16),
                                label: Text(
                                  l10n.updateTo('${release.version}'),
                                ),
                              )
                            else
                              OutlinedButton.icon(
                                key: const Key('settings-check-updates'),
                                onPressed: updates.busy
                                    ? null
                                    : () => showUpdateDialog(context, updates),
                                icon: const Icon(AppIcons.update, size: 16),
                                label: Text(l10n.checkForUpdates),
                              ),
                            if (narrow) star,
                          ],
                        ),
                        const SizedBox(height: 4),
                        SwitchListTile(
                          key: const Key('settings-auto-update'),
                          contentPadding: const EdgeInsets.symmetric(
                            horizontal: 4,
                          ),
                          title: Text(l10n.autoCheckUpdates),
                          subtitle: Text(l10n.autoCheckUpdatesHelp),
                          value: prefs.autoCheckUpdates,
                          onChanged: prefs.setAutoCheckUpdates,
                        ),
                        UpdateProxyTile(prefs: prefs),
                      ],
                    );
                  },
                ),
              ] else if (narrow) ...[
                const SizedBox(height: 14),
                Align(alignment: AlignmentDirectional.centerStart, child: star),
              ],
            ],
          );
        },
      ),
    );
  }
}

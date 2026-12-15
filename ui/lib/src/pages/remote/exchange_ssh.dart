import 'dart:async';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../../common/l10n_extension.dart';
import '../../ffi/openssh.dart';
import '../../state/exchange_store.dart';
import '../../theme/app_icons.dart';
import '../../theme/fonts.dart';

class HostSshSetup extends StatefulWidget {
  const HostSshSetup({super.key, required this.store});

  final ExchangeStore store;

  @override
  State<HostSshSetup> createState() => _HostSshSetupState();
}

class _HostSshSetupState extends State<HostSshSetup> {
  late final AppLifecycleListener _lifecycle;
  List<String> _accounts = const [];
  bool? _listening;
  bool _working = false;
  bool _failed = false;

  @override
  void initState() {
    super.initState();
    _lifecycle = AppLifecycleListener(onResume: _check);
    unawaited(_check());
  }

  @override
  void dispose() {
    _lifecycle.dispose();
    super.dispose();
  }

  Future<void> _check({String? login}) async {
    if (_working || !mounted) return;
    // Before sharing starts, changing the suggestion is purely local. A
    // click on Enable must see the new value even during a slow OS probe.
    if (login != null && !widget.store.active) {
      setState(() => widget.store.sshLogin = login);
      return;
    }
    setState(() {
      _working = true;
      _failed = false;
    });
    try {
      final store = widget.store;
      final session = store.session;
      final (accounts, status) = await (
        OpenSsh.accounts(),
        store.checkSsh(login: login),
      ).wait;
      if (!mounted || status == null || store.session != session) return;
      if (!store.active) {
        store.sshLogin ??= accounts.firstOrNull;
      }
      _accounts = accounts;
      _listening = status['listening'] == true;
    } catch (_) {
      _failed = true;
    } finally {
      if (mounted) setState(() => _working = false);
    }
  }

  Future<void> _open(Future<bool> Function() action) async {
    setState(() {
      _working = true;
      _failed = false;
    });
    try {
      _failed = !await action();
    } catch (_) {
      _failed = true;
    } finally {
      if (mounted) setState(() => _working = false);
    }
    if (mounted && !_failed) await _check();
  }

  Future<void> _prepare() async {
    if (Platform.isWindows) {
      final l = context.l10n;
      final approved = await showDialog<bool>(
        context: context,
        builder: (context) => AlertDialog(
          title: Text(l.sshWindowsInstall),
          content: Text(l.sshWindowsConfirm),
          actions: [
            TextButton(
              onPressed: () => Navigator.pop(context, false),
              child: Text(l.cancel),
            ),
            FilledButton(
              onPressed: () => Navigator.pop(context, true),
              child: Text(l.sshWindowsInstall),
            ),
          ],
        ),
      );
      if (!mounted || approved != true) return;
    }
    await _open(OpenSsh.prepareServer);
  }

  @override
  Widget build(BuildContext context) {
    final l = context.l10n;
    final store = widget.store;
    final login = store.sshLogin ?? '';
    final options = <String>{'', login, ..._accounts};
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      mainAxisSize: MainAxisSize.min,
      children: [
        _Status(
          listening: _listening,
          working: _working,
          onRefresh: _check,
          help: l.sshHostStopped,
        ),
        if (_failed)
          Text(
            l.sshSetupError,
            style: TextStyle(color: Theme.of(context).colorScheme.error),
          ),
        if (_listening == false ||
            (Platform.isMacOS && _listening == true)) ...[
          Text(
            Platform.isMacOS
                ? (_listening == true ? l.sshMacAccess : l.sshMacSetup)
                : l.sshWindowsSetup,
          ),
          Align(
            alignment: AlignmentDirectional.centerStart,
            child: TextButton.icon(
              onPressed: _working || !OpenSsh.hostSupported ? null : _prepare,
              icon: const Icon(AppIcons.settings, size: 16),
              label: Text(
                Platform.isMacOS ? l.sshMacOpen : l.sshWindowsInstall,
              ),
            ),
          ),
        ],
        const SizedBox(height: 8),
        InputDecorator(
          decoration: InputDecoration(
            labelText: l.sshSuggestedLogin,
            border: const OutlineInputBorder(),
            isDense: true,
          ),
          child: DropdownButtonHideUnderline(
            child: DropdownButton<String>(
              icon: const Icon(AppIcons.chevronDown, size: 18),
              isDense: true,
              isExpanded: true,
              value: login,
              items: [
                for (final value in options)
                  DropdownMenuItem(
                    value: value,
                    child: Text(
                      value.isEmpty ? l.sshNoHint : value,
                      overflow: TextOverflow.ellipsis,
                    ),
                  ),
              ],
              onChanged: _working ? null : (value) => _check(login: value),
            ),
          ),
        ),
        const SizedBox(height: 6),
        Text(l.sshLoginHelp, style: Theme.of(context).textTheme.bodySmall),
        if (OpenSsh.hostSupported)
          Align(
            alignment: AlignmentDirectional.centerStart,
            child: TextButton.icon(
              onPressed: _working ? null : () => _open(OpenSsh.openAccounts),
              icon: const Icon(AppIcons.key, size: 16),
              label: Text(l.sshAccounts),
            ),
          ),
      ],
    );
  }
}

class _Status extends StatelessWidget {
  const _Status({
    required this.listening,
    required this.working,
    required this.onRefresh,
    required this.help,
  });

  final bool? listening;
  final bool working;
  final VoidCallback onRefresh;
  final String help;

  @override
  Widget build(BuildContext context) {
    final l = context.l10n;
    final scheme = Theme.of(context).colorScheme;
    return Row(
      children: [
        if (working)
          const SizedBox.square(
            dimension: 16,
            child: CircularProgressIndicator(strokeWidth: 2),
          )
        else
          Icon(
            listening == true ? AppIcons.check : AppIcons.info,
            color: listening == true ? scheme.primary : scheme.onSurfaceVariant,
            size: 18,
          ),
        const SizedBox(width: 10),
        Expanded(
          child: Text(
            working ? l.sshChecking : (listening == true ? l.sshReady : help),
            style: Theme.of(context).textTheme.titleSmall,
          ),
        ),
        IconButton(
          onPressed: working ? null : onRefresh,
          tooltip: l.sshRecheck,
          icon: const Icon(AppIcons.refresh, size: 18),
        ),
      ],
    );
  }
}

class SshConnectionPanel extends StatefulWidget {
  const SshConnectionPanel({super.key, required this.store});

  final ExchangeStore store;

  @override
  State<SshConnectionPanel> createState() => _SshConnectionPanelState();
}

class _SshConnectionPanelState extends State<SshConnectionPanel> {
  final _login = TextEditingController();
  bool _loading = false;
  bool _edited = false;
  bool _failed = false;
  bool? _client;
  bool? _listening;
  bool? _proxy;
  SharedEntry? _connection;

  @override
  void initState() {
    super.initState();
    unawaited(_check());
  }

  @override
  void dispose() {
    _login.dispose();
    super.dispose();
  }

  Future<void> _check() async {
    if (_loading) return;
    setState(() {
      _loading = true;
      _failed = false;
      _connection = null;
    });
    try {
      final login = _login.text.trim();
      final (client, reply) = await (
        OpenSsh.hasClient(),
        widget.store.checkSsh(
          login: _edited && login.isNotEmpty ? login : null,
        ),
      ).wait;
      if (!mounted || reply == null) return;
      final profile = reply['profile'] as SharedEntry;
      _listening = profile['listening'] == true;
      _client = client;
      _proxy = reply['proxy'] == true;
      _connection = reply['connection'] as SharedEntry?;
      if (!_edited || login.isEmpty) {
        _login.text = profile['login'] as String? ?? '';
        _edited = false;
      }
    } catch (_) {
      _failed = true;
      _listening = null;
    } finally {
      if (mounted) setState(() => _loading = false);
    }
  }

  @override
  Widget build(BuildContext context) {
    final store = widget.store;
    final l = context.l10n;
    final mobile = Platform.isAndroid || Platform.isIOS;
    final connection = _connection;
    return ListView(
      padding: const EdgeInsets.symmetric(vertical: 12),
      children: [
        _Status(
          listening: _listening,
          working: _loading,
          onRefresh: _check,
          help: _failed ? l.sshProfileError : l.sshRemoteStopped,
        ),
        if (_listening == false)
          Text(l.sshRemoteHelp)
        else if (!mobile) ...[
          if (_client == false) ...[
            Text(l.sshMissingClient),
            if (Platform.isWindows)
              TextButton(
                onPressed: OpenSsh.openOptionalFeatures,
                child: Text(l.sshOptionalFeatures),
              ),
          ],
          if (_proxy == false) Text(l.sshProxyUnavailable),
          if (_proxy != null || _failed) ...[
            const SizedBox(height: 10),
            TextField(
              controller: _login,
              enabled: !_loading,
              autocorrect: false,
              enableSuggestions: false,
              onSubmitted: (_) => _check(),
              onChanged: (_) => setState(() {
                _edited = true;
                _connection = null;
              }),
              decoration: InputDecoration(
                labelText: l.sshLogin,
                hintText: l.sshLoginHint,
                floatingLabelBehavior: FloatingLabelBehavior.always,
                isDense: true,
                border: const OutlineInputBorder(),
              ),
            ),
            const SizedBox(height: 12),
            if (connection != null) ...[
              _CopyBlock(
                text: connection['command'] as String,
                title: Platform.isWindows ? l.sshPowerShell : l.sshTerminal,
                action: l.sshCopyCommand,
                primary: true,
              ),
              const SizedBox(height: 10),
              Text(
                l.sshCommandHelp,
                style: Theme.of(context).textTheme.bodySmall,
              ),
              ExpansionTile(
                tilePadding: EdgeInsets.zero,
                trailing: const Icon(AppIcons.chevronDown, size: 18),
                title: Text(l.sshAlias),
                subtitle: Text('ssh ${connection['alias']}'),
                children: [
                  _CopyBlock(
                    title: l.sshAliasHelp,
                    text: connection['config'] as String,
                    action: l.sshCopyConfig,
                  ),
                ],
              ),
            ] else if (!_loading && _proxy != false)
              FilledButton.icon(
                onPressed: _login.text.trim().isEmpty ? null : _check,
                icon: const Icon(AppIcons.workbench, size: 16),
                label: Text(l.sshMakeCommand),
              ),
          ],
        ],
        if (!_loading && _listening != false)
          ExpansionTile(
            tilePadding: EdgeInsets.zero,
            trailing: const Icon(AppIcons.chevronDown, size: 18),
            initiallyExpanded: mobile || _proxy == false || _failed,
            title: Text(l.sshOneTime),
            children: [
              Text(l.exchangeSshAbout),
              const SizedBox(height: 8),
              if (store.sshCommand case final command?)
                _CopyBlock(title: '', text: command, action: l.sshCopyCommand)
              else
                OutlinedButton.icon(
                  onPressed: store.busy
                      ? null
                      : () => store.run(
                          () => store.connectSsh(_login.text.trim()),
                        ),
                  icon: const Icon(AppIcons.workbench, size: 18),
                  label: Text(l.exchangeSsh),
                ),
            ],
          ),
      ],
    );
  }
}

class _CopyBlock extends StatelessWidget {
  const _CopyBlock({
    required this.title,
    required this.text,
    required this.action,
    this.primary = false,
  });
  final String title;
  final String text;
  final String action;
  final bool primary;

  @override
  Widget build(BuildContext context) {
    final theme = Theme.of(context);
    Future<void> copy() async {
      await Clipboard.setData(ClipboardData(text: text));
      if (!context.mounted) return;
      ScaffoldMessenger.maybeOf(context)?.showSnackBar(
        SnackBar(
          content: Text(context.l10n.sshCopied),
          duration: const Duration(seconds: 2),
        ),
      );
    }

    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        if (title.isNotEmpty) Text(title),
        const SizedBox(height: 8),
        DecoratedBox(
          decoration: BoxDecoration(
            color: theme.colorScheme.surfaceContainerHighest,
            borderRadius: BorderRadius.circular(10),
          ),
          child: Padding(
            padding: const EdgeInsets.all(12),
            child: SelectableText(
              text,
              style: mono(fontSize: 13, height: 1.45),
            ),
          ),
        ),
        const SizedBox(height: 10),
        if (primary)
          FilledButton.icon(
            onPressed: copy,
            icon: const Icon(AppIcons.copy, size: 16),
            label: Text(action),
          )
        else
          OutlinedButton.icon(
            onPressed: copy,
            icon: const Icon(AppIcons.copy, size: 16),
            label: Text(action),
          ),
      ],
    );
  }
}

import 'dart:async';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../../common/l10n_extension.dart';
import '../../ffi/desktop_api.dart' show DesktopCallException;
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
  final _port = TextEditingController();
  bool _loading = false;
  bool _failed = false;
  bool? _client;
  bool? _listening;
  String? _bindError;
  SharedEntry? _mapping;
  Future<SharedEntry?>? _advanced;

  String get _currentLogin => _mapping?['login'] as String? ?? '';
  String get _currentPort => _mapping?['port']?.toString() ?? '';
  String get _name => _login.text.trim();
  bool get _dirty => _name != _currentLogin || _port.text != _currentPort;
  bool get _invalidLogin => _name.isNotEmpty && !OpenSsh.validLogin(_name);
  int? get _requestedPort => int.tryParse(_port.text);
  bool get _invalidPort {
    final port = _requestedPort;
    return _port.text.isNotEmpty && (port == null || port < 1 || port > 65535);
  }

  @override
  void initState() {
    super.initState();
    unawaited(_check());
  }

  @override
  void didUpdateWidget(SshConnectionPanel oldWidget) {
    super.didUpdateWidget(oldWidget);
    final next = widget.store.sshMapping;
    if (_loading || _mapping == null || identical(next, _mapping)) return;
    // Follow the agent's port without overwriting an unsaved edit.
    final editing = _port.text != _currentPort;
    _mapping = next;
    if (next == null) {
      _listening = null;
      _failed = true;
    } else if (!editing) {
      _port.text = _currentPort;
    }
  }

  @override
  void dispose() {
    _login.dispose();
    _port.dispose();
    super.dispose();
  }

  void _restore() {
    _login.text = _currentLogin;
    _port.text = _currentPort;
    _bindError = null;
    _advanced = null;
  }

  Future<void> _check({bool apply = false}) async {
    if (_loading || (apply && (_invalidPort || _invalidLogin))) return;
    // Refresh follows the live mapping. Only Apply (or Enter) may change
    // the port or login. Leave any unsubmitted field alone on refresh.
    final editingLogin = _name != _currentLogin;
    final editingPort = _port.text != _currentPort;
    if (_client != true && !Platform.isAndroid && !Platform.isIOS) {
      unawaited(
        OpenSsh.hasClient().then((found) {
          if (mounted) setState(() => _client = found);
        }),
      );
    }
    setState(() {
      _loading = true;
      _failed = false;
      _bindError = null;
      _advanced = null;
    });
    try {
      final reply = await widget.store.connectSsh(
        login: apply && editingLogin
            ? (_name.isEmpty ? null : _name)
            : widget.store.sshLogin,
        localPort: apply && editingPort ? _requestedPort : null,
      );
      if (!mounted || reply == null) return;
      _listening = reply['listening'] != false;
      _mapping = _listening! ? reply : null;
      if (_mapping != null) {
        if (apply || !editingLogin) _login.text = _currentLogin;
        if (apply || !editingPort) _port.text = _currentPort;
      }
    } on DesktopCallException catch (e) {
      if (e.code == 'ADDRESS_IN_USE' || e.code == 'INVALID_ADDRESS') {
        _bindError = e.code;
        _listening = true;
      } else {
        _failed = true;
      }
    } catch (_) {
      _failed = true;
    } finally {
      if (mounted) {
        setState(() {
          _loading = false;
          if (_failed) {
            _listening = null;
            _mapping = null;
          }
        });
      }
    }
  }

  @override
  Widget build(BuildContext context) {
    final l = context.l10n;
    final mobile = Platform.isAndroid || Platform.isIOS;
    final error = _invalidLogin
        ? l.sshLoginInvalid
        : _invalidPort
        ? l.sshPortInvalid
        : switch (_bindError) {
            'ADDRESS_IN_USE' => l.sshPortBusy,
            'INVALID_ADDRESS' => l.sshPortDenied,
            _ => null,
          };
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
        else if (_listening == true || _failed) ...[
          if (_client == false && !mobile) ...[
            Text(l.sshMissingClient),
            if (Platform.isWindows)
              TextButton(
                onPressed: OpenSsh.openOptionalFeatures,
                child: Text(l.sshOptionalFeatures),
              ),
          ],
          const SizedBox(height: 10),
          _fields(context),
          if (error != null) ...[
            const SizedBox(height: 6),
            Text(
              error,
              style: TextStyle(color: Theme.of(context).colorScheme.error),
            ),
          ],
          if (_dirty || _mapping == null)
            Wrap(
              alignment: WrapAlignment.end,
              spacing: 8,
              children: [
                if (_mapping != null)
                  TextButton(
                    onPressed: _loading ? null : () => setState(_restore),
                    child: Text(l.cancel),
                  ),
                FilledButton(
                  onPressed: _loading || _invalidLogin || _invalidPort
                      ? null
                      : () => _check(apply: true),
                  child: Text(l.sshApply),
                ),
              ],
            ),
          if (_mapping case final mapping?) ...[
            const SizedBox(height: 12),
            _CopyBlock(
              text: mapping['command'] as String,
              title: _dirty
                  ? l.sshCurrent
                  : (Platform.isWindows ? l.sshPowerShell : l.sshTerminal),
              action: l.sshCopyCommand,
              primary: true,
            ),
            const SizedBox(height: 10),
            Text(
              l.sshCommandHelp,
              style: Theme.of(context).textTheme.bodySmall,
            ),
          ],
          if (!mobile && !_loading && !_invalidLogin)
            ExpansionTile(
              key: ValueKey(_login.text),
              tilePadding: EdgeInsets.zero,
              trailing: AnimatedRotation(
                turns: _advanced == null ? 0 : 0.5,
                duration: const Duration(milliseconds: 180),
                child: const Icon(AppIcons.chevronDown, size: 18),
              ),
              title: Text(l.sshAdvanced),
              onExpansionChanged: (expanded) => setState(() {
                _advanced = expanded
                    ? widget.store.checkSsh(login: _name.isEmpty ? null : _name)
                    : null;
              }),
              children: [
                FutureBuilder<SharedEntry?>(
                  future: _advanced,
                  builder: (context, state) => _proxy(context, state),
                ),
              ],
            ),
        ],
      ],
    );
  }

  Widget _fields(BuildContext context) {
    final l = context.l10n;
    final login = TextField(
      controller: _login,
      enabled: !_loading,
      autocorrect: false,
      enableSuggestions: false,
      onSubmitted: (_) => _check(apply: true),
      onChanged: (_) => setState(() => _advanced = null),
      decoration: InputDecoration(
        labelText: l.sshLogin,
        hintText: l.sshLoginHint,
        floatingLabelBehavior: FloatingLabelBehavior.always,
        isDense: true,
        border: const OutlineInputBorder(),
      ),
    );
    final port = TextField(
      controller: _port,
      enabled: !_loading,
      keyboardType: TextInputType.number,
      inputFormatters: [FilteringTextInputFormatter.digitsOnly],
      onSubmitted: (_) => _check(apply: true),
      onChanged: (_) => setState(() => _bindError = null),
      decoration: InputDecoration(
        labelText: l.sshLocalPort,
        hintText: l.sshPortAuto,
        floatingLabelBehavior: FloatingLabelBehavior.always,
        isDense: true,
        border: const OutlineInputBorder(),
      ),
    );
    return LayoutBuilder(
      builder: (context, box) {
        if (box.maxWidth < 390) {
          return Column(children: [login, const SizedBox(height: 12), port]);
        }
        return Row(
          children: [
            Expanded(flex: 2, child: login),
            const SizedBox(width: 12),
            Expanded(child: port),
          ],
        );
      },
    );
  }

  Widget _proxy(BuildContext context, AsyncSnapshot<SharedEntry?> state) {
    final l = context.l10n;
    if (state.connectionState != ConnectionState.done) {
      return const LinearProgressIndicator();
    }
    final data = state.data;
    if (data == null) return Text(l.sshProfileError);
    if (data['proxy'] != true) return Text(l.sshProxyUnavailable);
    if (data['profile']['listening'] != true) return Text(l.sshRemoteHelp);
    final connection = data['connection'] as SharedEntry?;
    if (connection == null) return Text(l.sshProxyLogin);
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        _CopyBlock(
          text: connection['command'] as String,
          title: Platform.isWindows ? l.sshPowerShell : l.sshTerminal,
          action: l.sshCopyCommand,
        ),
        const SizedBox(height: 16),
        Text('${l.sshAlias} · ssh ${connection['alias']}'),
        _CopyBlock(
          title: l.sshAliasHelp,
          text: connection['config'] as String,
          action: l.sshCopyConfig,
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

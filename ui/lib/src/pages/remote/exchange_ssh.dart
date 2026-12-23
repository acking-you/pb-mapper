import 'dart:async';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../../common/app_toast.dart';
import '../../common/l10n_extension.dart';
import '../../ffi/desktop_api.dart' show DesktopCallException;
import '../../ffi/openssh.dart';
import '../../state/exchange_store.dart';
import '../../theme/app_icons.dart';
import '../../theme/app_theme.dart';
import '../../theme/fonts.dart';
import '../../theme/metrics.dart';
import '../../widgets/surfaces.dart';
import 'add_computer.dart' show PanelHeader;
import 'host_parts.dart' show HostHint;

/// Turns this computer's own SSH service on, which only its owner may:
/// macOS' Remote Login in System Settings, Windows' OpenSSH Server once the
/// owner says yes. Whether that went as far as this app can take it.
Future<bool> prepareSshServer(BuildContext context) async {
  final l = context.l10n;
  if (Platform.isWindows) {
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
    if (approved != true) return false;
  }
  try {
    if (await OpenSsh.prepareServer()) return true;
  } catch (_) {
    // Said below.
  }
  if (context.mounted) {
    showToast(context, l.sshSetupError, kind: ToastKind.error);
  }
  return false;
}

/// This computer's SSH as its owner sets it: whether its service answers,
/// the login controllers are told, and the way to withhold it.
Future<void> showHostSsh(BuildContext context, ExchangeStore store) =>
    showAdaptivePanel<void>(
      context: context,
      maxWidth: 420,
      builder: (_) => _HostSsh(store: store),
    );

/// The command that reaches the other computer's SSH.
Future<void> showSsh(BuildContext context, ExchangeStore store, String name) =>
    showAdaptivePanel<void>(
      context: context,
      maxWidth: 460,
      builder: (_) => _SshCommand(store: store, name: name),
    );

class _HostSsh extends StatefulWidget {
  const _HostSsh({required this.store});
  final ExchangeStore store;

  @override
  State<_HostSsh> createState() => _HostSshState();
}

class _HostSshState extends State<_HostSsh> {
  late final AppLifecycleListener _lifecycle;
  List<String> _accounts = const [];
  bool _working = false;

  @override
  void initState() {
    super.initState();
    _lifecycle = AppLifecycleListener(onResume: _check);
    unawaited(_check());
    unawaited(
      OpenSsh.accounts().then((names) {
        if (mounted) setState(() => _accounts = names);
      }),
    );
  }

  @override
  void dispose() {
    _lifecycle.dispose();
    super.dispose();
  }

  Future<void> _check({String? login}) async {
    try {
      await widget.store.checkSsh(login: login);
    } catch (_) {
      // Left as last read.
    }
  }

  Future<void> _prepare() async {
    setState(() => _working = true);
    await prepareSshServer(context);
    if (!mounted) return;
    setState(() => _working = false);
    await _check();
  }

  @override
  Widget build(BuildContext context) => ListenableBuilder(
    listenable: Listenable.merge([widget.store, widget.store.prefs]),
    builder: (context, _) {
      final l = context.l10n;
      final store = widget.store;
      final login = store.offeredLogin;
      final ready = store.sshListening == true;
      return Padding(
        key: const Key('host-ssh-panel'),
        padding: const EdgeInsets.fromLTRB(24, 20, 24, 20),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          mainAxisSize: MainAxisSize.min,
          children: [
            PanelHeader(title: l.sshHostTitle, size: 17),
            const SizedBox(height: 14),
            HostHint(
              icon: ready ? AppIcons.check : AppIcons.key,
              quiet: ready,
              text: ready
                  ? l.sshReady
                  : Platform.isWindows
                  ? l.capSshWindows
                  : l.capSshMac,
              busy: _working,
              action: ready || !OpenSsh.hostSupported
                  ? null
                  : Platform.isWindows
                  ? l.capSshWindowsAction
                  : l.capSshMacAction,
              onPressed: () => unawaited(_prepare()),
            ),
            const SizedBox(height: 16),
            DropdownButtonFormField<String>(
              key: ValueKey(login),
              initialValue: login,
              isExpanded: true,
              icon: const Icon(AppIcons.chevronDown, size: 18),
              decoration: InputDecoration(labelText: l.sshSuggestedLogin),
              items: [
                for (final name in {'', login, ..._accounts})
                  DropdownMenuItem(
                    value: name,
                    child: Text(
                      name.isEmpty ? l.sshNoHint : name,
                      overflow: TextOverflow.ellipsis,
                    ),
                  ),
              ],
              onChanged: (name) => unawaited(_check(login: name ?? '')),
            ),
            const SizedBox(height: 12),
            Row(
              mainAxisAlignment: MainAxisAlignment.spaceBetween,
              children: [
                if (OpenSsh.hostSupported)
                  TextButton(
                    onPressed: () => unawaited(OpenSsh.openAccounts()),
                    child: Text(l.sshAccounts),
                  ),
                TextButton(
                  key: const Key('host-ssh-off'),
                  style: TextButton.styleFrom(
                    foregroundColor: Theme.of(context).colorScheme.error,
                  ),
                  onPressed: () {
                    unawaited(store.prefs?.set(ssh: false));
                    Navigator.pop(context);
                  },
                  child: Text(l.sshTurnOff),
                ),
              ],
            ),
          ],
        ),
      );
    },
  );
}

/// One command, ready to copy. The login and the local port fold away:
/// what the host suggests and any free port do for most.
class _SshCommand extends StatefulWidget {
  const _SshCommand({required this.store, required this.name});

  final ExchangeStore store;
  final String name;

  @override
  State<_SshCommand> createState() => _SshCommandState();
}

class _SshCommandState extends State<_SshCommand> {
  final _login = TextEditingController();
  final _port = TextEditingController();
  bool _loading = false, _failed = false, _edit = false;
  bool? _client, _listening;
  String? _bindError;
  SharedEntry? _mapping;

  String get _currentLogin => _mapping?['login'] as String? ?? '';
  String get _currentPort => _mapping?['port']?.toString() ?? '';
  String get _user => _login.text.trim();
  int? get _requestedPort => int.tryParse(_port.text);
  bool get _dirty => _user != _currentLogin || _port.text != _currentPort;
  bool get _invalidLogin => _user.isNotEmpty && !OpenSsh.validLogin(_user);
  bool get _invalidPort {
    final port = _requestedPort;
    return _port.text.isNotEmpty && (port == null || port < 1 || port > 65535);
  }

  @override
  void initState() {
    super.initState();
    widget.store.addListener(_follow);
    unawaited(_open());
    if (!Platform.isAndroid && !Platform.isIOS) {
      unawaited(
        OpenSsh.hasClient().then((found) {
          if (mounted) setState(() => _client = found);
        }),
      );
    }
  }

  @override
  void dispose() {
    widget.store.removeListener(_follow);
    _login.dispose();
    _port.dispose();
    super.dispose();
  }

  /// An agent may move the port, and the share may end.
  void _follow() {
    final next = widget.store.sshMapping;
    if (_loading || _mapping == null || identical(next, _mapping)) return;
    final editing = _port.text != _currentPort;
    setState(() {
      _mapping = next;
      if (next == null) {
        _failed = true;
      } else if (!editing) {
        _port.text = _currentPort;
      }
    });
  }

  /// Maps the port, or with [apply] moves it to what the fields say. A
  /// refusal leaves the command there was.
  Future<void> _open({bool apply = false}) async {
    if (_loading || (apply && (_invalidPort || _invalidLogin))) return;
    setState(() {
      _loading = true;
      _failed = false;
      _bindError = null;
    });
    try {
      final reply = await widget.store.connectSsh(
        login: apply ? (_user.isEmpty ? null : _user) : widget.store.sshLogin,
        localPort: apply && _port.text != _currentPort ? _requestedPort : null,
      );
      if (!mounted) return;
      if (reply == null) {
        _failed = true;
        return;
      }
      _listening = reply['listening'] != false;
      _mapping = _listening! ? reply : null;
      _login.text = _currentLogin;
      _port.text = _currentPort;
      if (apply) _edit = false;
    } on DesktopCallException catch (e) {
      if (e.code == 'ADDRESS_IN_USE' || e.code == 'INVALID_ADDRESS') {
        _bindError = e.code;
      } else {
        _failed = true;
        _mapping = null;
      }
    } catch (_) {
      _failed = true;
      _mapping = null;
    } finally {
      if (mounted) setState(() => _loading = false);
    }
  }

  @override
  Widget build(BuildContext context) {
    final l = context.l10n;
    final scheme = Theme.of(context).colorScheme;
    final mapping = _mapping;
    final problem = _listening == false
        ? l.sshRemoteStopped
        : _failed
        ? l.sshProfileError
        : null;
    return Padding(
      key: const Key('ssh-panel'),
      padding: const EdgeInsets.fromLTRB(24, 20, 24, 20),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        mainAxisSize: MainAxisSize.min,
        children: [
          PanelHeader(title: l.sshTitle(widget.name), size: 17),
          const SizedBox(height: 14),
          if (_loading && mapping == null)
            const Padding(
              padding: EdgeInsets.symmetric(vertical: 20),
              child: LinearProgressIndicator(minHeight: 2),
            ),
          if (problem != null && !_loading) ...[
            HostHint(
              icon: AppIcons.key,
              text: problem,
              action: l.retry,
              onPressed: () => unawaited(_open()),
            ),
            if (_listening == false) ...[
              const SizedBox(height: 10),
              Text(l.sshRemoteHelp),
            ],
          ],
          if (mapping != null) ...[
            Container(
              padding: const EdgeInsetsDirectional.fromSTEB(14, 6, 6, 6),
              decoration: BoxDecoration(
                color: codeSurface(scheme),
                borderRadius: BorderRadius.circular(kFieldRadius),
              ),
              child: Row(
                children: [
                  Expanded(
                    child: SelectableText(
                      mapping['command'] as String,
                      key: const Key('ssh-command'),
                      style: mono(fontSize: 13, height: 1.45),
                    ),
                  ),
                  const SizedBox(width: 8),
                  FilledButton.icon(
                    key: const Key('ssh-copy'),
                    style: FilledButton.styleFrom(
                      minimumSize: const Size(0, 36),
                      padding: const EdgeInsets.symmetric(horizontal: 14),
                    ),
                    onPressed: () => unawaited(
                      copySecret(
                        context,
                        mapping['command'] as String,
                        l.sshCopied,
                      ),
                    ),
                    icon: const Icon(AppIcons.copy, size: AppIconSize.inline),
                    label: Text(l.copy),
                  ),
                ],
              ),
            ),
            const SizedBox(height: 10),
            Text(
              l.sshCommandHelp,
              style: TextStyle(
                fontSize: 12.5,
                height: 1.5,
                color: quietText(scheme),
              ),
            ),
            if (_client == false) ...[
              const SizedBox(height: 10),
              HostHint(
                icon: AppIcons.warning,
                text: l.sshMissingClient,
                action: Platform.isWindows ? l.sshOptionalFeatures : null,
                onPressed: () => unawaited(OpenSsh.openOptionalFeatures()),
              ),
            ],
            const SizedBox(height: 4),
            Align(
              alignment: AlignmentDirectional.centerStart,
              child: TextButton(
                key: const Key('ssh-edit'),
                style: TextButton.styleFrom(padding: EdgeInsets.zero),
                onPressed: () => setState(() => _edit = !_edit),
                child: Text(l.sshChange),
              ),
            ),
            if (_edit) _fields(context),
          ],
        ],
      ),
    );
  }

  Widget _fields(BuildContext context) {
    final l = context.l10n;
    final error = _invalidLogin
        ? l.sshLoginInvalid
        : _invalidPort
        ? l.sshPortInvalid
        : switch (_bindError) {
            'ADDRESS_IN_USE' => l.sshPortBusy,
            'INVALID_ADDRESS' => l.sshPortDenied,
            _ => null,
          };
    return Padding(
      padding: const EdgeInsets.only(top: 8),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Row(
            children: [
              Expanded(
                flex: 2,
                child: TextField(
                  key: const Key('ssh-login'),
                  controller: _login,
                  enabled: !_loading,
                  autocorrect: false,
                  enableSuggestions: false,
                  onSubmitted: (_) => _open(apply: true),
                  onChanged: (_) => setState(() {}),
                  decoration: InputDecoration(
                    labelText: l.sshLogin,
                    isDense: true,
                  ),
                ),
              ),
              const SizedBox(width: 10),
              Expanded(
                child: TextField(
                  key: const Key('ssh-port'),
                  controller: _port,
                  enabled: !_loading,
                  keyboardType: TextInputType.number,
                  inputFormatters: [FilteringTextInputFormatter.digitsOnly],
                  onSubmitted: (_) => _open(apply: true),
                  onChanged: (_) => setState(() => _bindError = null),
                  decoration: InputDecoration(
                    labelText: l.sshLocalPort,
                    isDense: true,
                  ),
                ),
              ),
              const SizedBox(width: 10),
              FilledButton.tonal(
                key: const Key('ssh-apply'),
                onPressed: _loading || !_dirty || _invalidLogin || _invalidPort
                    ? null
                    : () => unawaited(_open(apply: true)),
                child: Text(l.apply),
              ),
            ],
          ),
          if (error != null)
            Padding(
              padding: const EdgeInsets.only(top: 8),
              child: Text(
                error,
                style: TextStyle(
                  fontSize: 12.5,
                  color: Theme.of(context).colorScheme.error,
                ),
              ),
            ),
        ],
      ),
    );
  }
}

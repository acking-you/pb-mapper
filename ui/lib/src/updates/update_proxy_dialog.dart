/// The update proxy, chosen in a dialog from Settings › About: the
/// environment's, none, or an HTTP proxy of the user's.
library;

import 'package:flutter/material.dart';
import 'package:pb_mapper_ui/src/common/l10n_extension.dart';
import 'package:pb_mapper_ui/l10n/app_localizations.dart';
import 'package:pb_mapper_ui/src/shell/app_prefs.dart';
import 'package:pb_mapper_ui/src/theme/app_icons.dart';
import 'package:pb_mapper_ui/src/theme/fonts.dart';
import 'package:pb_mapper_ui/src/theme/glass.dart';
import 'package:pb_mapper_ui/src/updates/update_proxy.dart';

/// What [proxy] is, in a line under the setting's title.
String describeUpdateProxy(AppLocalizations l10n, UpdateProxy proxy) =>
    switch (proxy.mode) {
      UpdateProxyMode.environment => l10n.updateProxyEnvironmentHelp,
      UpdateProxyMode.direct => l10n.updateProxyDirect,
      UpdateProxyMode.custom => proxy.display,
    };

/// The setting's row in the About card; opens [UpdateProxyDialog].
class UpdateProxyTile extends StatelessWidget {
  const UpdateProxyTile({super.key, required this.prefs});

  final AppPrefs prefs;

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    return ListTile(
      key: const Key('settings-update-proxy'),
      contentPadding: const EdgeInsets.symmetric(horizontal: 4),
      title: Text(l10n.updateProxy),
      subtitle: Text(describeUpdateProxy(l10n, prefs.updateProxy)),
      trailing: const Icon(AppIcons.chevronRight, size: AppIconSize.inline),
      onTap: () => showDialog<void>(
        context: context,
        builder: (_) => UpdateProxyDialog(prefs: prefs),
      ),
    );
  }
}

class UpdateProxyDialog extends StatefulWidget {
  const UpdateProxyDialog({super.key, required this.prefs});

  final AppPrefs prefs;

  @override
  State<UpdateProxyDialog> createState() => _UpdateProxyDialogState();
}

class _UpdateProxyDialogState extends State<UpdateProxyDialog> {
  late UpdateProxyMode _mode = widget.prefs.updateProxy.mode;

  /// The saved address, shown with its password masked: the field starts as
  /// the Settings row reads, and a mask left in it stands for that password.
  late final String _saved = widget.prefs.customUpdateProxy;
  late final TextEditingController _address = TextEditingController(
    text: _saved.isEmpty ? '' : UpdateProxy.custom(_saved).display,
  );

  /// The address as typed, with the saved password in place of its mask.
  /// The password goes back only to the saved proxy and user: once either is
  /// changed the mask stands for nothing, and the password is asked again.
  String get _typed {
    final text = _address.text.trim();
    if (!text.contains(UpdateProxy.mask)) return text;
    final saved = UpdateProxy.parse(_saved);
    final info = saved?.userInfo ?? '';
    final colon = info.indexOf(':');
    if (saved != null && colon >= 0) {
      final restored = text.replaceFirst(
        UpdateProxy.mask,
        info.substring(colon + 1),
      );
      final again = UpdateProxy.parse(restored);
      if (again != null &&
          again.host == saved.host &&
          again.port == saved.port &&
          again.userInfo == saved.userInfo) {
        return restored;
      }
    }
    return text.replaceAll(UpdateProxy.mask, '');
  }

  /// Whether the address has been left once, or a save tried: until then a
  /// half-typed address is not called wrong.
  bool _touched = false;

  @override
  void dispose() {
    _address.dispose();
    super.dispose();
  }

  UpdateProxy get _choice => switch (_mode) {
    UpdateProxyMode.environment => const UpdateProxy.environment(),
    UpdateProxyMode.direct => const UpdateProxy.direct(),
    UpdateProxyMode.custom => UpdateProxy.custom(_typed),
  };

  void _save() {
    final choice = _choice;
    if (!choice.valid) {
      setState(() => _touched = true);
      return;
    }
    widget.prefs.setUpdateProxy(choice);
    Navigator.of(context).pop();
  }

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final theme = Theme.of(context);
    final muted = theme.textTheme.bodySmall?.copyWith(
      color: theme.colorScheme.onSurfaceVariant,
    );
    final custom = _mode == UpdateProxyMode.custom;
    final invalid = custom && _touched && !_choice.valid;
    return AlertDialog(
      key: const Key('update-proxy-dialog'),
      title: Text(l10n.updateProxy),
      content: SizedBox(
        width: 440,
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            Text(l10n.updateProxyHelp, style: muted),
            const SizedBox(height: 14),
            GlassSegmented<UpdateProxyMode>(
              key: const Key('update-proxy-mode'),
              selected: _mode,
              onChanged: (mode) => setState(() => _mode = mode),
              segments: [
                GlassSegment(
                  value: UpdateProxyMode.environment,
                  label: l10n.updateProxyEnvironment,
                ),
                GlassSegment(
                  value: UpdateProxyMode.direct,
                  label: l10n.updateProxyDirect,
                ),
                GlassSegment(
                  key: const Key('update-proxy-custom'),
                  value: UpdateProxyMode.custom,
                  label: l10n.updateProxyCustom,
                ),
              ],
            ),
            const SizedBox(height: 14),
            if (custom)
              Focus(
                onFocusChange: (focused) {
                  if (!focused && _address.text.trim().isNotEmpty) {
                    setState(() => _touched = true);
                  }
                },
                child: TextField(
                  key: const Key('update-proxy-address'),
                  controller: _address,
                  autofocus: true,
                  style: mono(fontSize: 13),
                  keyboardType: TextInputType.url,
                  autocorrect: false,
                  enableSuggestions: false,
                  onChanged: (_) => setState(() {}),
                  onSubmitted: (_) => _save(),
                  decoration: InputDecoration(
                    labelText: l10n.updateProxyAddress,
                    hintText: 'http://127.0.0.1:7890',
                    helperText: l10n.updateProxyAddressHelp,
                    helperMaxLines: 3,
                    errorText: invalid ? l10n.updateProxyInvalid : null,
                  ),
                ),
              )
            else
              Text(
                _mode == UpdateProxyMode.environment
                    ? l10n.updateProxyEnvironmentHelp
                    : l10n.updateProxyDirectHelp,
                style: muted,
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
          key: const Key('update-proxy-save'),
          onPressed: custom && _address.text.trim().isEmpty ? null : _save,
          child: Text(l10n.save),
        ),
      ],
    );
  }
}

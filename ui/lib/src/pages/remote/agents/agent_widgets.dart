import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:pb_mapper_ui/l10n/app_localizations.dart';
import 'package:pb_mapper_ui/src/common/app_toast.dart';
import 'package:pb_mapper_ui/src/common/l10n_extension.dart';
import 'package:pb_mapper_ui/src/ffi/desktop_api.dart';
import 'package:pb_mapper_ui/src/pages/remote/remote_format.dart';
import 'package:pb_mapper_ui/src/theme/app_icons.dart';
import 'package:pb_mapper_ui/src/theme/app_theme.dart';
import 'package:pb_mapper_ui/src/theme/fonts.dart';
import 'package:pb_mapper_ui/src/theme/metrics.dart';
import 'package:pb_mapper_ui/src/theme/motion.dart';
import 'package:pb_mapper_ui/src/widgets/surfaces.dart';

/// What the AI agents section's cards share: the words for a refusal, a
/// switch that waits, advanced settings folded away, a notice with its
/// action, and a well for an address or a secret.

/// What [error] means, in the section's words: the FFI's code where this
/// page knows it, else its message. [port] names the port an
/// `ADDRESS_IN_USE` is about; [session], that a `NOT_FOUND` means no viewer.
String agentErrorText(
  AppLocalizations l10n,
  Object error, {
  int? port,
  bool session = false,
}) {
  if (error is! DesktopCallException) return '$error';
  return switch (error.code) {
    'INVALID_INVITATION' => l10n.agentsErrorInvitation,
    'ALREADY_EXISTS' => l10n.agentsAddExists,
    'AGENT_COMPUTERS_UNAVAILABLE' => l10n.agentsErrorAddedUnavailable,
    'NOT_FOUND' when session => l10n.agentsErrorNoSession,
    'NOT_FOUND' => l10n.agentsErrorNotFound,
    'ADDRESS_IN_USE' when port != null => l10n.agentsPortInUse(port),
    'ADDRESS_IN_USE' => l10n.agentsErrorAddressInUse,
    'SERVER_UNREACHABLE' => l10n.agentsErrorUnreachable,
    'TIMEOUT' => l10n.agentsErrorTimeout,
    // A revoked invitation, a missing permission and a lock screen all
    // refuse: Rust says which.
    'ACCESS_DENIED' =>
      error.message.isEmpty ? l10n.agentsErrorDenied : error.message,
    'PERMISSION_MISSING' => l10n.agentsErrorPermission,
    'UNSUPPORTED' => l10n.agentsErrorUnsupported,
    _ => error.message.isEmpty ? error.code : error.message,
  };
}

/// Why the host or the endpoint did not start, in the page's words where it
/// has them: [code] is the FFI's, [message] Rust's own.
String agentStartError(
  AppLocalizations l10n,
  String message, {
  String? code,
  int? port,
}) => code == null
    ? message
    : agentErrorText(l10n, DesktopCallException(code, message), port: port);

/// Why one way to a computer did not answer.
String agentProbeReason(AppLocalizations l10n, ComputerUseProbe probe) {
  final code = probe.code;
  final message = probe.message;
  if (code == null) return message ?? l10n.agentsErrorUnreachable;
  return agentErrorText(l10n, DesktopCallException(code, message ?? ''));
}

/// What one way to a computer answered, in a line.
String agentProbeResult(AppLocalizations l10n, ComputerUseProbe probe) {
  if (!probe.ok) return agentProbeReason(l10n, probe);
  final detail = [?_osName(probe.os), ?probe.hostname].join(' · ');
  return detail.isEmpty ? l10n.agentsProbeOk : l10n.agentsProbeOkOn(detail);
}

String? _osName(String? os) => switch (os) {
  null => null,
  'macos' => 'macOS',
  'windows' => 'Windows',
  'linux' => 'Linux',
  _ => os,
};

/// The one toast a failed action gets: what did not happen, and why.
void showAgentFailure(
  BuildContext context,
  String title,
  Object error, {
  int? port,
  bool session = false,
}) => showToast(
  context,
  title,
  kind: ToastKind.error,
  description: agentErrorText(
    context.l10n,
    error,
    port: port,
    session: session,
  ),
);

/// A token as the page may show it: bullets, and its last four characters
/// to tell one from the next.
String maskToken(String token) {
  const bullets = '••••••••••••';
  return token.length < 12
      ? bullets
      : '$bullets${token.substring(token.length - 4)}';
}

/// Copies [value], a secret or an address, and says so without showing it
/// again.
Future<void> copyForAgents(
  BuildContext context,
  String value,
  String message,
) async {
  await Clipboard.setData(ClipboardData(text: value));
  if (context.mounted) showToast(context, message, kind: ToastKind.success);
}

/// A setting that is on or off: its name, what it does under it, and while
/// Rust answers a spinner in the switch's place. The whole row toggles.
class AgentSwitchRow extends StatelessWidget {
  const AgentSwitchRow({
    super.key,
    required this.switchKey,
    required this.title,
    required this.value,
    required this.onChanged,
    this.subtitle,
    this.busy = false,
  });

  final Key switchKey;
  final String title;
  final String? subtitle;
  final bool value, busy;

  /// Null: shown, not changed.
  final ValueChanged<bool>? onChanged;

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    final onChanged = busy ? null : this.onChanged;
    return MergeSemantics(
      child: InkWell(
        // The switch is the row's one stop for the keyboard.
        canRequestFocus: false,
        borderRadius: BorderRadius.circular(kControlRadius),
        mouseCursor: onChanged == null ? SystemMouseCursors.basic : clickable,
        onTap: onChanged == null ? null : () => onChanged(!value),
        child: Padding(
          padding: const EdgeInsets.symmetric(vertical: 8),
          child: Row(
            children: [
              Expanded(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Text(
                      title,
                      style: const TextStyle(
                        fontSize: 14,
                        fontWeight: FontWeight.w500,
                      ),
                    ),
                    if (subtitle case final subtitle?) ...[
                      const SizedBox(height: 2),
                      Text(
                        subtitle,
                        style: TextStyle(
                          fontSize: 12.5,
                          height: 1.45,
                          color: quietText(scheme),
                        ),
                      ),
                    ],
                  ],
                ),
              ),
              const SizedBox(width: 12),
              SizedBox(
                width: 52,
                height: 36,
                child: Center(
                  child: busy
                      ? const SizedBox.square(
                          dimension: 18,
                          child: CircularProgressIndicator(strokeWidth: 2),
                        )
                      : Switch(
                          key: switchKey,
                          value: value,
                          onChanged: onChanged,
                        ),
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }
}

/// Advanced settings, folded away until asked for.
class AgentMoreOptions extends StatelessWidget {
  const AgentMoreOptions({
    super.key,
    required this.toggleKey,
    required this.open,
    required this.onToggle,
    required this.child,
  });

  final Key toggleKey;
  final bool open;
  final VoidCallback onToggle;
  final Widget child;

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    final toggle = InkWell(
      key: toggleKey,
      borderRadius: BorderRadius.circular(kControlRadius),
      mouseCursor: clickable,
      onTap: onToggle,
      child: SizedBox(
        height: 40,
        child: Row(
          children: [
            Icon(
              open ? AppIcons.chevronDown : AppIcons.chevronRight,
              size: AppIconSize.inline,
              color: scheme.onSurfaceVariant,
            ),
            const SizedBox(width: 6),
            Expanded(
              child: Text(
                context.l10n.moreOptions,
                style: TextStyle(
                  fontSize: 13.5,
                  color: scheme.onSurfaceVariant,
                ),
              ),
            ),
          ],
        ),
      ),
    );
    final body = open ? child : const SizedBox(width: double.infinity);
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        toggle,
        if (Motion.reduced(context))
          body
        else
          AnimatedSize(
            duration: Motion.medium,
            curve: Motion.move,
            alignment: Alignment.topCenter,
            child: body,
          ),
      ],
    );
  }
}

/// What stands in the way, in the caution colour, and under the words the
/// action that clears it.
class AgentNotice extends StatelessWidget {
  const AgentNotice({
    super.key,
    required this.icon,
    required this.text,
    this.action,
  });

  final IconData icon;
  final String text;
  final Widget? action;

  @override
  Widget build(BuildContext context) {
    final caution = cautionColor(Theme.of(context).colorScheme);
    return Container(
      padding: EdgeInsets.fromLTRB(16, 12, 16, action == null ? 12 : 6),
      decoration: BoxDecoration(
        color: caution.withValues(alpha: 0.12),
        borderRadius: BorderRadius.circular(kRowRadius),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Row(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Padding(
                padding: const EdgeInsets.only(top: 2),
                child: Icon(icon, size: AppIconSize.inline, color: caution),
              ),
              const SizedBox(width: 12),
              Expanded(
                child: Text(
                  text,
                  style: const TextStyle(fontSize: 13, height: 1.5),
                ),
              ),
            ],
          ),
          if (action case final action?)
            Padding(
              padding: const EdgeInsetsDirectional.only(start: 28),
              child: action,
            ),
        ],
      ),
    );
  }
}

/// The text button a notice offers, with a spinner while it runs.
class AgentNoticeAction extends StatelessWidget {
  const AgentNoticeAction({
    super.key,
    required this.label,
    required this.onPressed,
    this.busy = false,
  });

  final String label;
  final VoidCallback? onPressed;
  final bool busy;

  @override
  Widget build(BuildContext context) {
    final style = TextButton.styleFrom(
      padding: EdgeInsets.zero,
      minimumSize: const Size(0, 36),
      textStyle: buttonLabel(context, 13, weight: FontWeight.w600),
    );
    if (!busy) {
      return TextButton(style: style, onPressed: onPressed, child: Text(label));
    }
    return TextButton.icon(
      style: style,
      onPressed: null,
      icon: const SizedBox.square(
        dimension: 14,
        child: CircularProgressIndicator(strokeWidth: 2),
      ),
      label: Text(label),
    );
  }
}

/// A button at the end of an [AgentWell]; [busy], it spins in its icon's
/// place and waits.
@immutable
class AgentWellButton {
  const AgentWellButton({
    required this.key,
    required this.icon,
    required this.label,
    required this.onPressed,
    this.busy = false,
  });

  final Key key;
  final IconData icon;
  final String label;
  final VoidCallback? onPressed;
  final bool busy;
}

/// An address or a secret in a field-coloured well, monospaced on one line,
/// with its buttons at the end. A narrow well keeps the value readable: the
/// buttons lose their words and keep them as tooltips.
class AgentWell extends StatelessWidget {
  const AgentWell({
    super.key,
    required this.value,
    required this.buttons,
    this.label,
    this.valueKey,
  });

  /// What it is, set before the value: `MCP`, Token.
  final String? label;
  final String value;
  final Key? valueKey;
  final List<AgentWellButton> buttons;

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    final small = OutlinedButton.styleFrom(
      minimumSize: const Size(0, 32),
      padding: const EdgeInsets.symmetric(horizontal: 10),
      shape: RoundedRectangleBorder(
        borderRadius: BorderRadius.circular(kControlRadius),
      ),
      textStyle: buttonLabel(context, 13, weight: FontWeight.w400),
      tapTargetSize: MaterialTapTargetSize.shrinkWrap,
    );
    return LayoutBuilder(
      builder: (context, box) {
        // About what the label, a short value and the labelled buttons
        // take; below it the buttons keep their icons alone.
        final compact = box.maxWidth < 88.0 * buttons.length + 220;
        Widget button(AgentWellButton b) {
          final icon = b.busy
              ? const SizedBox.square(
                  dimension: 14,
                  child: CircularProgressIndicator(strokeWidth: 2),
                )
              : Icon(b.icon, size: AppIconSize.inline);
          final onPressed = b.busy ? null : b.onPressed;
          return compact
              ? Tooltip(
                  message: b.label,
                  child: OutlinedButton(
                    key: b.key,
                    style: small.copyWith(
                      padding: const WidgetStatePropertyAll(
                        EdgeInsets.symmetric(horizontal: 7),
                      ),
                    ),
                    onPressed: onPressed,
                    child: icon,
                  ),
                )
              : OutlinedButton.icon(
                  key: b.key,
                  style: small,
                  onPressed: onPressed,
                  icon: icon,
                  label: Text(b.label),
                );
        }

        return Container(
          constraints: const BoxConstraints(minHeight: 46),
          padding: const EdgeInsetsDirectional.fromSTEB(14, 6, 7, 6),
          decoration: BoxDecoration(
            color: cardFieldFill(scheme),
            borderRadius: BorderRadius.circular(kFieldRadius),
          ),
          child: Row(
            children: [
              if (label case final label?) ...[
                Text(
                  label,
                  style: TextStyle(
                    fontSize: 12.5,
                    fontWeight: FontWeight.w600,
                    color: scheme.onSurfaceVariant,
                  ),
                ),
                const SizedBox(width: 10),
              ],
              Expanded(
                child: Text(
                  value,
                  key: valueKey,
                  maxLines: 1,
                  softWrap: false,
                  overflow: TextOverflow.fade,
                  style: mono(fontSize: 12.5),
                ),
              ),
              for (final b in buttons) ...[const SizedBox(width: 6), button(b)],
            ],
          ),
        );
      },
    );
  }
}

/// The card every part of the section sits on: a title with its icon and
/// state, then its body.
class AgentCard extends StatelessWidget {
  const AgentCard({
    super.key,
    required this.title,
    required this.icon,
    required this.child,
    this.trailing,
  });

  final String title;
  final IconData icon;
  final Widget? trailing;
  final Widget child;

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    return RaisedSurface(
      radius: kCardRadius,
      child: Padding(
        padding: const EdgeInsets.fromLTRB(20, 18, 20, 18),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          mainAxisSize: MainAxisSize.min,
          children: [
            Row(
              children: [
                Icon(
                  icon,
                  size: AppIconSize.button,
                  color: scheme.onSurfaceVariant,
                ),
                const SizedBox(width: 10),
                Expanded(
                  child: Text(
                    title,
                    maxLines: 2,
                    overflow: TextOverflow.ellipsis,
                    style: const TextStyle(
                      fontSize: 16,
                      fontWeight: FontWeight.w600,
                    ),
                  ),
                ),
                if (trailing case final trailing?) ...[
                  const SizedBox(width: 10),
                  trailing,
                ],
              ],
            ),
            const SizedBox(height: 12),
            child,
          ],
        ),
      ),
    );
  }
}

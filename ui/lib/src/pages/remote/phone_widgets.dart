import 'dart:async';

import 'package:flutter/material.dart';
import 'package:pb_mapper_ui/src/common/l10n_extension.dart';
import 'package:pb_mapper_ui/src/pages/remote/agents/agent_widgets.dart';
import 'package:pb_mapper_ui/src/pages/remote/remote_format.dart';
import 'package:pb_mapper_ui/src/shell/app_scope.dart';
import 'package:pb_mapper_ui/src/state/desktop_store.dart';
import 'package:pb_mapper_ui/src/theme/app_icons.dart';
import 'package:pb_mapper_ui/src/theme/app_theme.dart';
import 'package:pb_mapper_ui/src/theme/metrics.dart';

/// What an Android phone's cards share: the way to its accessibility
/// service, and the hint that keeps a shared phone reachable while it
/// sleeps.

/// The phone's accessibility service is off, and [text] says what waits for
/// it: control of the shared screen, or agents. Its actions open Android's
/// Accessibility settings, where the owner turns the service on, and the
/// app's App info, where Android 13 and later first ask to allow restricted
/// settings for an app installed outside a store. Its keys start with
/// [prefix].
class PhoneAccessibilityNotice extends StatelessWidget {
  const PhoneAccessibilityNotice({
    super.key,
    required this.prefix,
    required this.text,
  });

  final String prefix, text;

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final phone = AppScope.of(context).store.desktop.phone;
    return AgentNotice(
      key: Key('$prefix-accessibility-off'),
      icon: AppIcons.phone,
      text: text,
      action: Wrap(
        spacing: 16,
        children: [
          AgentNoticeAction(
            key: Key('$prefix-accessibility-open'),
            label: l10n.phoneOpenAccessibility,
            onPressed: () => unawaited(phone.accessibility()),
          ),
          AgentNoticeAction(
            key: Key('$prefix-accessibility-app-info'),
            label: l10n.phoneAppInfo,
            onPressed: () => unawaited(phone.appInfo()),
          ),
        ],
      ),
    );
  }
}

/// While the phone's screen is shared and Android still restricts the app
/// in the background: Android may cut the connection while the phone
/// sleeps, and its button asks Android to let the app run unrestricted.
/// Read when it appears and whenever the app comes back to the front;
/// dismissed, it stays away for this run of the app. [top] is the room
/// above it, taken only while it shows.
class PhoneBatteryHint extends StatefulWidget {
  const PhoneBatteryHint({super.key, this.top = 0});

  final double top;

  @override
  State<PhoneBatteryHint> createState() => _PhoneBatteryHintState();
}

class _PhoneBatteryHintState extends State<PhoneBatteryHint> {
  DesktopStore? _desktop;
  PhoneStatus? _status;
  late final AppLifecycleListener _lifecycle;

  @override
  void initState() {
    super.initState();
    _lifecycle = AppLifecycleListener(onResume: () => unawaited(_read()));
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    final desktop = AppScope.of(context).store.desktop;
    if (identical(desktop, _desktop)) return;
    _desktop = desktop;
    unawaited(_read());
  }

  Future<void> _read() async {
    final status = await _desktop?.phone.status();
    if (mounted && status != _status) setState(() => _status = status);
  }

  void _dismiss() {
    _desktop?.batteryHintDismissed = true;
    setState(() {});
  }

  @override
  void dispose() {
    _lifecycle.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final desktop = _desktop;
    if (desktop == null ||
        desktop.batteryHintDismissed ||
        _status?.batteryUnrestricted != false) {
      return const SizedBox.shrink();
    }
    final l10n = context.l10n;
    final scheme = Theme.of(context).colorScheme;
    final hint = Container(
      key: const Key('host-battery-hint'),
      padding: const EdgeInsetsDirectional.fromSTEB(16, 12, 4, 6),
      decoration: BoxDecoration(
        color: cardFieldFill(scheme),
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
                child: Icon(
                  AppIcons.battery,
                  size: AppIconSize.inline,
                  color: scheme.onSurfaceVariant,
                ),
              ),
              const SizedBox(width: 12),
              Expanded(
                child: Text(
                  l10n.phoneBatteryHint,
                  style: const TextStyle(fontSize: 13, height: 1.5),
                ),
              ),
              const SizedBox(width: 4),
              IconButton(
                key: const Key('host-battery-dismiss'),
                tooltip: l10n.close,
                visualDensity: VisualDensity.compact,
                onPressed: _dismiss,
                icon: const Icon(AppIcons.close, size: AppIconSize.inline),
              ),
            ],
          ),
          Padding(
            padding: const EdgeInsetsDirectional.only(start: 28),
            child: TextButton(
              key: const Key('host-battery-allow'),
              style: TextButton.styleFrom(
                padding: EdgeInsets.zero,
                minimumSize: const Size(0, 36),
                textStyle: buttonLabel(context, 13, weight: FontWeight.w600),
              ),
              onPressed: () async {
                await desktop.phone.requestBatteryExemption();
                await _read();
              },
              child: Text(l10n.phoneBatteryAllow),
            ),
          ),
        ],
      ),
    );
    return Padding(
      padding: EdgeInsets.only(top: widget.top),
      child: hint,
    );
  }
}

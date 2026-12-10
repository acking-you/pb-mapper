import 'package:flutter/material.dart';
import 'package:pb_mapper_ui/src/common/l10n_extension.dart';
import 'package:pb_mapper_ui/src/pages/remote/agents/agent_access_card.dart';
import 'package:pb_mapper_ui/src/pages/remote/agents/agent_computers_card.dart';
import 'package:pb_mapper_ui/src/pages/remote/agents/agent_host_card.dart';
import 'package:pb_mapper_ui/src/shell/app_scope.dart';
import 'package:pb_mapper_ui/src/theme/app_icons.dart';
import 'package:pb_mapper_ui/src/theme/app_theme.dart';

/// What AI agents may use, the body of the Remote page's agents panel:
/// whether agents may use this computer, the endpoint on this computer
/// they connect to, and the computers they can use. On an Android phone
/// only the phone itself; nothing where this platform does none of it, as
/// on iOS. Its first two cards stand side by side where there is room.
class AgentsSection extends StatelessWidget {
  const AgentsSection({super.key, this.leadingWidth, this.headed = true});

  /// Whether it carries its own title; a panel that has one says only what
  /// the section is for.
  final bool headed;

  /// The narrowest the section sets two cards side by side.
  static const double sideBySide = 840;

  /// Side by side, the first card's width and a 20 px gap, so the section
  /// keeps the columns of the cards above it; else two equal halves.
  final double? leadingWidth;

  @override
  Widget build(BuildContext context) {
    final store = AppScope.of(context).computerUse;
    return ListenableBuilder(
      listenable: store,
      builder: (context, _) {
        final supported = store.status.supported;
        if (!supported.any) return const SizedBox.shrink();
        final top = [
          if (supported.host) const AgentHostCard(),
          if (supported.gateway) const AgentAccessCard(),
        ];
        return Column(
          key: const Key('agents-section'),
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            _Header(
              host: supported.host,
              phone: store.host.phone,
              titled: headed,
            ),
            LayoutBuilder(
              builder: (context, box) {
                if (box.maxWidth < sideBySide || top.length < 2) {
                  return Column(
                    crossAxisAlignment: CrossAxisAlignment.stretch,
                    children: [
                      for (final (i, card) in top.indexed) ...[
                        if (i > 0) const SizedBox(height: 16),
                        card,
                      ],
                    ],
                  );
                }
                final leading = leadingWidth;
                return Row(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    if (leading == null)
                      Expanded(child: top[0])
                    else
                      SizedBox(width: leading, child: top[0]),
                    SizedBox(width: leading == null ? 16 : 20),
                    Expanded(child: top[1]),
                  ],
                );
              },
            ),
            if (supported.gateway) ...[
              const SizedBox(height: 16),
              const AgentComputersCard(),
            ],
          ],
        );
      },
    );
  }
}

/// The section's title, and what it is for.
class _Header extends StatelessWidget {
  const _Header({
    required this.host,
    required this.phone,
    required this.titled,
  });

  final bool titled;

  /// Agents may use this computer too, not only the ones added here.
  final bool host;

  /// This is a phone, which agents use but which adds no computers.
  final bool phone;

  @override
  Widget build(BuildContext context) {
    final l10n = context.l10n;
    final scheme = Theme.of(context).colorScheme;
    return Padding(
      padding: EdgeInsets.fromLTRB(4, titled ? 30 : 0, 4, 14),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          if (titled) ...[
            Semantics(
              header: true,
              child: Row(
                children: [
                  Icon(
                    AppIcons.agent,
                    size: AppIconSize.nav,
                    color: scheme.onSurface,
                  ),
                  const SizedBox(width: 10),
                  Flexible(
                    child: Text(
                      l10n.agentsTitle,
                      style: const TextStyle(
                        fontSize: 17,
                        fontWeight: FontWeight.w600,
                      ),
                    ),
                  ),
                ],
              ),
            ),
            const SizedBox(height: 4),
          ],
          Text(
            phone
                ? l10n.agentsIntroPhone
                : host
                ? l10n.agentsIntro
                : l10n.agentsIntroRemote,
            style: TextStyle(
              fontSize: 13,
              height: 1.5,
              color: quietText(scheme),
            ),
          ),
        ],
      ),
    );
  }
}

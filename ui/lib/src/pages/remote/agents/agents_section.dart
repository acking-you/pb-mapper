import 'package:flutter/material.dart';
import 'package:pb_mapper_ui/src/pages/remote/agents/agent_access_card.dart';
import 'package:pb_mapper_ui/src/pages/remote/agents/agent_computers_card.dart';
import 'package:pb_mapper_ui/src/pages/remote/agents/agent_host_card.dart';
import 'package:pb_mapper_ui/src/shell/app_scope.dart';

/// The body of the Remote page's agents panel: how agents on this computer
/// connect, and the devices they can use. What they may do on this computer
/// is a tile of its sharing card. An Android phone runs no agents: there it
/// is the phone's own switch for them. Nothing where this platform does
/// none of it, as on iOS.
class AgentsSection extends StatelessWidget {
  const AgentsSection({super.key});

  @override
  Widget build(BuildContext context) {
    final store = AppScope.of(context).computerUse;
    return ListenableBuilder(
      listenable: store,
      builder: (context, _) {
        final supported = store.status.supported;
        return Column(
          key: const Key('agents-section'),
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [
            if (supported.gateway) ...const [
              AgentAccessCard(),
              SizedBox(height: 14),
              AgentComputersCard(),
            ] else if (supported.host)
              const AgentHostCard(),
          ],
        );
      },
    );
  }
}

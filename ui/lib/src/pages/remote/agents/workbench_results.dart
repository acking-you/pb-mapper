part of 'agent_workbench.dart';

/// Keep the exact response paired with the tool that produced it. One
/// decoding serves the result tab and the interactive screen, even while
/// new activity events update the rest of the workbench.
class _ToolAnswer {
  _ToolAnswer(this.tool, this.value);
  final String tool;
  final _Object value;
  late final List<Uint8List> images = [
    for (final image in (value['images'] as List?) ?? const [])
      base64Decode(image['data'] as String),
  ];
  late final String readable = _pretty.convert(
    {...value}
      ..remove('images')
      ..remove('text'),
  );
}

class _ToolResult extends StatelessWidget {
  const _ToolResult({
    required this.answer,
    required this.running,
    required this.copy,
  });
  final _ToolAnswer? answer;
  final bool running;
  final ValueChanged<String> copy;

  @override
  Widget build(BuildContext context) {
    final l = context.l10n;
    final value = answer;
    if (value == null) {
      return Center(
        child: !running
            ? Text(l.workbenchResult)
            : const CircularProgressIndicator(),
      );
    }
    final body = value.readable;
    return ListView(
      padding: const EdgeInsets.all(16),
      children: [
        Row(
          children: [
            Expanded(
              child: Text(
                [
                  l.workbenchResult,
                  l.workbenchToolName(value.tool),
                ].join(' · '),
                style: Theme.of(context).textTheme.titleMedium,
              ),
            ),
            IconButton(
              onPressed: () => copy(body),
              icon: const Icon(AppIcons.copy, size: 18),
              tooltip: l.copy,
            ),
          ],
        ),
        for (final image in value.images)
          ConstrainedBox(
            constraints: const BoxConstraints(maxHeight: 400),
            child: Image.memory(image, fit: BoxFit.contain),
          ),
        SelectableText(
          body.length > 20000 ? '${body.substring(0, 20000)}…' : body,
          style: mono(fontSize: 13, height: 1.5),
        ),
      ],
    );
  }
}

class _WorkHistory extends StatelessWidget {
  const _WorkHistory(this.events);
  final List<_Object> events;

  @override
  Widget build(BuildContext context) {
    final l = context.l10n;
    final scheme = Theme.of(context).colorScheme;
    return ListView(
      padding: const EdgeInsets.all(18),
      children: [
        Text(
          l.workbenchHistoryHint,
          style: Theme.of(context).textTheme.bodySmall,
        ),
        if (events.isEmpty)
          Padding(
            padding: const EdgeInsets.all(48),
            child: Center(child: Text(l.workbenchNoHistory)),
          ),
        for (final event in events)
          ListTile(
            contentPadding: EdgeInsets.zero,
            leading: Icon(
              event['mine'] == true ? AppIcons.workbench : AppIcons.agent,
            ),
            title: Text(
              '${l.workbenchToolName(event['name'] as String)}  ·  ${event['mine'] == true ? l.workbenchYou : l.exchangeAgent}',
            ),
            subtitle: Text(
              DateTime.fromMillisecondsSinceEpoch(
                event['at'] as int,
              ).toString().split('.').first,
            ),
            trailing: Text(
              [
                switch (event['outcome']) {
                  'running' => l.workbenchProgress,
                  'ok' => l.workbenchSuccess,
                  _ => event['outcome'],
                },
                ?event['completed'],
              ].join('  ·  '),
              style: TextStyle(
                color: switch (event['outcome']) {
                  'ok' => scheme.primary,
                  'running' => scheme.tertiary,
                  _ => scheme.error,
                },
              ),
            ),
          ),
      ],
    );
  }
}

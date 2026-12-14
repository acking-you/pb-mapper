part of 'agent_workbench.dart';

class _ToolForm extends StatefulWidget {
  const _ToolForm({
    required this.tools,
    required this.busy,
    required this.run,
    required this.capture,
  });
  final List<_Object> tools;
  final bool busy;
  final int? capture;
  final Future<void> Function(String, _Object) run;

  @override
  State<_ToolForm> createState() => _ToolFormState();
}

class _ToolFormState extends State<_ToolForm> {
  String name = 'computer_status';
  final inputs = <String, TextEditingController>{};
  final selected = <String, dynamic>{};
  bool invalid = false;
  bool technical = false;
  bool advanced = false;
  static const advancedFields = {
    'action_id',
    'wait_ms',
    'verify',
    'exchange_session',
  };

  @override
  void didUpdateWidget(_ToolForm oldWidget) {
    super.didUpdateWidget(oldWidget);
    final input = inputs['capture'];
    if (input != null &&
        oldWidget.capture != widget.capture &&
        input.text == (oldWidget.capture?.toString() ?? '')) {
      input.text = widget.capture?.toString() ?? '';
    }
  }

  void _clear() {
    for (final controller in inputs.values) {
      controller.dispose();
    }
    technical = false;
    advanced = false;
    inputs.clear();
    selected.clear();
    invalid = false;
  }

  @override
  void dispose() {
    _clear();
    super.dispose();
  }

  void _run(_Object properties, List requiredKeys) {
    try {
      final data = _Object.from(selected)..removeWhere((k, v) => v == null);
      for (final entry in inputs.entries) {
        final key = entry.key;
        final value = entry.value.text;
        if (value.isEmpty && !requiredKeys.contains(key)) continue;
        final field = properties[key];
        data[key] = switch (field['type']) {
          'integer' => int.parse(value),
          'number' => double.parse(value),
          'array' || 'object' => jsonDecode(value),
          _ => value,
        };
      }
      if (!requiredKeys.every(data.containsKey)) throw const FormatException();
      setState(() => invalid = false);
      unawaited(widget.run(name, data));
    } on FormatException {
      setState(() => invalid = true);
    }
  }

  Widget _field(String key, _Object field, bool required) {
    final l = context.l10n;
    final label = [
      l.workbenchParameter(key),
      key,
      if (required) l.workbenchRequired,
    ].join(' · ');
    final limits = [
      if (field['minimum'] != null) '≥ ${field['minimum']}',
      if (field['exclusiveMinimum'] != null) '> ${field['exclusiveMinimum']}',
      if (field['maximum'] != null) '≤ ${field['maximum']}',
    ];
    final help = [
      if (limits.isNotEmpty) '${l.workbenchRange} ${limits.join('  ')}',
      if (technical && field['description'] is String)
        field['description'] as String,
    ];
    final options = field['type'] == 'boolean'
        ? [true, false]
        : field['enum'] as List?;
    final decoration = InputDecoration(
      labelText: label,
      border: const OutlineInputBorder(),
      isDense: true,
      helperText: help.isEmpty ? null : help.join('\n'),
      helperMaxLines: 6,
    );
    if (options != null) {
      return DropdownButtonFormField<dynamic>(
        icon: const Icon(AppIcons.chevronDown, size: 16),
        key: ValueKey('$name-$key'),
        decoration: decoration,
        isExpanded: true,
        initialValue: selected[key],
        items: [
          if (!required)
            DropdownMenuItem(value: null, child: Text(l.workbenchAuto)),
          for (final option in options)
            DropdownMenuItem(
              value: option,
              child: Text(
                technical
                    ? option.toString()
                    : l.workbenchChoice(option.toString()),
                overflow: TextOverflow.ellipsis,
              ),
            ),
        ],
        onChanged: (value) => setState(() => selected[key] = value),
      );
    }
    final complex = field['type'] == 'array' || field['type'] == 'object';
    final controller = inputs.putIfAbsent(
      key,
      () => TextEditingController(
        text: key == 'capture' ? widget.capture?.toString() : null,
      ),
    );
    return TextField(
      key: ValueKey('$name-$key'),
      controller: controller,
      enableSuggestions: false,
      autocorrect: false,
      minLines: complex ? 3 : 1,
      maxLines: complex ? 9 : 4,
      decoration: decoration.copyWith(
        hintText: complex ? 'JSON' : field['type']?.toString(),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final l = context.l10n;
    if (widget.tools.isEmpty) {
      return const Center(child: CircularProgressIndicator());
    }
    final tool = widget.tools.firstWhere(
      (e) => e['name'] == name,
      orElse: () => widget.tools.first,
    );
    final schema = tool['inputSchema'] as _Object;
    final properties = schema['properties'] as _Object;
    final requiredKeys = schema['required'] as List? ?? const [];
    Widget input(String key) => Padding(
      padding: const EdgeInsets.only(top: 14, bottom: 4),
      child: _field(
        key,
        properties[key] as _Object,
        requiredKeys.contains(key),
      ),
    );
    final optional = properties.keys.where(
      (key) => !requiredKeys.contains(key),
    );
    final extra = optional.where(advancedFields.contains);
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        Padding(
          padding: const EdgeInsets.all(16),
          child: DropdownButtonFormField<String>(
            icon: const Icon(AppIcons.chevronDown, size: 18),
            initialValue: tool['name'] as String,
            isExpanded: true,
            menuMaxHeight: 430,
            decoration: InputDecoration(
              labelText: l.workbenchChoose,
              border: const OutlineInputBorder(),
            ),
            items: widget.tools
                .map(
                  (e) => DropdownMenuItem(
                    value: e['name'] as String,
                    child: Text(
                      "${l.workbenchToolName(e['name'] as String)}   ·   ${e['name']}",
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                    ),
                  ),
                )
                .toList(),
            onChanged: widget.busy
                ? null
                : (value) {
                    if (value != null) {
                      setState(() {
                        _clear();
                        name = value;
                      });
                    }
                  },
          ),
        ),
        Expanded(
          child: ListView(
            key: ValueKey(name),
            padding: const EdgeInsets.symmetric(horizontal: 16),
            children: [
              Text(l.workbenchBrief(name)),
              Align(
                alignment: AlignmentDirectional.centerStart,
                child: TextButton.icon(
                  onPressed: () => setState(() => technical = !technical),
                  icon: Icon(
                    technical ? AppIcons.chevronUp : AppIcons.chevronDown,
                    size: 14,
                  ),
                  label: Text(l.workbenchTechnical),
                ),
              ),
              if (technical) ...[
                SelectableText(
                  tool['description'] as String,
                  style: Theme.of(context).textTheme.bodySmall,
                ),
                const SizedBox(height: 16),
              ],
              if (properties.isNotEmpty)
                Text(
                  l.workbenchArguments,
                  style: Theme.of(context).textTheme.titleSmall,
                ),
              for (final key in requiredKeys.cast<String>()) input(key),
              for (final key in optional.where(
                (key) => !advancedFields.contains(key),
              ))
                input(key),
              if (extra.isNotEmpty) ...[
                Align(
                  alignment: AlignmentDirectional.centerStart,
                  child: TextButton.icon(
                    onPressed: () => setState(() => advanced = !advanced),
                    icon: Icon(
                      advanced ? AppIcons.chevronUp : AppIcons.chevronDown,
                      size: 14,
                    ),
                    label: Text(
                      advanced ? l.workbenchBasic : l.workbenchShowArgs,
                    ),
                  ),
                ),
                // Never hide an optional argument that is about to be sent.
                for (final key in extra)
                  if (advanced || inputs[key]?.text.isNotEmpty == true)
                    input(key),
              ],
              if (invalid)
                Text(
                  l.workbenchInvalid,
                  style: TextStyle(color: Theme.of(context).colorScheme.error),
                ),
            ],
          ),
        ),
        Padding(
          padding: const EdgeInsets.all(16),
          child: FilledButton.icon(
            onPressed: widget.busy
                ? null
                : () => _run(properties, requiredKeys),
            icon: const Icon(AppIcons.start, size: 18),
            label: Text('${l.workbenchRun}  ·  ${l.workbenchToolName(name)}'),
          ),
        ),
      ],
    );
  }
}

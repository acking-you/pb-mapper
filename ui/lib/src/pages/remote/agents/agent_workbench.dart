import 'dart:async';
import 'dart:convert';
import 'dart:math' as math;

import 'package:flutter/gestures.dart' show DragStartBehavior;
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import '../../../common/l10n_extension.dart';
import '../../../ffi/computer_use_api.dart';
import '../../../state/exchange_store.dart';
import '../../../theme/app_icons.dart';
import '../../../theme/fonts.dart';
import '../exchange_panel.dart';

part 'workbench_results.dart';
part 'workbench_tools.dart';

typedef _Object = Map<String, dynamic>;
const _pretty = JsonEncoder.withIndent('  ');

Future<void> showAgentWorkbench(
  BuildContext context,
  ComputerUseApi api,
  AgentComputer computer,
  ExchangeStore sharing,
) => showDialog<void>(
  context: context,
  builder: (_) => _Workbench(api, computer, sharing),
);

class _Workbench extends StatefulWidget {
  const _Workbench(this.api, this.computer, this.sharing);
  final ExchangeStore sharing;
  final ComputerUseApi api;
  final AgentComputer computer;

  @override
  State<_Workbench> createState() => _WorkbenchState();
}

class _WorkbenchState extends State<_Workbench> {
  final text = TextEditingController();
  final steps = <_Object>[];
  List<_Object> tools = [], events = [];
  String? error, running;
  _ToolAnswer? answer;
  Uint8List? picture;
  _Object? capture;
  Offset? point;
  Offset? drag;
  Timer? timer;
  bool loadingEvents = false;
  bool after = true;
  int _runTotal = 0;
  String get id => widget.computer.id;

  @override
  void initState() {
    super.initState();
    unawaited(_loadTools());
    unawaited(_activity());
    timer = Timer.periodic(
      const Duration(seconds: 1),
      (_) => unawaited(_activity()),
    );
  }

  @override
  void dispose() {
    timer?.cancel();
    text.dispose();
    super.dispose();
  }

  Future<void> _loadTools() async {
    try {
      final list = await widget.api.computerUseTools();
      if (mounted) setState(() => tools = list);
    } catch (e) {
      if (mounted) setState(() => error = e.toString());
    }
  }

  Future<void> _activity() async {
    if (loadingEvents) return;
    loadingEvents = true;
    try {
      final list = await widget.api.computerUseActivity(id);
      if (mounted && jsonEncode(events) != jsonEncode(list)) {
        setState(() => events = list);
      }
    } catch (e) {
      timer?.cancel();
      if (mounted) setState(() => error = e.toString());
    } finally {
      loadingEvents = false;
    }
  }

  Future<void> _execute(String name, _Object arguments) async {
    if (running != null) return;
    setState(() {
      running = name;
      _runTotal = switch (arguments['steps']) {
        List list => list.length,
        _ => 0,
      };
      error = null;
      answer = null;
    });
    try {
      final value = await widget.api.computerUseTool(id, name, arguments);
      if (!mounted) return;
      final response = _ToolAnswer(name, value);
      final result = value['result'];
      final shot = result is Map && result['capture'] != null
          ? result
          : result is Map
          ? result['screenshot']
          : null;
      if (response.images.isNotEmpty && shot is _Object) {
        picture = response.images.first;
        capture = shot;
        point = null;
      }
      if (value['ok'] != true) {
        error = value['error']?['message']?.toString();
      }
      answer = response;
    } catch (e) {
      if (mounted) error = e.toString();
    } finally {
      if (mounted) {
        setState(() => running = null);
        unawaited(_activity());
      }
    }
  }

  void _sharing({bool ssh = false}) {
    final sharing = widget.sharing;
    if (sharing.open) return;
    sharing.selectComputer(id, widget.computer.name);
    unawaited(showExchange(context, sharing, ssh: ssh));
  }

  Future<void> _stop() async {
    try {
      await widget.api.computerUseStopSteps(id);
    } catch (e) {
      if (mounted) setState(() => error = e.toString());
    }
  }

  double _fraction(double x) => (x.clamp(0.0, 1.0) * 10000).round() / 10000;
  _Object get anchor => {
    'x': _fraction(point?.dx ?? 0.5),
    'y': _fraction(point?.dy ?? 0.5),
  };
  void _add(_Object step) {
    if (running != null) return;
    if (steps.length >= 32) {
      setState(() => error = context.l10n.workbenchStepLimit);
      return;
    }
    setState(() {
      steps.add(step);
      error = null;
    });
  }

  _Object get script => {'steps': steps, 'screenshot': after};
  Future<void> _copy(String data) async {
    await Clipboard.setData(ClipboardData(text: data));
    if (mounted) {
      ScaffoldMessenger.maybeOf(context)?.showSnackBar(
        SnackBar(
          content: Text(context.l10n.workbenchCopied),
          duration: const Duration(seconds: 1),
        ),
      );
    }
  }

  Future<void> _edit() async {
    final l = context.l10n;
    var input = _pretty.convert(script);
    String? problem;
    final edited = await showDialog<_Object>(
      context: context,
      builder: (context) => StatefulBuilder(
        builder: (context, redraw) => AlertDialog(
          title: Text(l.workbenchEdit),
          content: SizedBox(
            width: 550,
            child: TextFormField(
              autofocus: true,
              initialValue: input,
              onChanged: (value) => input = value,
              minLines: 6,
              maxLines: 16,
              style: mono(fontSize: 13, height: 1.5),
              decoration: InputDecoration(
                border: const OutlineInputBorder(),
                errorText: problem,
                errorMaxLines: 3,
              ),
            ),
          ),
          actions: [
            TextButton(
              onPressed: () => Navigator.pop(context),
              child: Text(l.cancel),
            ),
            FilledButton(
              onPressed: () {
                try {
                  final data = jsonDecode(input);
                  if (data is! _Object ||
                      data['steps'] is! List ||
                      (data['steps'] as List).isEmpty ||
                      (data['steps'] as List).length > 32 ||
                      !(data['steps'] as List).every(
                        (e) => e is _Object && e['op'] is String,
                      ) ||
                      data.keys.any(
                        (key) => !{'screenshot', 'steps'}.contains(key),
                      ) ||
                      (data.containsKey('screenshot') &&
                          data['screenshot'] is! bool)) {
                    throw const FormatException();
                  }
                  Navigator.pop(context, data);
                } on FormatException {
                  redraw(() => problem = l.workbenchStepLimit);
                }
              },
              child: Text(l.save),
            ),
          ],
        ),
      ),
    );
    if (mounted && edited != null) {
      setState(() {
        steps
          ..clear()
          ..addAll((edited['steps'] as List).cast<_Object>());
        after = edited['screenshot'] != false;
      });
    }
  }

  @override
  Widget build(BuildContext context) {
    final l = context.l10n;
    final theme = Theme.of(context);
    final scheme = theme.colorScheme;
    final size = MediaQuery.sizeOf(context);
    final inFlight =
        running == 'run_steps' ||
        events.any(
          (e) => e['name'] == 'run_steps' && e['outcome'] == 'running',
        );
    return Dialog(
      backgroundColor: scheme.surface.withAlpha(255),
      insetPadding: const EdgeInsets.symmetric(horizontal: 14, vertical: 18),
      child: SizedBox(
        width: 1080,
        height: math.min(800, size.height - 36),
        child: DefaultTabController(
          length: 3,
          child: Column(
            children: [
              Padding(
                padding: const EdgeInsets.fromLTRB(20, 12, 10, 4),
                child: Row(
                  children: [
                    Icon(AppIcons.workbench, color: scheme.primary, size: 22),
                    const SizedBox(width: 12),
                    Expanded(
                      child: Column(
                        crossAxisAlignment: CrossAxisAlignment.start,
                        children: [
                          Text(
                            widget.computer.name,
                            style: theme.textTheme.titleMedium,
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                          ),
                          SelectableText(
                            id,
                            style: theme.textTheme.bodySmall?.copyWith(
                              color: scheme.onSurfaceVariant,
                            ),
                            maxLines: 1,
                          ),
                        ],
                      ),
                    ),
                    if (size.width >= 600)
                      TextButton.icon(
                        onPressed: () => _sharing(ssh: true),
                        icon: const Icon(AppIcons.key, size: 16),
                        label: const Text('SSH'),
                      ),
                    if (size.width >= 780)
                      OutlinedButton.icon(
                        onPressed: _sharing,
                        icon: const Icon(AppIcons.exchange, size: 16),
                        label: Text(l.exchangeTitle),
                      )
                    else
                      IconButton(
                        tooltip: l.exchangeTitle,
                        onPressed: _sharing,
                        icon: const Icon(AppIcons.exchange),
                      ),
                    if (inFlight)
                      TextButton.icon(
                        onPressed: _stop,
                        icon: Icon(AppIcons.stop, color: scheme.error),
                        label: Text(l.workbenchStop),
                      ),
                    IconButton(
                      tooltip: l.close,
                      onPressed: () => Navigator.pop(context),
                      icon: const Icon(AppIcons.close),
                    ),
                  ],
                ),
              ),
              TabBar(
                isScrollable: true,
                tabAlignment: TabAlignment.start,
                tabs: [
                  Tab(text: l.workbenchSequence),
                  Tab(text: '${l.workbenchTools}  ${tools.length}'),
                  Tab(text: l.workbenchActivity),
                ],
              ),
              if (running != null) _runningStatus(context),
              if (error != null)
                Padding(
                  padding: const EdgeInsets.fromLTRB(20, 8, 20, 0),
                  child: Row(
                    children: [
                      Expanded(
                        child: SelectableText(
                          error!,
                          maxLines: 3,
                          style: TextStyle(color: scheme.error),
                        ),
                      ),
                      IconButton(
                        icon: const Icon(AppIcons.close, size: 16),
                        tooltip: l.close,
                        onPressed: () => setState(() => error = null),
                      ),
                    ],
                  ),
                ),
              Expanded(
                child: TabBarView(
                  children: [
                    Builder(
                      builder: (context) =>
                          _split(_screen(context), _sequence(context)),
                    ),
                    _split(
                      _ToolForm(
                        tools: tools,
                        busy: running != null,
                        run: _execute,
                        capture: capture?['capture'] as int?,
                      ),
                      _ToolResult(
                        answer: answer,
                        running: running != null,
                        copy: _copy,
                      ),
                    ),
                    _WorkHistory(events),
                  ],
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }

  Widget _runningStatus(BuildContext context) {
    final l = context.l10n;
    final event = events
        .where(
          (e) =>
              e['name'] == running &&
              e['outcome'] == 'running' &&
              e['mine'] == true,
        )
        .firstOrNull;
    final completed = event?['completed'] as int? ?? 0;
    final total = _runTotal;
    return Column(
      children: [
        if (running == 'run_steps' && total > 0)
          Padding(
            padding: const EdgeInsets.symmetric(vertical: 6),
            child: Text(l.workbenchDone(completed, total)),
          ),
        LinearProgressIndicator(
          minHeight: 2,
          value: completed > 0 && total > 0
              ? (completed / total).clamp(0, 1)
              : null,
        ),
      ],
    );
  }

  Widget _split(Widget left, Widget right) => LayoutBuilder(
    builder: (context, box) {
      if (box.maxWidth < 720) {
        return ListView(
          children: [
            SizedBox(height: 420, child: left),
            const Divider(),
            SizedBox(height: 510, child: right),
          ],
        );
      }
      return Row(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Expanded(flex: 10, child: left),
          const VerticalDivider(width: 1),
          Expanded(flex: 11, child: right),
        ],
      );
    },
  );

  String _receiptText(BuildContext context, Map receipt, Map? result) {
    final l = context.l10n;
    final progress = receipt['progress'];
    return [
      if (progress is Map) ...[
        l.workbenchDone(progress['completed'] as int, progress['total'] as int),
        if (progress['failed_step'] case final int step)
          l.workbenchFailedStep(step),
        if (result?['screenshot'] != null)
          l.workbenchFresh
        else
          l.workbenchNoFrame,
      ] else if (receipt['status'] == 'accepted')
        l.workbenchReceived
      else
        receipt['status'],
    ].join('  ·  ');
  }

  Widget _screen(BuildContext context) {
    final l = context.l10n;
    final scheme = Theme.of(context).colorScheme;
    final source = capture;
    final result = answer?.value['result'];
    final receipt =
        (result is Map ? result['receipt'] : null) ?? answer?.value['receipt'];
    return Padding(
      padding: const EdgeInsets.all(16),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Row(
            children: [
              Expanded(
                child: Text(
                  source == null
                      ? l.workbenchTarget
                      : '${source['width']} × ${source['height']}  ·  ${source['tier']}',
                  overflow: TextOverflow.ellipsis,
                ),
              ),
              OutlinedButton.icon(
                key: const Key('workbench-observe'),
                onPressed: running != null
                    ? null
                    : () => _execute('screenshot', {'max_size': 1568}),
                icon: const Icon(AppIcons.agentPreview, size: 16),
                label: Text(
                  source == null ? l.workbenchObserve : l.workbenchRefresh,
                ),
              ),
            ],
          ),
          const SizedBox(height: 10),
          Expanded(
            child: DecoratedBox(
              decoration: BoxDecoration(
                borderRadius: BorderRadius.circular(14),
                color: scheme.surfaceContainerHighest,
              ),
              child: Center(
                child: picture == null || source == null
                    ? Padding(
                        padding: const EdgeInsets.all(32),
                        child: Text(
                          l.workbenchEmpty,
                          textAlign: TextAlign.center,
                        ),
                      )
                    : AspectRatio(
                        aspectRatio:
                            (source['width'] as num) /
                            (source['height'] as num),
                        child: LayoutBuilder(
                          builder: (context, box) {
                            Offset normalize(Offset p) => Offset(
                              _fraction(p.dx / box.maxWidth),
                              _fraction(p.dy / box.maxHeight),
                            );
                            return MouseRegion(
                              cursor: SystemMouseCursors.precise,
                              child: GestureDetector(
                                dragStartBehavior: DragStartBehavior.down,
                                onTapUp: (d) => setState(
                                  () => point = normalize(d.localPosition),
                                ),
                                onPanStart: (d) => setState(
                                  () =>
                                      point = drag = normalize(d.localPosition),
                                ),
                                onPanUpdate: (d) => setState(
                                  () => point = normalize(d.localPosition),
                                ),
                                onPanEnd: (_) {
                                  final from = drag;
                                  if (from != null &&
                                      point != null &&
                                      point != from) {
                                    _add({
                                      'op': 'drag',
                                      'from_x': from.dx,
                                      'from_y': from.dy,
                                      'to_x': point!.dx,
                                      'to_y': point!.dy,
                                    });
                                  }
                                  drag = null;
                                },
                                onPanCancel: () => drag = null,
                                child: Stack(
                                  fit: StackFit.expand,
                                  children: [
                                    Image.memory(
                                      picture!,
                                      key: const Key('workbench-image'),
                                      gaplessPlayback: true,
                                      fit: BoxFit.fill,
                                    ),
                                    if (point case final p?)
                                      Positioned(
                                        left: p.dx * box.maxWidth - 9,
                                        top: p.dy * box.maxHeight - 9,
                                        child: IgnorePointer(
                                          child: Container(
                                            width: 18,
                                            height: 18,
                                            decoration: BoxDecoration(
                                              shape: BoxShape.circle,
                                              color: scheme.primary.withValues(
                                                alpha: .6,
                                              ),
                                              border: Border.all(
                                                color: Colors.white,
                                                width: 2,
                                              ),
                                              boxShadow: const [
                                                BoxShadow(
                                                  color: Colors.black38,
                                                  blurRadius: 4,
                                                ),
                                              ],
                                            ),
                                          ),
                                        ),
                                      ),
                                  ],
                                ),
                              ),
                            );
                          },
                        ),
                      ),
              ),
            ),
          ),
          const SizedBox(height: 10),
          Text(l.workbenchHint, style: Theme.of(context).textTheme.bodySmall),
          if (picture != null)
            Text(l.workbenchDrag, style: Theme.of(context).textTheme.bodySmall),
          if (receipt is Map)
            Row(
              children: [
                Expanded(
                  child: Text(
                    _receiptText(
                      context,
                      receipt,
                      result is Map ? result : null,
                    ),
                    style: TextStyle(
                      color: scheme.primary,
                      fontWeight: FontWeight.w600,
                    ),
                    maxLines: 2,
                    overflow: TextOverflow.ellipsis,
                  ),
                ),
                TextButton(
                  onPressed: () =>
                      DefaultTabController.of(context).animateTo(1),
                  child: Text(l.workbenchSeeResult),
                ),
              ],
            ),
          if (result is Map && result['screenshot_error'] != null)
            Text(
              result['screenshot_error']['message'].toString(),
              maxLines: 2,
              style: TextStyle(color: scheme.error),
            ),
        ],
      ),
    );
  }

  String _stepText(BuildContext context, _Object step) {
    final op = step['op'];
    final key = switch (op) {
      'nav' || 'shortcut' => 'key',
      'swipe' => 'direction',
      _ => null,
    };
    final action = key == null ? op : step[key] ?? op;
    final parts = [context.l10n.workbenchStepName(action.toString())];
    if (op == 'wait') return '${parts.first}  ${step['ms']} ms';
    for (final entry in step.entries) {
      if (entry.key == key || entry.key == 'op') continue;
      final v = entry.value;
      if (entry.key == 'chord' || entry.key == 'text') {
        parts.add(v.toString());
      } else if (v is num &&
          const {
            'x',
            'y',
            'from_x',
            'from_y',
            'to_x',
            'to_y',
            'distance',
          }.contains(entry.key)) {
        parts.add('${entry.key} ${(v * 100).toStringAsFixed(1)}%');
      } else {
        parts.add('${entry.key} $v');
      }
    }
    return parts.join('   ');
  }

  Widget _sequence(BuildContext context) {
    final l = context.l10n;
    final theme = Theme.of(context);
    final scheme = theme.colorScheme;
    Widget button(String label, _Object step) => ActionChip(
      key: ValueKey(
        "workbench-${step['op']}-${step['direction'] ?? step['key'] ?? step['button'] ?? step['count'] ?? step['dy'] ?? 'default'}",
      ),
      visualDensity: VisualDensity.compact,
      label: Text(label),
      onPressed: running == null ? () => _add(step) : null,
    );
    Widget swipe(String label, String direction) => button(label, {
      'op': 'swipe',
      'direction': direction,
      if (point != null) ...anchor,
    });
    Widget shortcut(String label, String key) =>
        button(label, {'op': 'shortcut', 'key': key});
    Widget input(String label, String op) => OutlinedButton(
      onPressed: running != null
          ? null
          : () {
              if (text.text.isEmpty) return;
              _add({
                'op': op,
                if (op == 'keys') 'chord': text.text else 'text': text.text,
              });
              text.clear();
            },
      child: Text(label),
    );
    Widget group(String title, List<Widget> actions) => Padding(
      padding: const EdgeInsets.only(bottom: 12),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Text(title, style: theme.textTheme.labelLarge),
          Wrap(spacing: 6, runSpacing: 0, children: actions),
        ],
      ),
    );
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        Expanded(
          child: ListView(
            padding: const EdgeInsets.all(16),
            children: [
              Wrap(
                spacing: 8,
                crossAxisAlignment: WrapCrossAlignment.center,
                children: [
                  button(l.workbenchTap, {'op': 'tap', ...anchor}),
                  button(l.workbenchWait, {'op': 'wait', 'ms': 350}),
                  if (point != null)
                    InputChip(
                      deleteIcon: const Icon(AppIcons.close, size: 16),
                      label: Text(
                        '${(point!.dx * 100).toStringAsFixed(1)}%  ·  ${(point!.dy * 100).toStringAsFixed(1)}%',
                      ),
                      onDeleted: () => setState(() => point = null),
                    ),
                ],
              ),
              const SizedBox(height: 10),
              group(l.workbenchPhone, [
                swipe(l.workbenchLeft, 'left'),
                swipe(l.workbenchRight, 'right'),
                swipe(l.workbenchUp, 'up'),
                swipe(l.workbenchDown, 'down'),
                button(l.workbenchBack, {'op': 'nav', 'key': 'back'}),
                button(l.workbenchHome, {'op': 'nav', 'key': 'home'}),
                button(l.workbenchRecent, {'op': 'nav', 'key': 'recents'}),
              ]),
              group(l.workbenchDesktop, [
                button(l.workbenchMove, {'op': 'move', ...anchor}),
                button(l.workbenchDouble, {'op': 'tap', 'count': 2, ...anchor}),
                button(l.workbenchRightClick, {
                  'op': 'tap',
                  'button': 'right',
                  ...anchor,
                }),
                button(l.workbenchScrollUp, {
                  'op': 'scroll',
                  'dy': -3,
                  ...anchor,
                }),
                button(l.workbenchScrollDown, {
                  'op': 'scroll',
                  'dy': 3,
                  ...anchor,
                }),
                shortcut(l.copy, 'copy'),
                shortcut(l.workbenchPaste, 'paste'),
                shortcut(l.workbenchSelectAll, 'select_all'),
                shortcut(l.workbenchSwitch, 'switch_window'),
                shortcut(l.workbenchUndo, 'undo'),
              ]),
              TextField(
                controller: text,
                decoration: InputDecoration(
                  labelText: l.workbenchInput,
                  hintText: 'primary+f',
                  border: const OutlineInputBorder(),
                  isDense: true,
                ),
              ),
              Wrap(
                spacing: 8,
                children: [
                  input(l.workbenchKey, 'keys'),
                  input(l.workbenchType, 'type'),
                ],
              ),
              const Divider(height: 22),
              Row(
                children: [
                  Expanded(
                    child: Text(
                      '${l.workbenchSteps}  ·  ${steps.length}/32',
                      style: theme.textTheme.titleSmall,
                    ),
                  ),
                  IconButton(
                    tooltip: l.workbenchEdit,
                    onPressed: running == null ? _edit : null,
                    icon: const Icon(AppIcons.edit, size: 17),
                  ),
                  IconButton(
                    tooltip: l.workbenchCopy,
                    onPressed: steps.isEmpty
                        ? null
                        : () => _copy(_pretty.convert(script)),
                    icon: const Icon(AppIcons.copy, size: 17),
                  ),
                  IconButton(
                    tooltip: l.workbenchClear,
                    onPressed: steps.isEmpty || running != null
                        ? null
                        : () => setState(steps.clear),
                    icon: const Icon(AppIcons.delete, size: 17),
                  ),
                ],
              ),
              for (final (i, step) in steps.indexed)
                Container(
                  padding: const EdgeInsetsDirectional.only(start: 10),
                  margin: const EdgeInsets.only(top: 4),
                  decoration: BoxDecoration(
                    color: scheme.surfaceContainerHighest,
                    borderRadius: BorderRadius.circular(10),
                  ),
                  child: Row(
                    children: [
                      Text(
                        '${i + 1}',
                        style: theme.textTheme.labelMedium?.copyWith(
                          color: scheme.primary,
                        ),
                      ),
                      const SizedBox(width: 10),
                      Expanded(
                        child: Text(
                          _stepText(context, step),
                          maxLines: 2,
                          overflow: TextOverflow.ellipsis,
                        ),
                      ),
                      if (i > 0)
                        IconButton(
                          tooltip: l.workbenchMoveStep,
                          onPressed: running == null
                              ? () => setState(() {
                                  steps.insert(i - 1, steps.removeAt(i));
                                })
                              : null,
                          icon: const Icon(AppIcons.chevronUp, size: 16),
                        ),
                      IconButton(
                        tooltip: l.delete,
                        onPressed: running == null
                            ? () => setState(() => steps.removeAt(i))
                            : null,
                        icon: const Icon(AppIcons.close, size: 16),
                      ),
                    ],
                  ),
                ),
              if (steps.isNotEmpty)
                Text(l.workbenchOutcome, style: theme.textTheme.bodySmall),
            ],
          ),
        ),
        Padding(
          padding: const EdgeInsets.fromLTRB(16, 8, 16, 16),
          child: LayoutBuilder(
            builder: (context, box) {
              final toggle = SwitchListTile.adaptive(
                contentPadding: EdgeInsets.zero,
                value: after,
                onChanged: running == null
                    ? (v) => setState(() => after = v)
                    : null,
                title: Text(
                  l.workbenchNewShot,
                  style: theme.textTheme.bodyMedium,
                ),
              );
              final run = FilledButton.icon(
                key: const Key('workbench-run'),
                onPressed: running != null || steps.isEmpty
                    ? null
                    : () => _execute('run_steps', {
                        ...script,
                        'capture': ?capture?['capture'],
                        'action_id':
                            'ui-${DateTime.now().microsecondsSinceEpoch}',
                      }),
                icon: const Icon(AppIcons.start, size: 18),
                label: Text('${l.workbenchRunSteps}  ·  ${steps.length}'),
              );
              if (box.maxWidth < 420) {
                return Column(
                  crossAxisAlignment: CrossAxisAlignment.stretch,
                  children: [toggle, run],
                );
              }
              return Row(
                children: [
                  Expanded(child: toggle),
                  const SizedBox(width: 14),
                  Expanded(child: run),
                ],
              );
            },
          ),
        ),
      ],
    );
  }
}

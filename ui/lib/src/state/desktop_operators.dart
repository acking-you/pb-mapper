import 'package:flutter/foundation.dart';

/// Positions belong to one display. Input feedback never carries text,
/// key names, window contents or credentials.
typedef AgentPoint = ({int x, int y, int width, int height});
typedef DesktopAgentActivity = ({
  int seq,
  int generation,
  int? participant,
  String kind,
  String source,
  int ageMs,
  AgentPoint? point,
});

typedef DesktopLimits = ({int total, int humans, int agents});

typedef DesktopOperator = ({
  int participant,
  bool agent,
  bool owner,
  bool connected,
  AgentPoint? point,
  DesktopAgentActivity? activity,
});

AgentPoint? _point(Map? data) => data == null
    ? null
    : (
        x: data['x'] as int,
        y: data['y'] as int,
        width: data['width'] as int,
        height: data['height'] as int,
      );

DesktopAgentActivity desktopActivity(Map data, int generation, int seq) => (
  seq: seq,
  generation: generation,
  participant: data['participant'] as int?,
  kind: data['kind'] as String,
  source: data['source'] as String,
  ageMs: data['age_ms'] as int,
  point: _point(data['position'] as Map?),
);

DesktopOperator _member(Map data, int generation) {
  final activity = data['activity'] as Map?;
  return (
    participant: data['participant'] as int,
    agent: data['kind'] == 'agent',
    owner: data['owner'] as bool,
    connected: data['connected'] as bool,
    point: _point(data['position'] as Map?),
    activity: activity == null
        ? null
        : desktopActivity(activity, generation, activity['seq'] as int),
  );
}

/// A viewer sees its own number if controlling. Only the serving device
/// receives the run identifier needed to revoke a numbered grant.
@immutable
class DesktopOperators {
  const DesktopOperators({
    this.seq = 0,
    this.generation = 0,
    this.run,
    this.me,
    required this.limits,
    required this.members,
  });

  factory DesktopOperators.fromJson(Map data, {int? seq, int generation = 0}) {
    final roster = data['roster'] as Map;
    final limits = roster['limits'] as Map;
    return DesktopOperators(
      seq: seq ?? roster['seq'] as int,
      generation: generation,
      run: data['run'] as String?,
      me: data['me'] as int?,
      limits: (
        total: limits['total'] as int,
        humans: limits['humans'] as int,
        agents: limits['agents'] as int,
      ),
      members: List.unmodifiable([
        for (final m in roster['operators'] as List)
          _member(m as Map, generation),
      ]),
    );
  }

  final int seq, generation;
  final String? run;
  final int? me;
  final DesktopLimits limits;
  final List<DesktopOperator> members;

  bool fits(DesktopLimits proposed) {
    final agents = members.where((m) => m.agent).length;
    return members.length <= proposed.total &&
        agents <= proposed.agents &&
        members.length - agents <= proposed.humans;
  }

  @override
  bool operator ==(Object other) =>
      other is DesktopOperators &&
      seq == other.seq &&
      generation == other.generation &&
      run == other.run &&
      me == other.me &&
      limits == other.limits &&
      listEquals(members, other.members);

  @override
  int get hashCode =>
      Object.hash(seq, generation, run, me, limits, Object.hashAll(members));
}

/// Returned to the local copy action only. Do not log or cache the grant.
@immutable
class DesktopGrant {
  const DesktopGrant(this.invitation, this.participant);
  final String invitation;
  final int? participant;
}

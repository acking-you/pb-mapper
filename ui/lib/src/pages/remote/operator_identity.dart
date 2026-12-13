import 'package:flutter/material.dart';
import 'package:pb_mapper_ui/l10n/app_localizations.dart';

import '../../state/desktop_operators.dart';
import '../../theme/app_icons.dart';

/// Every viewer gets the same ordered roster. Use the participant number
/// first and resolve palette collisions even after many earlier grants.
const _palette = [
  Color(0xFFB33474),
  Color(0xFF986019),
  Color(0xFF7146ED),
  Color(0xFF007A70),
  Color(0xFF1369C4),
  Color(0xFFB03F27),
  Color(0xFF397126),
  Color(0xFF754085),
];

Map<int, Color> operatorColors(List<DesktopOperator> members) {
  final result = <int, Color>{};
  for (final member in members) {
    var index = member.participant % _palette.length;
    for (
      var i = 1;
      i < _palette.length && result.containsValue(_palette[index]);
      i++
    ) {
      index = (index + 1) % _palette.length;
    }
    result[member.participant] = _palette[index];
  }
  return result;
}

String operatorName(AppLocalizations l10n, DesktopOperator member, {int? me}) {
  final id = member.participant;
  final name = member.agent
      ? 'Agent #$id'
      : member.owner
      ? l10n.operatorOwner(id)
      : l10n.operatorPerson(id);
  return id == me ? l10n.operatorSelf(name) : name;
}

IconData operatorIcon(DesktopOperator member) =>
    member.agent ? AppIcons.agent : AppIcons.control;

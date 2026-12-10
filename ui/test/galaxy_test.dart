import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';

import 'fake_pb_mapper_api.dart';
import 'support.dart';

void main() {
  testWidgets('a planet picked by keyboard opens its panel', (tester) async {
    final api = FakePbMapperApi(
      services: [fakeService(serviceKey: 'web')],
      serverServices: ['web'],
    );
    await pumpApp(tester, api);
    expect(find.byKey(const Key('galaxy-canvas')), findsOneWidget);

    // Focus the sky, then walk: this computer, then its first planet.
    await tester.tap(
      find.byKey(const Key('galaxy-canvas')),
      warnIfMissed: false,
    );
    await tester.pump();
    // The tap may have picked something already; start from a clean slate.
    if (find.byKey(const Key('galaxy-panel-close')).evaluate().isNotEmpty) {
      await tester.tap(find.byKey(const Key('galaxy-panel-close')));
      await settle(tester);
    }
    await tester.sendKeyEvent(LogicalKeyboardKey.arrowRight);
    await tester.sendKeyEvent(LogicalKeyboardKey.arrowRight);
    await tester.sendKeyEvent(LogicalKeyboardKey.enter);
    await settle(tester);

    expect(find.byKey(const Key('galaxy-toggle')), findsOneWidget);
    await tester.tap(find.byKey(const Key('galaxy-toggle')));
    await settle(tester);
    expect(api.calls, contains('unregisterService(web)'));
    await finish(tester);
  });
}

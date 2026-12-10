import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pb_mapper_ui/src/shell/app_scope.dart';

import 'fake_pb_mapper_api.dart';
import 'support.dart';

Future<void> _open(WidgetTester tester, FakePbMapperApi api) =>
    pumpApp(tester, api, page: AppPage.relay);

void main() {
  testWidgets('an administrator connects to a credential\'s service', (
    tester,
  ) async {
    // Nothing of the administrator's own: everything is credentials'.
    final api = FakePbMapperApi()..namespacedServices = [(3, 'cam')];
    await _open(tester, api);
    await tester.tap(find.byKey(const Key('connect-3/cam')));
    await settle(tester);
    expect(find.byKey(const Key('tunnel-namespace')), findsOneWidget);
    await tester.tap(find.byKey(const Key('tunnel-submit')));
    await settle(tester);
    expect(api.calls, ['connectService(cam@3)']);
    // The connection stands against that credential's service, not one of
    // the administrator's own of the same name.
    expect(find.byKey(const Key('connect-3/cam')), findsNothing);
    await finish(tester);

    // The other pages count it too: not "no services".
    await pumpApp(tester, api, page: AppPage.tunnels);
    expect(find.textContaining('credential #3'), findsOneWidget);
    await finish(tester);
  });
}

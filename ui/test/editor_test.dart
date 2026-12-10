import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pb_mapper_ui/src/shell/app_scope.dart';

import 'fake_pb_mapper_api.dart';
import 'support.dart';

Future<void> _openEditor(WidgetTester tester, FakePbMapperApi api) async {
  await pumpApp(tester, api, page: AppPage.tunnels);
  await tester.tap(find.byKey(const Key('new-tunnel')));
  await settle(tester);
}

void main() {
  // Every entry point defaults to LAN first, then direct, then the relay;
  // the tunnel form's share of it is direct, on until it is switched off.
  testWidgets('the tunnel form allows direct by default, and its switch makes '
      'a share relay-only', (tester) async {
    final api = FakePbMapperApi();
    await _openEditor(tester, api);
    await tester.enterText(find.byKey(const Key('tunnel-key')), 'mapped');
    await tester.tap(find.byKey(const Key('tunnel-more')));
    await settle(tester);
    await tester.ensureVisible(find.byKey(const Key('tunnel-direct')));
    await tester.tap(find.byKey(const Key('tunnel-direct')));
    await settle(tester);
    await tester.ensureVisible(find.byKey(const Key('tunnel-submit')));
    await tester.tap(find.byKey(const Key('tunnel-submit')));
    await settle(tester);
    expect(api.services.single.allowDirect, isFalse);
    await finish(tester);
  });
}

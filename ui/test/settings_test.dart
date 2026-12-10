import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pb_mapper_ui/src/shell/app_scope.dart';

import 'fake_pb_mapper_api.dart';
import 'support.dart';

Future<void> _open(WidgetTester tester, FakePbMapperApi api) =>
    pumpApp(tester, api, page: AppPage.settings);

void main() {
  testWidgets('saving checks the address, then writes it', (tester) async {
    final api = FakePbMapperApi();
    await _open(tester, api);
    await tester.enterText(find.byKey(const Key('settings-address')), 'nope');
    await tester.tap(find.byKey(const Key('settings-save')));
    await settle(tester);
    expect(api.calls, isEmpty);

    await tester.enterText(
      find.byKey(const Key('settings-address')),
      'relay.example:7666',
    );
    await tester.enterText(
      find.byKey(const Key('settings-credential')),
      'pbmt1_token',
    );
    await tester.tap(find.byKey(const Key('settings-save')));
    await settle(tester);
    expect(api.calls, ['updateConfig(relay.example:7666)']);
    expect(api.config.msgHeaderKey, 'pbmt1_token');
    await finish(tester);
  });
}

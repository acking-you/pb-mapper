import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pb_mapper_ui/src/common/setup_string.dart';
import 'package:pb_mapper_ui/src/ffi/pb_mapper_api.dart';

import 'fake_pb_mapper_api.dart';
import 'support.dart';

FakePbMapperApi _fresh() => FakePbMapperApi(
  config: const ConfigStatus(
    serverAddress: 'localhost:7666',
    keepAliveEnabled: true,
    msgHeaderKey: '',
  ),
);

void _clipboard(WidgetTester tester, Future<Object?> Function() read) {
  tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
    SystemChannels.platform,
    (call) async => call.method == 'Clipboard.getData' ? read() : null,
  );
  addTearDown(() {
    tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
      SystemChannels.platform,
      null,
    );
  });
}

String _field(WidgetTester tester, String name) =>
    tester.widget<TextField>(find.byKey(Key('setup-$name'))).controller!.text;

void main() {
  testWidgets('imports all options and saves only when continuing', (
    tester,
  ) async {
    final api = _fresh();
    final text = encodeSetupString(
      const SetupPayload(
        address: 'relay.example:7666',
        credential: 'pbmt1_test_credential',
        keepAlive: false,
        relayTransport: RelayTransport.quic,
      ),
    );
    _clipboard(tester, () async => {'text': '  $text\n'});
    await pumpApp(tester, api, needsSetup: true);
    await tester.tap(find.byKey(const Key('setup-import')));
    await settle(tester);

    expect(_field(tester, 'address'), 'relay.example:7666');
    expect(_field(tester, 'credential'), 'pbmt1_test_credential');
    expect(find.textContaining('QUIC · keep-alive off'), findsOneWidget);
    expect(api.calls, isEmpty);

    await tester.tap(find.byKey(const Key('setup-continue')));
    await settle(tester);
    expect(api.calls, ['updateConfig(relay.example:7666, quic)']);
    expect(api.config.msgHeaderKey, 'pbmt1_test_credential');
    expect(api.config.keepAliveEnabled, isFalse);
    expect(api.config.relayTransport, RelayTransport.quic);
    expect(find.byKey(const Key('setup-choose-share')), findsOneWidget);
    await finish(tester);
  });
}

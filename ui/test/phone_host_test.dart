import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pb_mapper_ui/l10n/app_localizations.dart';
import 'package:pb_mapper_ui/src/pages/remote/host_card.dart';
import 'package:pb_mapper_ui/src/shell/app_scope.dart';
import 'package:pb_mapper_ui/src/theme/glass.dart';

import 'fake_phone.dart';
import 'support.dart';

/// An Android phone as a host: its screen shared while its owner agrees in
/// Android's dialog, asked each time, on its one display, remembering
/// nothing; control only with the app's accessibility service.

Finder _key(String key) => find.byKey(Key(key));

/// Scrolls [finder] into view and taps it.
Future<void> _tapIn(WidgetTester tester, Finder finder) async {
  await tester.ensureVisible(finder);
  await tester.pump();
  await tester.tap(finder);
  await settle(tester);
}

const _phone = Size(360, 800);
final _android = TargetPlatformVariant.only(TargetPlatform.android);

Future<(FakePhoneApi, FakePhone)> _pump(
  WidgetTester tester, {
  int sdk = 34,
  bool accessibility = true,
  Locale locale = const Locale('en'),
  void Function(FakePhone phone)? before,
}) async {
  final api = FakePhoneApi(sdk: sdk, accessibility: accessibility);
  final phone = FakePhone(api.desktop)..install();
  before?.call(phone);
  await pumpApp(
    tester,
    api,
    page: AppPage.remote,
    size: _phone,
    locale: locale,
  );
  // Sharing the phone is a planet of its orbit.
  await openPlanet(tester, 'share');
  return (api, phone);
}

GlassSegmented<bool> _choice(WidgetTester tester, String key) =>
    tester.widget(_key(key));

AppLocalizations _l10n(String locale) => lookupAppLocalizations(Locale(locale));

void main() {
  testWidgets(
    'a phone shares its screen once Android agrees, on its one display under '
    'its own name, remembering nothing, and asks once a run to notify',
    (tester) async {
      final (api, phone) = await _pump(
        tester,
        before: (phone) => phone
          ..notifications = false
          ..grantNotifications = false,
      );
      // No display to pick, no service to set up, no Mac's permission rows.
      expect(_key('host-enable'), findsOneWidget);
      expect(find.byType(SetupSteps), findsNothing);
      expect(_key('host-display'), findsNothing);
      expect(_key('host-enable-ordinary'), findsNothing);
      expect(_key('host-permissions'), findsNothing);
      expect(_key('host-accessibility-off'), findsNothing);
      // With the accessibility service on, control by default.
      expect(_choice(tester, 'phone-host-control').selected, isTrue);

      await _tapIn(tester, _key('host-enable'));
      // Rust refuses a host without the consent: this one started after it.
      expect(phone.calls, contains('startSharing'));
      expect(api.desktop.argsOf('host_start').single, {
        'service': FakePhoneDesktop.service,
        'display_id': 0,
        'allow_control': true,
        'relay_only': false,
        'privileged': false,
        'remember': false,
        'auto_start': false,
        'background': false,
      });
      // Under no name: Rust gives the phone its own, from the identity
      // the host starts with.
      expect(api.desktop.askedService, '');
      expect(api.desktop.ops, isNot(contains('host_enable')));
      expect(api.desktop.trust.saved, isNull);
      expect(phone.calls.where((c) => c == 'requestNotifications'), [
        'requestNotifications',
      ]);

      // Shared: the invitation and who may control, nothing of a desktop's.
      expect(_key('host-stop'), findsOneWidget);
      expect(_key('host-copy'), findsOneWidget);
      expect(_key('host-display'), findsNothing);
      expect(_key('host-battery-hint'), findsNothing);
      await _tapIn(tester, _key('host-more'));
      expect(_key('host-rename'), findsOneWidget);
      expect(_key('host-revoke'), findsOneWidget);
      expect(_key('host-helper-install'), findsNothing);
      // The button that opened the menu closes it.
      await _tapIn(tester, _key('host-more'));
      expect(_key('host-revoke'), findsNothing);
      expect(tester.takeException(), isNull);

      // Stopped, Rust ends the screen share with the host; sharing again
      // asks Android again, but not again to notify.
      await _tapIn(tester, _key('host-stop'));
      expect(api.desktop.sharing, isFalse);
      expect(_key('host-enable'), findsOneWidget);
      await _tapIn(tester, _key('host-enable'));
      expect(phone.calls.where((c) => c == 'startSharing'), hasLength(2));
      expect(api.desktop.argsOf('host_start'), hasLength(2));
      expect(phone.calls.where((c) => c == 'requestNotifications'), [
        'requestNotifications',
      ]);
      await finish(tester);
    },
    variant: _android,
  );

  testWidgets(
    "revoking a phone's invitation stops the share and says the agents' "
    'invitation goes with it',
    (tester) async {
      final (api, _) = await _pump(tester);
      await _tapIn(tester, _key('host-enable'));
      expect(api.desktop.sharing, isTrue);
      await _tapIn(tester, _key('host-more'));
      await _tapIn(tester, _key('host-revoke'));
      // The screen's identity and the agents' are both replaced.
      expect(find.text(_l10n('en').phoneRevokeConfirmBody), findsOneWidget);
      await tester.tap(_key('confirm-destructive'));
      await settle(tester);
      expect(api.desktop.ops, contains('trust_revoke'));
      expect(api.desktop.sharing, isFalse);
      expect(_key('host-enable'), findsOneWidget);
      await finish(tester);
    },
    variant: _android,
  );
}

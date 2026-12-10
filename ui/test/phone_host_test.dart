import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pb_mapper_ui/l10n/app_localizations.dart';
import 'package:pb_mapper_ui/src/pages/remote/host_card.dart';
import 'package:pb_mapper_ui/src/shell/app_scope.dart';
import 'package:pb_mapper_ui/src/state/desktop_store.dart';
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
      await tester.sendKeyEvent(LogicalKeyboardKey.escape);
      await settle(tester);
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
    'declined in Android’s dialog, nothing starts and nothing is an error',
    (tester) async {
      final (api, phone) = await _pump(
        tester,
        before: (phone) => phone.allowSharing = false,
      );
      await _tapIn(tester, _key('host-enable'));
      expect(phone.calls, contains('startSharing'));
      expect(api.desktop.ops, isNot(contains('host_start')));
      expect(_key('phone-share-declined'), findsOneWidget);
      expect(_key('host-error'), findsNothing);

      // Asked again and allowed, it shares, and the quiet line goes.
      phone.allowSharing = true;
      await _tapIn(tester, _key('host-enable'));
      expect(_key('host-stop'), findsOneWidget);
      expect(_key('phone-share-declined'), findsNothing);
      await finish(tester);
    },
    variant: _android,
  );

  testWidgets(
    'a host that fails after Android agreed gives the consent back and says '
    'why',
    (tester) async {
      final (api, phone) = await _pump(tester);
      api.desktop.failNext('host_start', 'IO');
      await _tapIn(tester, _key('host-enable'));
      expect(phone.calls, containsAllInOrder(['startSharing', 'stopSharing']));
      expect(api.desktop.sharing, isFalse);
      expect(_key('host-error'), findsOneWidget);
      expect(_key('host-enable'), findsOneWidget);
      expect(_key('host-stop'), findsNothing);

      // Android took the consent back before the host started: Rust's
      // PERMISSION_MISSING, in the phone's words.
      phone.attaches = false;
      await _tapIn(tester, _key('host-enable'));
      expect(api.desktop.argsOf('host_start'), hasLength(2));
      expect(
        find.text(_l10n('en').phoneSharePermissionMissing),
        findsOneWidget,
      );
      await finish(tester);
    },
    variant: _android,
  );

  testWidgets(
    'without the accessibility service a phone is watched, not controlled, '
    'and its card leads to the setting; turned on, control may be allowed',
    (tester) async {
      // A phone's width in Chinese, with every notice the card can show.
      final (api, phone) = await _pump(
        tester,
        accessibility: false,
        locale: const Locale('zh'),
        before: (phone) => phone.batteryUnrestricted = false,
      );
      final l10n = _l10n('zh');
      var choice = _choice(tester, 'phone-host-control');
      expect(choice.selected, isFalse);
      expect(choice.segments.last.enabled, isFalse);
      expect(_key('host-accessibility-off'), findsOneWidget);
      await _tapIn(tester, _key('host-accessibility-open'));
      await _tapIn(tester, _key('host-accessibility-app-info'));
      expect(phone.calls, containsAllInOrder(['accessibility', 'appInfo']));
      expect(tester.takeException(), isNull);

      await _tapIn(tester, _key('host-enable'));
      expect(api.desktop.argsOf('host_start').single['allow_control'], isFalse);
      choice = _choice(tester, 'host-permission');
      expect(choice.selected, isFalse);
      expect(choice.segments.last.enabled, isFalse);
      expect(_key('host-accessibility-off'), findsOneWidget);
      expect(_key('host-battery-hint'), findsOneWidget);
      expect(tester.takeException(), isNull);

      // Turned on in Settings: back in the app, control may be allowed.
      api.desktop.accessibility = true;
      tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
      tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
      await settle(tester);
      expect(_key('host-accessibility-off'), findsNothing);
      await _tapIn(
        tester,
        find.descendant(
          of: _key('host-permission'),
          matching: find.text(l10n.hostPermissionControl),
        ),
      );
      expect(api.desktop.argsOf('host_permission').single, {
        'allow_control': true,
      });
      await finish(tester);
    },
    variant: _android,
  );

  testWidgets(
    'a share the owner or Android ends brings the setup back, with no error',
    (tester) async {
      final (api, _) = await _pump(tester);
      await _tapIn(tester, _key('host-enable'));
      expect(_key('host-stop'), findsOneWidget);

      api.desktop.endShare();
      await settle(tester);
      expect(_key('host-stop'), findsNothing);
      expect(_key('host-enable'), findsOneWidget);
      expect(_key('host-error'), findsNothing);
      await finish(tester);
    },
    variant: _android,
  );

  testWidgets(
    'while Android may cut a shared phone off asleep, a hint asks to let it '
    'run, and once dismissed stays away for the run',
    (tester) async {
      final (_, phone) = await _pump(
        tester,
        before: (phone) => phone
          ..batteryUnrestricted = false
          ..grantBattery = false,
      );
      await _tapIn(tester, _key('host-enable'));
      expect(_key('host-battery-hint'), findsOneWidget);

      // Android's dialog, declined: the hint stays.
      await _tapIn(tester, _key('host-battery-allow'));
      expect(phone.calls, contains('requestBatteryExemption'));
      expect(_key('host-battery-hint'), findsOneWidget);

      // Dismissed, it stays away, the next share too.
      await _tapIn(tester, _key('host-battery-dismiss'));
      expect(_key('host-battery-hint'), findsNothing);
      await _tapIn(tester, _key('host-stop'));
      await _tapIn(tester, _key('host-enable'));
      expect(_key('host-stop'), findsOneWidget);
      expect(_key('host-battery-hint'), findsNothing);
      await finish(tester);

      // Allowed in Android's dialog, it goes.
      final (_, granting) = await _pump(
        tester,
        before: (phone) => phone.batteryUnrestricted = false,
      );
      await _tapIn(tester, _key('host-enable'));
      await _tapIn(tester, _key('host-battery-allow'));
      expect(granting.calls, contains('requestBatteryExemption'));
      expect(_key('host-battery-hint'), findsNothing);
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

  testWidgets(
    'below Android 11 the phone says it cannot share, and asks no more',
    (tester) async {
      final (api, phone) = await _pump(tester, sdk: 29);
      expect(_key('host-enable'), findsNothing);
      expect(find.text(_l10n('en').remoteAndroidHostNote), findsOneWidget);
      List<String> hostOps() => [
        for (final op in api.desktop.ops)
          if (!op.startsWith('computer_use')) op,
      ];
      final asked = hostOps();
      await tester.pump(const Duration(seconds: 60));
      expect(hostOps(), asked);
      expect(phone.calls, isEmpty);
      await finish(tester);
    },
    variant: _android,
  );

  testWidgets('the vault is unlocked before the phone asks Android to share', (
    tester,
  ) async {
    final api = FakePhoneDesktop(accessibility: true);
    final phone = FakePhone(api)..install();
    List<String>? askedAtUnlock;
    final store = DesktopStore(
      api,
      unlockVault: () async => askedAtUnlock = [...phone.calls],
    );
    final page = store.demand(DesktopDemand.page);
    await tester.pump();
    await tester.pump();
    expect(store.hostView.value.phone, isTrue);
    expect(store.hostView.value.backgroundService, isFalse);

    final outcome = await store.sharePhone(allowControl: true);
    expect(outcome, PhoneShare.shared);
    expect(askedAtUnlock, isEmpty);
    expect(phone.calls, contains('startSharing'));
    expect(store.hostView.value.sharing, isTrue);
    expect(store.hostView.value.displays.single.id, 0);
    page.dispose();
    store.dispose();
  });
}

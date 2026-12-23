import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pb_mapper_ui/src/ffi/desktop_api.dart';
import 'package:pb_mapper_ui/src/pages/remote/remote_page.dart';
import 'package:pb_mapper_ui/src/pages/remote/viewer/viewer_screen.dart';
import 'package:pb_mapper_ui/src/shell/app_scope.dart';
import 'package:pb_mapper_ui/src/state/remote_computers.dart';
import 'package:pb_mapper_ui/src/widgets/status.dart';

import 'fake_desktop_api.dart';
import 'fake_pb_mapper_api.dart';
import 'fake_remote_computer_vault.dart';
import 'support.dart';

/// A host whose permission change can be held in flight: the store is busy
/// with it.
class _HostDesktop extends FakeDesktopApi {
  Completer<void>? holdPermission;

  @override
  Future<void> allowControl(bool allow) async {
    await holdPermission?.future;
    return super.allowControl(allow);
  }
}

class _Api extends FakePbMapperApi {
  final _host = _HostDesktop();

  @override
  _HostDesktop get desktop => _host;
}

Finder _key(String key) => find.byKey(Key(key));

/// The editable text inside the field [field] finds.
EditableText _editable(WidgetTester tester, Finder field) =>
    tester.widget<EditableText>(
      find.descendant(of: field, matching: find.byType(EditableText)),
    );

/// Scrolls [finder] into view and taps it, without waiting for anything
/// else to settle.
Future<void> _tapIn(WidgetTester tester, Finder finder) async {
  await tester.ensureVisible(finder);
  await tester.pump();
  await tester.tap(finder);
}

void main() {
  testWidgets(
    'an invitation is recognised before connecting, never shown in full, '
    'and connects from the keyboard',
    (tester) async {
      final api = FakePbMapperApi();
      final vault = FakeRemoteComputerVault()
        ..records.add(
          const RemoteComputer(
            id: '0123456789abcdef0123456789abcdef',
            name: 'Lab',
            service: 'desktop:lab',
            fingerprint: 'FFFF-0000-FFFF-0000',
            relay: 'localhost:7666',
            namespace: 0,
          ),
        );
      await pumpApp(tester, api, page: AppPage.tunnels, vault: vault);
      await tester.tap(_key('nav-remote'));
      await settle(tester);
      // Adding is a planet of this device's orbit.
      await openPlanet(tester, 'add');
      expect(_editable(tester, _key('add-invite')).focusNode.hasFocus, isTrue);

      // A setup string is refused for what it is, and nothing connects.
      await tester.enterText(_key('add-invite'), 'pbmt1_not-an-invitation');
      await tester.pump(const Duration(milliseconds: 300));
      await settle(tester);
      expect(find.textContaining('pb-mapper setup string'), findsOneWidget);
      expect(
        tester.widget<FilledButton>(_key('add-connect')).onPressed,
        isNull,
      );

      const invitation = 'pbd1.office-pc.SECRET-TOKEN-0123';
      await tester.enterText(_key('add-invite'), invitation);
      await tester.pump(const Duration(milliseconds: 300));
      await settle(tester);
      expect(find.text('desktop:office-pc'), findsOneWidget);
      expect(find.textContaining('AB12-CD34-EF56-7890'), findsOneWidget);
      expect(find.textContaining('SECRET-TOKEN'), findsNothing);
      expect(tester.widget<SwitchListTile>(_key('add-remember')).value, isTrue);

      // Recognition moves to the name, selected so typing replaces it, and
      // Enter there connects.
      final name = _editable(tester, _key('add-name'));
      expect(name.focusNode.hasFocus, isTrue);
      expect(
        name.controller.selection,
        const TextSelection(baseOffset: 0, extentOffset: 'office-pc'.length),
      );
      await tester.testTextInput.receiveAction(TextInputAction.done);
      // The viewer's Connecting spinner never settles.
      for (var i = 0; i < 6; i++) {
        await tester.pump(const Duration(milliseconds: 50));
      }
      expect(api.desktop.argsOf('connect').single['invitation'], invitation);
      // The form's default path, with the SDK's and the CLI's: direct first.
      expect(api.desktop.argsOf('connect').single['relay_only'], isFalse);
      final desktop = AppScope.of(
        tester.element(find.byType(RemoteViewerScreen)),
      ).store.desktop;
      final session = desktop.session.value;
      expect(session.target?.computerId, matches(RegExp(r'^[0-9a-f]{32}$')));
      expect(session.phase, DesktopPhase.connecting);
      expect(find.byType(RemotePage), findsNothing);
      // Nothing is remembered before the first picture.
      expect(vault.ops, isNot(contains('remember')));
      await finish(tester);
    },
  );

  testWidgets(
    'one button opens control, agents, files, the clipboard and SSH, and '
    'nothing opens beside a share its owner did not open it for',
    (tester) async {
      var api = _Api();
      api.desktop.computerUse.supportAll();
      await pumpApp(tester, api, page: AppPage.remote);
      await openPlanet(tester, 'share');
      await _tapIn(tester, _key('host-enable'));
      await settle(tester);
      // From this app, which is what carries the rest.
      final start = api.desktop.argsOf('host_start').single;
      expect(start['background'], isFalse);
      expect(start['allow_control'], isTrue);
      expect(api.desktop.argsOf('computer_use_set_host').single, {
        'enabled': true,
        'shell': true,
        'files': true,
      });
      expect(api.desktop.argsOf('exchange_enable').single['ssh'], isTrue);
      final store = AppScope.of(
        tester.element(find.byType(RemotePage)),
      ).store.desktop;
      expect(store.hostExchange.active, isTrue);
      expect(store.sharing.clipboard, isTrue);

      // SSH and the clipboard withheld leave the files; without control
      // nothing is left.
      unawaited(store.sharing.set(ssh: false, clipboard: false));
      await settle(tester);
      final withheld = api.desktop.argsOf('exchange_enable').last;
      expect(withheld['ssh'], isFalse);
      expect(withheld['clipboard'], isFalse);
      expect(store.hostExchange.active, isTrue);
      await _tapIn(tester, _key('host-tile-control'));
      await settle(tester);
      expect(store.hostExchange.active, isFalse);
      await finish(tester);

      // Shared before this was a choice: it opens nothing by itself.
      api = _Api();
      api.desktop
        ..hostSnapshot = viewedHost(controlling: true)
        ..computerUse.supportAll();
      await pumpApp(tester, api, page: AppPage.remote);
      await openPlanet(tester, 'share');
      expect(api.desktop.ops, isNot(contains('exchange_enable')));
      expect(api.desktop.ops, isNot(contains('computer_use_set_host')));
      await _tapIn(tester, _key('host-tiles-all'));
      await settle(tester);
      expect(api.desktop.ops, contains('exchange_enable'));
      expect(api.desktop.ops, contains('computer_use_set_host'));
      await finish(tester);
    },
  );

  testWidgets(
    "the service's grant is revoked before this app shares in its place, "
    'and its ordinary link stays view-only',
    (tester) async {
      final api = _Api();
      api.desktop
        ..hostSnapshot = const DesktopHostSnapshot(
          background: DesktopBackground(
            configured: true,
            enabled: true,
            service: 'desktop:studio',
            paired: true,
            invitation: 'pbd1.studio.SECRET',
            allowControl: true,
            displayId: 1,
            host: DesktopHostStatus(controlAllowed: true),
          ),
        )
        ..computerUse.supportAll();
      await pumpApp(tester, api, page: AppPage.remote);
      await openPlanet(tester, 'share');
      await _tapIn(tester, _key('host-share-from-app'));
      await settle(tester);
      expect(api.desktop.ops, isNot(contains('trust_revoke')));
      await tester.tap(_key('confirm-destructive'));
      await settle(tester);
      final ops = api.desktop.ops;
      expect(ops.indexOf('trust_revoke'), isNonNegative);
      expect(ops.indexOf('trust_revoke'), lessThan(ops.indexOf('host_start')));
      expect(api.desktop.argsOf('host_start').single['background'], isFalse);
      expect(api.desktop.argsOf('host_start').single['paired'], isTrue);
      await finish(tester);
    },
  );

  testWidgets(
    'the background service stays a choice, Stop works while busy, and '
    'helper maintenance stays reachable',
    (tester) async {
      // An installed helper of an older protocol: handing the desktop to
      // the service reinstalls it too (D2).
      var api = _Api();
      api.desktop.available = const DesktopCapabilities(
        host: true,
        displays: [DesktopDisplay(1, 'Display 1', 1920, 1080)],
        helper: DesktopHelper(installed: true, updateRequired: true),
      );
      await pumpApp(tester, api, page: AppPage.remote);
      // Sharing is a planet of this device's orbit, and says what it does.
      await tester.tap(_key('remote-orb'));
      await settle(tester);
      expect(find.text('Not sharing'), findsOneWidget);
      await tester.tap(_key('orbit-share'));
      await settle(tester);
      await _tapIn(tester, _key('host-enable-service'));
      await settle(tester);
      final enable = api.desktop.argsOf('host_enable').single;
      expect(enable['service'], startsWith('desktop:'));
      expect(enable['display_id'], 1);
      expect(enable['allow_control'], isTrue);
      expect(api.desktop.hostSnapshot.background?.enabled, isTrue);
      expect(_key('host-enable'), findsNothing);
      // The service carries the screen and control alone.
      expect(api.desktop.ops, isNot(contains('exchange_enable')));

      // Allowing control waits its turn; Stop never waits behind it.
      await _tapIn(tester, _key('host-tile-control'));
      await settle(tester);
      final hold = api.desktop.holdPermission = Completer<void>();
      await _tapIn(tester, _key('host-tile-control'));
      await tester.pump();
      await _tapIn(tester, _key('host-stop'));
      await tester.pump();
      expect(api.desktop.ops, contains('host_stop'));
      expect(api.desktop.argsOf('host_permission'), [
        {'allow_control': false},
      ]);
      hold.complete();
      await settle(tester);
      expect(api.desktop.argsOf('host_permission'), [
        {'allow_control': false},
        {'allow_control': true},
      ]);
      await finish(tester);

      // A grant cached while service management is lost: the helper's
      // maintenance is reachable without stopping first, and Stop works.
      api = _Api();
      api.desktop.available = const DesktopCapabilities(
        host: true,
        displays: [DesktopDisplay(1, 'Display 1', 1920, 1080)],
        helper: DesktopHelper(
          installed: true,
          running: true,
          authorized: true,
          identityVerified: true,
        ),
      );
      api.desktop.hostSnapshot = const DesktopHostSnapshot(
        background: DesktopBackground(
          configured: true,
          enabled: true,
          autoStart: true,
          invitation: FakeDesktopApi.backgroundInvitation,
          message: 'Management connection lost',
        ),
      );
      await pumpApp(tester, api, page: AppPage.remote);
      await openPlanet(tester, 'share');
      await _tapIn(tester, _key('host-more'));
      await settle(tester);
      expect(_key('host-helper-uninstall'), findsOneWidget);
      await _tapIn(tester, _key('host-helper-disable'));
      await settle(tester);
      expect(api.desktop.argsOf('helper_action'), [
        {'action': 'disable'},
      ]);
      await _tapIn(tester, _key('host-stop'));
      await settle(tester);
      final background = api.desktop.hostSnapshot.background;
      expect(api.desktop.hostSnapshot.host, isNull);
      expect(background?.configured, isTrue);
      expect(background?.enabled, isFalse);
      expect(background?.autoStart, isFalse);
      await finish(tester);

      // On a phone-sized window: control by default, and sharing shows on
      // Remote's bar entry from every page until it stops.
      api = _Api();
      await pumpApp(
        tester,
        api,
        page: AppPage.tunnels,
        size: const Size(390, 844),
      );
      final sharingDot = find.descendant(
        of: _key('nav-remote'),
        matching: find.byType(StatusDot),
      );
      expect(sharingDot, findsNothing);
      await tester.tap(_key('nav-remote'));
      await settle(tester);
      await openPlanet(tester, 'share');
      await _tapIn(tester, _key('host-enable'));
      await settle(tester);
      expect(api.desktop.hostSnapshot.host?.controlAllowed, isTrue);
      expect(tester.takeException(), isNull);
      await tester.tap(_key('orbit-panel-close'));
      await settle(tester);
      // The orb wears its ring while the device is shared.
      expect(_key('remote-orb-sharing'), findsOneWidget);
      await tester.tap(_key('nav-tunnels'));
      await settle(tester);
      expect(sharingDot, findsOneWidget);
      await tester.tap(_key('nav-remote'));
      await settle(tester);
      await openPlanet(tester, 'share');
      await _tapIn(tester, _key('host-stop'));
      await settle(tester);
      expect(api.desktop.hostSnapshot.host, isNull);
      expect(sharingDot, findsNothing);
      await finish(tester);
    },
  );
}

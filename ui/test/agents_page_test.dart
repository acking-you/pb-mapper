import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pb_mapper_ui/src/ffi/desktop_api.dart';
import 'package:pb_mapper_ui/src/pages/remote/agents/phone_settings.dart';
import 'package:pb_mapper_ui/src/pages/remote/remote_page.dart';
import 'package:pb_mapper_ui/src/shell/app_scope.dart';
import 'package:pb_mapper_ui/src/state/remote_computers.dart';
import 'package:pb_mapper_ui/src/state/viewer_prefs.dart';
import 'package:toastification/toastification.dart' show toastification;

import 'fake_computer_use.dart';
import 'fake_desktop_api.dart';
import 'fake_pb_mapper_api.dart';
import 'fake_remote_computer_vault.dart';
import 'support.dart';

Finder _key(String key) => find.byKey(Key(key));

/// Tall enough that the whole Remote page, AI agents and all, is laid out.
const _tall = Size(1280, 2600);

/// What the app puts on the clipboard, in order.
List<String> _clipboard(WidgetTester tester) {
  final copied = <String>[];
  final messenger = tester.binding.defaultBinaryMessenger;
  messenger.setMockMethodCallHandler(SystemChannels.platform, (call) async {
    if (call.method == 'Clipboard.setData') {
      copied.add((call.arguments as Map)['text'] as String);
    }
    return null;
  });
  addTearDown(
    () => messenger.setMockMethodCallHandler(SystemChannels.platform, null),
  );
  return copied;
}

/// The words [finder] holds.
String _text(WidgetTester tester, Finder finder) =>
    tester.widget<Text>(finder).data ?? '';

Future<void> _tap(WidgetTester tester, String key) async {
  await tester.ensureVisible(_key(key));
  await tester.pump();
  await tester.tap(_key(key));
  await settle(tester);
}

void main() {
  testWidgets('turning agent access on shows where agents connect, with the '
      'token masked, and every snippet copies the token', (tester) async {
    final api = FakePbMapperApi();
    api.desktop.computerUse.supportAll();
    final copied = _clipboard(tester);
    await pumpApp(tester, api, page: AppPage.remote, size: _tall);
    expect(_key('agents-section'), findsOneWidget);
    expect(_key('agents-connect'), findsNothing);

    await _tap(tester, 'agents-access-switch');
    expect(api.desktop.argsOf('computer_use_set_gateway'), [
      {'enabled': true},
    ]);
    expect(_text(tester, _key('agents-mcp-url')), 'http://127.0.0.1:47391/mcp');
    expect(_text(tester, _key('agents-rest-url')), 'http://127.0.0.1:47391/v1');
    final first = api.desktop.computerUse.token;
    expect(find.textContaining(first), findsNothing);
    await _tap(tester, 'agents-token-show');
    expect(_text(tester, _key('agents-token')), first);
    // A new token, after asking: the one shown is the new one.
    await _tap(tester, 'agents-token-reset');
    await _tap(tester, 'confirm-destructive');
    expect(api.desktop.ops, contains('computer_use_reset_token'));
    final token = api.desktop.computerUse.token;
    expect(token, isNot(first));
    expect(_text(tester, _key('agents-token')), token);
    await _tap(tester, 'agents-token-show');
    expect(find.textContaining(token), findsNothing);

    await _tap(tester, 'agents-connect');
    expect(_key('agents-connect-panel'), findsOneWidget);
    const mcp = 'http://127.0.0.1:47391/mcp';
    final claude = _text(tester, _key('agents-snippet-claude-text'));
    expect(claude, isNot(contains(token)));
    await _tap(tester, 'agents-snippet-claude-copy');
    // For every project of this user, not only the terminal's folder.
    expect(
      copied.last,
      'claude mcp add --transport http --scope user pb-mapper $mcp '
      '--header "Authorization: Bearer $token"',
    );
    await _tap(tester, 'agents-snippet-mcp-copy');
    expect((jsonDecode(copied.last) as Map)['mcpServers'], {
      'pb-mapper': {
        'type': 'http',
        'url': mcp,
        'headers': {'Authorization': 'Bearer $token'},
      },
    });
    await _tap(tester, 'agents-snippet-rest-copy');
    expect(copied.last, contains('http://127.0.0.1:47391/v1/computers'));
    expect(copied.last, contains('Bearer $token'));
    // Shown only on request.
    await _tap(tester, 'agents-snippets-reveal');
    expect(_text(tester, _key('agents-snippet-rest-text')), contains(token));
    await finish(tester);
  });

  testWidgets('a port another program holds is said where the port is, and '
      'another one works', (tester) async {
    final api = FakePbMapperApi();
    api.desktop.computerUse
      ..supportAll()
      ..portsInUse.add(47391);
    await pumpApp(tester, api, page: AppPage.remote, size: _tall);
    await _tap(tester, 'agents-access-switch');
    expect(find.text('Port 47391 is in use'), findsOneWidget);
    expect(tester.widget<Switch>(_key('agents-access-switch')).value, isFalse);
    // The port is under More options, which open to show it.
    await tester.enterText(_key('agents-port'), '47400');
    await _tap(tester, 'agents-port-apply');
    expect(api.desktop.argsOf('computer_use_set_gateway').last, {
      'enabled': false,
      'port': 47400,
    });
    await _tap(tester, 'agents-access-switch');
    expect(_text(tester, _key('agents-mcp-url')), 'http://127.0.0.1:47400/mcp');
    await finish(tester);
  });

  testWidgets('a port found taken at start says to reset the token, and its '
      'options fold', (tester) async {
    final api = FakePbMapperApi();
    api.desktop.computerUse
      ..supportAll()
      ..gatewayEnabled = true
      ..portsInUse.add(47391);
    await pumpApp(tester, api, page: AppPage.remote, size: _tall);
    expect(
      _text(tester, _key('agents-access-error')),
      "Couldn't start: Port 47391 is in use",
    );
    // Agents set up for this port may have sent the token to that program.
    expect(
      _text(tester, _key('agents-access-error-hint')),
      contains('reset the token'),
    );
    // The port is shown, and stays the owner's to fold away.
    expect(_key('agents-port'), findsOneWidget);
    await _tap(tester, 'agents-access-more');
    expect(_key('agents-port'), findsNothing);
    await _tap(tester, 'agents-access-more');
    await tester.enterText(_key('agents-port'), '47400');
    await _tap(tester, 'agents-port-apply');
    expect(_key('agents-access-error'), findsNothing);
    expect(_text(tester, _key('agents-mcp-url')), 'http://127.0.0.1:47400/mcp');
    await finish(tester);
  });

  testWidgets('agents wait for this computer to be shared with control, and '
      'the card offers what lets them in', (tester) async {
    // Not shared: this app shares the desktop itself, with control.
    var api = FakePbMapperApi();
    api.desktop.computerUse
      ..supportAll()
      ..hostEnabled = true;
    final copied = _clipboard(tester);
    await pumpApp(tester, api, page: AppPage.remote, size: _tall);
    Finder within(String key, String text) =>
        find.descendant(of: _key(key), matching: find.textContaining(text));
    expect(within('agents-host-blocked', "isn't shared"), findsOneWidget);
    expect(within('agents-host-state', 'Waiting'), findsOneWidget);
    // A share that fails says so where it was asked, and stays to be tried.
    api.desktop.failNext('host_start', 'TIMEOUT');
    await _tap(tester, 'agents-share');
    expect(find.text("Couldn't share this computer"), findsOneWidget);
    expect(_key('agents-host-blocked'), findsOneWidget);
    await _tap(tester, 'agents-share');
    final start = api.desktop.argsOf('host_start').last;
    expect(start['background'], isFalse);
    expect(start['allow_control'], isTrue);
    expect(_key('agents-host-blocked'), findsNothing);
    expect(within('agents-host-state', 'On'), findsOneWidget);
    // Its invitation is never shown whole; Copy takes all of it.
    expect(_text(tester, _key('agents-host-invite')), startsWith('pbc1·'));
    expect(find.textContaining('SECRET-AGENT-TOKEN'), findsNothing);
    await _tap(tester, 'agents-host-copy');
    expect(copied.last, startsWith('pbc1.'));
    expect(copied.last, contains('SECRET-AGENT-TOKEN'));
    await finish(tester);

    // Shared view-only: allowing control lets them in.
    api = FakePbMapperApi();
    api.desktop
      ..hostSnapshot = const DesktopHostSnapshot(
        host: DesktopHostStatus(service: 'desktop:studio'),
      )
      ..computerUse.supportAll()
      ..computerUse.hostEnabled = true;
    await pumpApp(tester, api, page: AppPage.remote, size: _tall);
    expect(within('agents-host-blocked', 'view-only'), findsOneWidget);
    await _tap(tester, 'agents-allow-control');
    expect(api.desktop.argsOf('host_permission'), [
      {'allow_control': true},
    ]);
    expect(_key('agents-host-blocked'), findsNothing);
    expect(within('agents-host-state', 'On'), findsOneWidget);
    await finish(tester);

    // A computer that cannot share at all says why in the host's own
    // words: there is no permission to grant, and nothing to press.
    api = FakePbMapperApi();
    api.desktop
      ..available = const DesktopCapabilities(
        host: false,
        reason: 'media_foundation_missing',
      )
      ..computerUse.supportAll()
      ..computerUse.hostEnabled = true;
    await pumpApp(tester, api, page: AppPage.remote, size: _tall);
    expect(within('agents-host-blocked', 'Media Foundation'), findsOneWidget);
    expect(within('agents-host-blocked', 'permissions'), findsNothing);
    expect(_key('agents-share'), findsNothing);
    await finish(tester);

    // Shared by the background service, which holds the desktop while it
    // has a grant: after asking, that grant is revoked and this app shares
    // it instead.
    api = FakePbMapperApi();
    api.desktop
      ..hostSnapshot = const DesktopHostSnapshot(
        background: DesktopBackground(
          configured: true,
          enabled: true,
          service: 'desktop:studio',
          invitation: 'pbd1.studio.SECRET',
          allowControl: true,
          displayId: 1,
          host: DesktopHostStatus(controlAllowed: true),
        ),
      )
      ..computerUse.supportAll()
      ..computerUse.hostEnabled = true;
    await pumpApp(tester, api, page: AppPage.remote, size: _tall);
    expect(within('agents-host-blocked', 'background service'), findsOneWidget);
    await _tap(tester, 'agents-share-from-app');
    await _tap(tester, 'confirm-destructive');
    final ops = api.desktop.ops;
    expect(ops.indexOf('trust_revoke'), isNonNegative);
    expect(ops.indexOf('trust_revoke'), lessThan(ops.indexOf('host_start')));
    expect(api.desktop.argsOf('host_start').single['background'], isFalse);
    expect(within('agents-host-state', 'On'), findsOneWidget);

    // Commands and files are opt-ins of their own.
    await _tap(tester, 'agents-host-more');
    await _tap(tester, 'agents-shell');
    expect(api.desktop.argsOf('computer_use_set_host').last, {
      'enabled': true,
      'shell': true,
      'files': false,
    });
    expect(tester.widget<Switch>(_key('agents-shell')).value, isTrue);
    await finish(tester);
  });

  testWidgets('a computer is added by its invitation, never shown whole, '
      'tested, previewed and removed', (tester) async {
    final api = FakePbMapperApi();
    api.desktop.computerUse
      ..supportAll()
      ..gatewayEnabled = true;
    await pumpApp(tester, api, page: AppPage.remote, size: _tall);
    await _tap(tester, 'agents-add');
    // Neither kind of invitation: said so, and Add waits.
    await tester.enterText(_key('agents-add-invite'), 'hello there');
    await tester.pump(const Duration(milliseconds: 300));
    await settle(tester);
    expect(_key('agents-add-error'), findsOneWidget);
    expect(
      tester.widget<FilledButton>(_key('agents-add-submit')).onPressed,
      isNull,
    );

    // The wrong computer's invitation first: the name it filled in goes
    // with it, and does not name the next one.
    await tester.enterText(_key('agents-add-invite'), 'pbd1.office.WRONG-0009');
    await tester.pump(const Duration(milliseconds: 300));
    await settle(tester);
    final name = tester.widget<TextField>(_key('agents-add-name')).controller!;
    expect(name.text, isNotEmpty);
    await _tap(tester, 'agents-add-clear');
    expect(name.text, isEmpty);

    const invitation = 'pbc1.studio.SECRET-TOKEN-0001';
    await tester.enterText(_key('agents-add-invite'), invitation);
    await tester.pump(const Duration(milliseconds: 300));
    await settle(tester);
    expect(find.textContaining('SECRET-TOKEN'), findsNothing);
    expect(_text(tester, _key('agents-add-masked')), startsWith('pbc1·'));
    await tester.enterText(_key('agents-add-name'), 'Studio');
    await _tap(tester, 'agents-add-submit');
    expect(_key('agents-add-panel'), findsNothing);
    expect(api.desktop.argsOf('computer_use_add').single, {
      'invitation': invitation,
      'name': 'Studio',
    });
    expect(find.text('Studio is ready for agents'), findsOneWidget);
    final id = api.desktop.computerUse.computers.single.id;
    expect(_text(tester, _key('agents-computer-$id')), 'Studio');

    // The same computer again, by its desktop invitation: refused, in place.
    await _tap(tester, 'agents-add');
    await tester.enterText(_key('agents-add-invite'), 'pbd1.studio.OTHER-0002');
    await tester.pump(const Duration(milliseconds: 300));
    await settle(tester);
    expect(_text(tester, _key('agents-add-kind')), contains('desktop:studio'));
    await _tap(tester, 'agents-add-submit');
    expect(
      _text(tester, _key('agents-add-error')),
      'This computer is already on the list.',
    );
    await _tap(tester, 'agents-add-close');

    // Test says which way works, and why the other does not.
    api.desktop.computerUse.checks[id] = const ComputerUseCheck(
      path: ComputerUsePath.desktop,
      native: ComputerUseProbe(code: 'TIMEOUT', message: 'timed out'),
      desktop: ComputerUseProbe(ok: true),
    );
    await _tap(tester, 'agents-test-$id');
    Finder inCheck(String text) => find.descendant(
      of: _key('agents-check-$id'),
      matching: find.text(text),
    );
    expect(
      inCheck('Agents reach Studio through its remote desktop'),
      findsOneWidget,
    );
    expect(inCheck("Native: It didn't answer in time."), findsOneWidget);
    expect(inCheck('Remote desktop: answers'), findsOneWidget);

    await _tap(tester, 'agents-preview-$id');
    expect(_key('agents-preview-image'), findsOneWidget);
    Navigator.of(tester.element(_key('agents-preview-panel'))).pop();
    await settle(tester);

    // Removing asks first. The toasts so far lie over the page's corner.
    toastification.dismissAll(delayForAnimation: false);
    await tester.pump(const Duration(seconds: 1));
    await _tap(tester, 'agents-more-$id');
    await _tap(tester, 'agents-remove-$id');
    await _tap(tester, 'confirm-destructive');
    expect(api.desktop.argsOf('computer_use_remove'), [
      {'id': id},
    ]);
    expect(_key('agents-computer-$id'), findsNothing);
    await finish(tester);
  });

  testWidgets('added computers the secure storage will not unlock are said '
      'to be unavailable, and a change waits for it', (tester) async {
    final api = FakePbMapperApi();
    api.desktop.computerUse
      ..supportAll()
      ..gatewayEnabled = true
      ..addComputer('Studio')
      ..addedUnavailable = true;
    await pumpApp(tester, api, page: AppPage.remote, size: _tall);
    expect(_key('agents-added-unavailable'), findsOneWidget);
    expect(_key('agents-computer-c1'), findsNothing);
    await _tap(tester, 'agents-add');
    await tester.enterText(_key('agents-add-invite'), 'pbc1.lab.SECRET-0003');
    await tester.pump(const Duration(milliseconds: 300));
    await settle(tester);
    await _tap(tester, 'agents-add-submit');
    expect(
      _text(tester, _key('agents-add-error')),
      "This computer's secure storage didn't unlock the computers you added "
      "(it's locked, or access was denied). Nothing was changed.",
    );
    await _tap(tester, 'agents-add-close');

    // It answers: the next read lists them, and the notice goes.
    api.desktop.computerUse.addedUnavailable = false;
    final scope = AppScope.of(tester.element(find.byType(RemotePage)));
    await scope.computerUse.refresh();
    await settle(tester);
    expect(_key('agents-added-unavailable'), findsNothing);
    expect(_text(tester, _key('agents-computer-c1')), 'Studio');
    await finish(tester);
  });

  testWidgets('the computer on view can be let to agents', (tester) async {
    final api = FakePbMapperApi();
    api.desktop.computerUse
      ..supportAll()
      ..gatewayEnabled = true;
    final vault = FakeRemoteComputerVault()
      ..records.add(
        const RemoteComputer(
          id: '0123456789abcdef0123456789abcdef',
          name: 'Office PC',
          service: 'desktop:office-pc',
          fingerprint: 'AB12-CD34-EF56-7890',
          relay: 'lb7666.top:7666',
          namespace: 0,
        ),
      );
    // The touch viewer's first session would open its gesture sheet.
    final prefs = ViewerPrefs(persist: false);
    await prefs.setGestureSheetSeen(true);
    await pumpApp(
      tester,
      api,
      page: AppPage.remote,
      size: _tall,
      vault: vault,
      viewerPrefs: prefs,
    );
    expect(_key('agents-session-offer'), findsNothing);
    final scope = AppScope.of(tester.element(find.byType(RemotePage)));
    await scope.remote.open(scope.store.computers.computers.first);
    await tester.pump(const Duration(milliseconds: 100));
    api.desktop.viewerStatusValue = liveStatus();
    await tester.pump(const Duration(milliseconds: 300));
    api.desktop.emitJpeg(fakePreviewPng, generation: 1, frameId: 1);
    await tester.pump(const Duration(milliseconds: 300));
    scope.remote.back();
    await settle(tester);
    expect(
      find.text("You're viewing Office PC. Agents can use it too."),
      findsOneWidget,
    );
    await _tap(tester, 'agents-session-add');
    expect(api.desktop.argsOf('computer_use_add_session'), [
      {'name': 'Office PC'},
    ]);
    expect(find.text('Office PC is ready for agents'), findsOneWidget);
    expect(_key('agents-session-offer'), findsNothing);
    await finish(tester);
  });

  testWidgets('the section shows what this platform does, and says when added '
      'computers last only for the session', (tester) async {
    // Nothing, as on a phone.
    var api = FakePbMapperApi();
    await pumpApp(tester, api, page: AppPage.remote, size: _tall);
    expect(_key('agents-section'), findsNothing);
    expect(api.desktop.ops, contains('computer_use_restore'));
    await finish(tester);

    // As on Linux: the endpoint and the computers, not this one, and nothing
    // kept past the session.
    api = FakePbMapperApi();
    api.desktop.computerUse.supported = const ComputerUseSupport(gateway: true);
    await pumpApp(tester, api, page: AppPage.remote, size: _tall);
    expect(_key('agents-section'), findsOneWidget);
    expect(_key('agents-host-switch'), findsNothing);
    expect(_key('agents-access-switch'), findsOneWidget);
    expect(_key('agents-session-only'), findsOneWidget);
    // Agents on this computer reach them only once access is on.
    expect(_key('agents-access-off'), findsOneWidget);
    await _tap(tester, 'agents-access-switch');
    expect(_key('agents-access-off'), findsNothing);
    await finish(tester);
  });

  testWidgets('a phone is let to agents through its accessibility service, '
      'and the card leads the way to turning that on', (tester) async {
    final opened = <String>[];
    final messenger = tester.binding.defaultBinaryMessenger;
    messenger.setMockMethodCallHandler(PhoneSettings.channel, (call) async {
      opened.add(call.method);
      return true;
    });
    addTearDown(
      () => messenger.setMockMethodCallHandler(PhoneSettings.channel, null),
    );
    final api = FakePbMapperApi();
    api.desktop.computerUse.supportPhone();
    await pumpApp(tester, api, page: AppPage.remote, size: _tall);
    // The phone alone: no endpoint here, no computers to add.
    expect(_key('agents-section'), findsOneWidget);
    expect(_key('agents-access-switch'), findsNothing);
    expect(_key('agents-accessibility-off'), findsNothing);

    await _tap(tester, 'agents-host-switch');
    // It runs for commands and files at once; the screen waits for the
    // service, and the notice leads to it.
    expect(_key('agents-host-invite'), findsOneWidget);
    expect(_key('agents-host-blocked'), findsNothing);
    expect(_key('agents-accessibility-off'), findsOneWidget);
    await _tap(tester, 'agents-accessibility-open');
    await _tap(tester, 'agents-accessibility-app-info');
    expect(opened, ['accessibility', 'appInfo']);

    // Turned on in Settings: back in the app, the notice goes.
    api.desktop.computerUse.accessibility = true;
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    await settle(tester);
    expect(_key('agents-accessibility-off'), findsNothing);
    await finish(tester);

    // A phone's width, in Chinese, with everything the card can show.
    final narrow = FakePbMapperApi();
    narrow.desktop.computerUse
      ..supportPhone()
      ..hostEnabled = true;
    await pumpApp(
      tester,
      narrow,
      page: AppPage.remote,
      size: const Size(360, 3200),
      locale: const Locale('zh'),
    );
    expect(_key('agents-accessibility-off'), findsOneWidget);
    await _tap(tester, 'agents-host-more');
    expect(tester.takeException(), isNull);
    await finish(tester);
  });

  // A window is never narrower than 720 px.
  testWidgets('nothing overflows in the narrowest window, in Chinese', (
    tester,
  ) async {
    for (final shared in [true, false]) {
      final api = FakePbMapperApi();
      if (shared) {
        api.desktop.hostSnapshot = const DesktopHostSnapshot(
          host: DesktopHostStatus(
            controlAllowed: true,
            service: 'desktop:a-rather-long-computer-name-for-a-phone',
            invitation: 'pbd1.a-rather-long-computer-name.SECRET-0001',
          ),
        );
      }
      api.desktop.computerUse
        ..supportAll()
        ..hostEnabled = true
        ..gatewayEnabled = true
        ..addComputer(
          '一台名字相当长的办公室工作站电脑',
          source: AgentComputerSource.remembered,
          native: false,
          connected: true,
        )
        ..addComputer('Build box with a long name');
      await pumpApp(
        tester,
        api,
        page: AppPage.remote,
        size: const Size(720, 5200),
        locale: const Locale('zh'),
      );
      expect(tester.takeException(), isNull);
      await _tap(tester, 'agents-host-more');
      await _tap(tester, 'agents-access-more');
      await _tap(tester, 'agents-test-c2');
      expect(tester.takeException(), isNull, reason: 'shared: $shared');
      await _tap(tester, 'agents-connect');
      expect(tester.takeException(), isNull, reason: 'shared: $shared');
      await finish(tester);
    }
  });
}

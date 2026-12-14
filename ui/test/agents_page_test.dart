import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pb_mapper_ui/src/ffi/desktop_api.dart';
import 'package:pb_mapper_ui/src/shell/app_scope.dart';
import 'package:toastification/toastification.dart' show toastification;

import 'fake_pb_mapper_api.dart';
import 'fake_phone.dart';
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
  testWidgets(
    'the owner builds a sequence on a captured screen and submits it to the selected computer',
    (tester) async {
      final api = FakePbMapperApi();
      api.desktop.computerUse.supportAll();
      final id = api.desktop.computerUse.addComputer('Phone', native: false).id;
      await pumpApp(tester, api, page: AppPage.remote, size: _tall);
      await openPlanet(tester, 'agents');
      await _tap(tester, 'agents-workbench-$id');
      await _tap(tester, 'workbench-observe');
      await _tap(tester, 'workbench-image');
      await _tap(tester, 'workbench-tap-default');
      await _tap(tester, 'workbench-swipe-up');
      expect(api.desktop.argsOf('computer_use_tool').length, 1);
      await _tap(tester, 'workbench-run');
      final request = api.desktop.argsOf('computer_use_tool').last;
      expect(request['id'], id);
      expect(request['name'], 'run_steps');
      final args = request['arguments'] as Map;
      expect(args['capture'], 42);
      expect(args['steps'], [
        {'op': 'tap', 'x': 0.5, 'y': 0.5},
        {'op': 'swipe', 'direction': 'up', 'x': 0.5, 'y': 0.5},
      ]);
      await finish(tester);
    },
  );

  testWidgets('turning agent access on shows where agents connect, with the '
      'token masked, and every snippet copies the token', (tester) async {
    final api = FakePbMapperApi();
    api.desktop.computerUse.supportAll();
    final copied = _clipboard(tester);
    await pumpApp(tester, api, page: AppPage.remote, size: _tall);
    await openPlanet(tester, 'agents');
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

  testWidgets('agents wait for this computer to be shared with control, and '
      'the card offers what lets them in', (tester) async {
    // Not shared: this app shares the desktop itself, with control.
    var api = FakePbMapperApi();
    api.desktop.computerUse
      ..supportAll()
      ..hostEnabled = true;
    final copied = _clipboard(tester);
    await pumpApp(tester, api, page: AppPage.remote, size: _tall);
    await openPlanet(tester, 'agents');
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
    await openPlanet(tester, 'agents');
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
    await openPlanet(tester, 'agents');
    expect(within('agents-host-blocked', 'Media Foundation'), findsOneWidget);
    expect(within('agents-host-blocked', 'permissions'), findsNothing);
    expect(_key('agents-share'), findsNothing);
    await finish(tester);

    // Shared by the background service, which holds the desktop while it
    // has a grant: after asking, that grant is revoked and this app shares
    // it instead. The new ordinary link must still be view-only.
    api = FakePbMapperApi();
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
      ..computerUse.supportAll()
      ..computerUse.hostEnabled = true;
    await pumpApp(tester, api, page: AppPage.remote, size: _tall);
    await openPlanet(tester, 'agents');
    expect(within('agents-host-blocked', 'background service'), findsOneWidget);
    expect(within('agents-host-state', 'Desktop control'), findsOneWidget);
    expect(_key('agents-host-invite'), findsNothing);
    // Toggling native tools never revokes or replaces the desktop grant.
    await _tap(tester, 'agents-host-switch');
    expect(within('agents-host-state', 'Desktop control'), findsOneWidget);
    expect(api.desktop.ops, isNot(contains('trust_revoke')));
    expect(api.desktop.ops, isNot(contains('host_start')));
    await _tap(tester, 'agents-host-switch');
    await _tap(tester, 'agents-share-from-app');
    await _tap(tester, 'confirm-destructive');
    final ops = api.desktop.ops;
    expect(ops.indexOf('trust_revoke'), isNonNegative);
    expect(ops.indexOf('trust_revoke'), lessThan(ops.indexOf('host_start')));
    expect(api.desktop.argsOf('host_start').single['background'], isFalse);
    expect(api.desktop.argsOf('host_start').single['paired'], isTrue);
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
    await openPlanet(tester, 'agents');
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

  testWidgets('a phone is let to agents through its accessibility service, '
      'and the card leads the way to turning that on', (tester) async {
    final api = FakePhoneApi();
    final phone = FakePhone(api.desktop)..install();
    api.desktop.computerUse.supportPhone();
    await pumpApp(tester, api, page: AppPage.remote, size: _tall);
    await openPlanet(tester, 'agents');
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
    expect(phone.calls, ['accessibility', 'appInfo']);

    // Turned on in Settings: back in the app, the notice goes.
    api.desktop.accessibility = true;
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    await settle(tester);
    expect(_key('agents-accessibility-off'), findsNothing);
    await finish(tester);
  });
}

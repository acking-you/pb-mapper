import 'dart:async';
import 'dart:io' show Directory;

import 'package:flutter/foundation.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pb_mapper_ui/src/common/state_change.dart';
import 'package:pb_mapper_ui/src/ffi/desktop_api.dart';
import 'package:pb_mapper_ui/src/state/app_store.dart';
import 'package:pb_mapper_ui/src/state/computer_use_store.dart';

import 'fake_desktop_api.dart';
import 'fake_pb_mapper_api.dart';
import 'fake_remote_computer_vault.dart';

/// A desktop fake whose status reads can be held, answering what the state
/// was when they were asked, as a read Rust answered before a change landed.
class _HeldReads extends FakeDesktopApi {
  Completer<void>? hold;

  @override
  Future<ComputerUseStatus> computerUseStatus() async {
    final asked = computerUseSnapshot;
    calls.add(('computer_use_status', const {}));
    await hold?.future;
    return asked;
  }
}

StateChange _change(StateChangeKind kind, [int seq = 1]) =>
    StateChange(kind: kind, origin: ChangeOrigin.internal, seq: seq);

void main() {
  late StreamController<StateChange> changes;
  late ValueNotifier<DesktopHostView> hostView;

  setUp(() {
    changes = StreamController<StateChange>.broadcast();
    hostView = ValueNotifier(const DesktopHostView(loaded: true));
  });

  tearDown(() async {
    await changes.close();
    hostView.dispose();
  });

  ComputerUseStore store(
    FakeDesktopApi api, {
    bool platformSupported = true,
    Duration interval = const Duration(seconds: 10),
  }) {
    final store = ComputerUseStore(
      api: api,
      changes: changes.stream,
      hostView: hostView,
      interval: interval,
      platformSupported: platformSupported,
    );
    addTearDown(store.dispose);
    return store;
  }

  int count(FakeDesktopApi api, String op) =>
      api.ops.where((o) => o == op).length;

  test(
    'restores what was saved once, at start, and shows what it answers',
    () async {
      final api = FakeDesktopApi();
      api.computerUse
        ..supportAll()
        ..gatewayEnabled = true;
      final s = store(api);
      expect(s.loaded, isFalse);
      await s.start();
      await s.start();
      expect(count(api, 'computer_use_restore'), 1);
      expect(s.loaded, isTrue);
      expect(s.available, isTrue);
      expect(s.gateway.running, isTrue);
      expect(s.gateway.mcpUrl, 'http://127.0.0.1:47391/mcp');
    },
  );

  test('status says when the added computers cannot be read', () {
    final read = ComputerUseStatus.fromJson(const {'added': 'available'});
    final refused = ComputerUseStatus.fromJson(const {'added': 'unavailable'});
    expect(read.addedUnavailable, isFalse);
    expect(refused.addedUnavailable, isTrue);
    expect(refused, isNot(read));
    expect(ComputerUseStatus.fromJson(const {}).addedUnavailable, isFalse);
  });

  test('a phone asks Rust nothing and shows nothing', () async {
    final api = FakeDesktopApi();
    api.computerUse.supportAll();
    final s = store(api, platformSupported: false);
    await s.start();
    s.watch();
    await s.refresh();
    expect(api.ops, isEmpty);
    expect(s.loaded, isTrue);
    expect(s.available, isFalse);
    s.unwatch();
  });

  test('a library without computer use hides the section', () async {
    final api = FakeDesktopApi();
    api.computerUse.supportAll();
    api.failNext('computer_use_restore', 'UNSUPPORTED');
    final s = store(api);
    await s.start();
    expect(s.loaded, isTrue);
    expect(s.available, isFalse);
  });

  test(
    'host writes take what they leave alone from the write before them',
    () async {
      final api = FakeDesktopApi();
      api.computerUse.supportAll();
      final s = store(api);
      await s.start();
      // Asked together, as a switch and then another flipped quickly: the
      // second must not undo the first by sending what was shown before it.
      await Future.wait([s.setHost(enabled: true), s.setHost(shell: true)]);
      expect(api.argsOf('computer_use_set_host'), [
        {'enabled': true, 'shell': false, 'files': false},
        {'enabled': true, 'shell': true, 'files': false},
      ]);
      expect(s.host.enabled, isTrue);
      expect(s.host.shell, isTrue);
      expect(s.isBusy(ComputerUseAction.host), isFalse);
    },
  );

  test(
    'agents use this computer only while it is shared with control',
    () async {
      final api = FakeDesktopApi();
      api.computerUse.supportAll();
      final s = store(api);
      await s.start();
      await s.setHost(enabled: true);
      expect(s.host.running, isFalse);
      expect(s.host.blocked, ComputerUseBlock.noDesktopHost);

      // Shared view-only, then with control: the host view says so, and the
      // store reads again without waiting for an event.
      api.hostSnapshot = const DesktopHostSnapshot(
        host: DesktopHostStatus(service: 'desktop:studio'),
      );
      hostView.value = const DesktopHostView(loaded: true, sharing: true);
      await pumpEventQueue();
      expect(s.host.blocked, ComputerUseBlock.viewOnly);
      api.hostSnapshot = const DesktopHostSnapshot(
        host: DesktopHostStatus(
          service: 'desktop:studio',
          controlAllowed: true,
        ),
      );
      hostView.value = const DesktopHostView(
        loaded: true,
        sharing: true,
        controlAllowed: true,
      );
      await pumpEventQueue();
      expect(s.host.running, isTrue);
      expect(s.host.service, 'computer:studio');
      expect(s.computers.single.source, AgentComputerSource.thisComputer);
    },
  );

  test(
    'a port another program holds is refused and leaves access off',
    () async {
      final api = FakeDesktopApi();
      api.computerUse
        ..supportAll()
        ..portsInUse.add(47391);
      final s = store(api);
      await s.start();
      await expectLater(
        s.setGateway(enabled: true),
        throwsA(
          isA<DesktopCallException>().having(
            (e) => e.code,
            'code',
            'ADDRESS_IN_USE',
          ),
        ),
      );
      await pumpEventQueue();
      expect(s.gateway.enabled, isFalse);
      expect(s.isBusy(ComputerUseAction.gateway), isFalse);

      await s.setGateway(port: 47400);
      await s.setGateway(enabled: true);
      expect(api.argsOf('computer_use_set_gateway').last, {'enabled': true});
      expect(s.gateway.url, 'http://127.0.0.1:47400');
      final token = s.gateway.token;
      await s.resetToken();
      expect(s.gateway.token, isNot(token));
    },
  );

  test('a read that began before a change cannot undo it', () async {
    final api = _HeldReads();
    api.computerUse.supportAll();
    final s = store(api);
    await s.start();
    final hold = api.hold = Completer<void>();
    final stale = s.refresh();
    await s.setHost(enabled: true);
    expect(s.host.enabled, isTrue);
    hold.complete();
    await stale;
    expect(s.host.enabled, isTrue);
  });

  test('a refused add says why and lists nothing; checks are kept while a '
      'computer is listed', () async {
    final api = FakeDesktopApi();
    api.computerUse.supportAll();
    final s = store(api);
    await s.start();
    api.failNext('computer_use_add', 'INVALID_INVITATION');
    await expectLater(
      s.add('pbc1.studio.SECRET-TOKEN-0001'),
      throwsA(
        isA<DesktopCallException>().having(
          (e) => e.code,
          'code',
          'INVALID_INVITATION',
        ),
      ),
    );
    expect(s.computers, isEmpty);

    await s.add('pbc1.studio.SECRET-TOKEN-0001', name: 'Studio');
    final studio = s.computers.single;
    expect(studio.name, 'Studio');
    expect(studio.native, isTrue);
    await expectLater(
      s.add('pbd1.studio.SECRET-TOKEN-0002'),
      throwsA(
        isA<DesktopCallException>().having(
          (e) => e.code,
          'code',
          'ALREADY_EXISTS',
        ),
      ),
    );

    final found = await s.check(studio.id);
    expect(found.path, ComputerUsePath.native);
    expect(s.lastCheck(studio.id)?.native.ok, isTrue);
    final picture = await s.preview(studio.id);
    expect(picture.bytes, isNotEmpty);
    expect(api.argsOf('computer_use_preview').single['max_size'], 960);

    await s.rename(studio.id, 'Studio Mac');
    expect(s.computers.single.name, 'Studio Mac');
    await s.remove(studio.id);
    expect(s.computers, isEmpty);
    expect(s.lastCheck(studio.id), isNull);
  });

  test("a viewer session's computer is offered once it is added", () async {
    final api = FakeDesktopApi();
    api.computerUse.supportAll();
    final s = store(api);
    await s.start();
    await expectLater(
      s.addSession(session: 'office', name: 'Office PC'),
      throwsA(
        isA<DesktopCallException>().having((e) => e.code, 'code', 'NOT_FOUND'),
      ),
    );
    expect(s.sessionAdded('office'), isFalse);
    api.viewerStatusValue = liveStatus();
    await s.addSession(session: 'office', name: 'Office PC');
    expect(s.sessionAdded('office'), isTrue);
    expect(api.argsOf('computer_use_add_session'), [
      {'name': 'Office PC'},
      {'name': 'Office PC'},
    ]);
    expect(s.computers.single.desktop, isTrue);
  });

  test("Rust's change events read it again; a burst reads it once", () async {
    final api = FakeDesktopApi();
    api.computerUse.supportAll();
    final s = store(api);
    await s.start();
    final before = count(api, 'computer_use_status');
    api.computerUse.addComputer('Build box');
    changes
      ..add(_change(StateChangeKind.computerUse))
      ..add(_change(StateChangeKind.desktopHost, 2));
    await Future<void>.delayed(const Duration(milliseconds: 250));
    expect(count(api, 'computer_use_status'), before + 1);
    expect(s.computers.single.name, 'Build box');

    // A change of the lists is not its business.
    changes.add(_change(StateChangeKind.services, 3));
    await Future<void>.delayed(const Duration(milliseconds: 250));
    expect(count(api, 'computer_use_status'), before + 1);
  });

  test("the computer-use event is no reason for the app's lists", () async {
    final api = FakePbMapperApi();
    final app = AppStore(
      api: api,
      changes: changes.stream,
      vault: FakeRemoteComputerVault(),
      thumbnailDir: () async => Directory.systemTemp,
    );
    addTearDown(app.dispose);
    await app.start();
    final change = StateChange.fromMap({
      'kind': 'computerUse',
      'origin': 'internal',
      'seq': 1,
    });
    expect(change.kind, StateChangeKind.computerUse);
    api.calls.clear();
    changes.add(change);
    await Future<void>.delayed(const Duration(milliseconds: 250));
    expect(api.calls, isEmpty);
  });

  testWidgets('reads on a clock only while something shows it', (tester) async {
    final api = FakeDesktopApi();
    api.computerUse.supportAll();
    final s = store(api, interval: const Duration(seconds: 2));
    await s.start();
    int reads() => count(api, 'computer_use_status');
    await tester.pump(const Duration(seconds: 7));
    expect(reads(), 0);

    s.watch();
    s.watch();
    await tester.pump(const Duration(seconds: 5));
    // One at once, and one every two seconds.
    expect(reads(), 3);
    s.unwatch();
    await tester.pump(const Duration(seconds: 4));
    expect(reads(), 5);
    s.unwatch();
    await tester.pump(const Duration(seconds: 6));
    expect(reads(), 5);
  });

  test('a store let go of ignores the answers still out', () async {
    final api = _HeldReads();
    api.computerUse.supportAll();
    final s = ComputerUseStore(
      api: api,
      changes: changes.stream,
      platformSupported: true,
    );
    await s.start();
    final hold = api.hold = Completer<void>();
    final read = s.refresh();
    s.dispose();
    hold.complete();
    await read;
    changes.add(_change(StateChangeKind.computerUse));
    await Future<void>.delayed(const Duration(milliseconds: 250));
    expect(count(api, 'computer_use_status'), 1);
  });
}

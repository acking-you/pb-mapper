import 'dart:async';
import 'dart:convert';

import 'package:flutter/foundation.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pb_mapper_ui/src/common/state_change.dart';
import 'package:pb_mapper_ui/src/ffi/desktop_api.dart';
import 'package:pb_mapper_ui/src/state/computer_use_store.dart';

import 'fake_desktop_api.dart';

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

/// The ops as Rust answers them, recording what was sent: the wire that the
/// desktop fake, which answers in Dart types, never crosses.
class _Wire with ComputerUseCalls {
  final ops = <String>[];
  final args = <Map<String, Object?>>[];

  static final picture = Uint8List.fromList([0xff, 0xd8, 0xff, 0xe0, 0x00]);

  static const status = '''
{"supported":{"host":true,"gateway":true,"remember":true},
 "host":{"enabled":true,"running":false,"service":null,"invitation":null,
   "shell":true,"files":false,"blocked":"background_service","error":"x",
   "error_code":"TIMEOUT"},
 "gateway":{"enabled":true,"running":true,"port":47400,
   "url":"http://127.0.0.1:47400","mcp_url":"http://127.0.0.1:47400/mcp",
   "token":"tok","error":null,"error_code":null},
 "computers":[
   {"id":"this","name":"studio","source":"this","native":true,
    "desktop":true,"connected":true},
   {"id":"0123456789abcdef0123456789abcdef","name":"Office",
    "source":"remembered","native":false,"desktop":true,"connected":false}],
 "added":"unavailable"}''';

  static const check = '''
{"path":"desktop",
 "native":{"ok":false,"code":"TIMEOUT","message":"no answer within 30 s",
   "os":null,"hostname":null},
 "desktop":{"ok":true,"code":null,"message":null}}''';

  @override
  Future<Map<String, dynamic>> computerUseCall(
    String op, [
    Map<String, Object?> args = const {},
  ]) async {
    ops.add(op);
    this.args.add(args);
    final answer = switch (op) {
      'computer_use_check' => check,
      'computer_use_preview' => jsonEncode({
        'format': 'jpeg',
        'data': base64Encode(picture),
        'width': 640,
        'height': 360,
        'tier': 'native',
      }),
      _ => status,
    };
    return jsonDecode(answer) as Map<String, dynamic>;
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

  test('start restores once; a library without computer use hides the '
      'section', () async {
    final api = FakeDesktopApi();
    api.computerUse.supportAll();
    final s = store(api);
    await s.start();
    await s.start();
    expect(count(api, 'computer_use_restore'), 1);
    expect(s.status.supported.any, isTrue);

    final without = FakeDesktopApi();
    without.computerUse.supportAll();
    without.failNext('computer_use_restore', 'UNSUPPORTED');
    final t = store(without);
    await t.start();
    expect(t.status.supported.any, isFalse);
  });

  test('the ops send and read what Rust does', () async {
    final wire = _Wire();
    final status = await wire.computerUseStatus();
    expect(wire.ops.single, 'computer_use_status');
    expect(status.supported.host, isTrue);
    expect(status.supported.gateway, isTrue);
    expect(status.supported.remember, isTrue);
    final host = status.host;
    expect(host.enabled, isTrue);
    expect(host.running, isFalse);
    expect(host.service, isNull);
    expect(host.invitation, isNull);
    expect(host.shell, isTrue);
    expect(host.files, isFalse);
    expect(host.blocked, ComputerUseBlock.backgroundService);
    expect(host.error, 'x');
    expect(host.errorCode, 'TIMEOUT');
    final gateway = status.gateway;
    expect(gateway.running, isTrue);
    expect(gateway.port, 47400);
    expect(gateway.url, 'http://127.0.0.1:47400');
    expect(gateway.mcpUrl, 'http://127.0.0.1:47400/mcp');
    expect(gateway.restUrl, 'http://127.0.0.1:47400/v1');
    expect(gateway.token, 'tok');
    expect(gateway.errorCode, isNull);
    expect(status.computers.map((c) => c.source), [
      AgentComputerSource.thisComputer,
      AgentComputerSource.remembered,
    ]);
    expect(status.computers.first.connected, isTrue);
    final office = status.computers.last;
    expect(office.name, 'Office');
    expect(office.native, isFalse);
    expect(office.desktop, isTrue);
    expect(office.connected, isFalse);
    expect(status.addedUnavailable, isTrue);
    // Said only where no host card shows.
    expect(ComputerUseBlock.parse('unsupported'), ComputerUseBlock.other);

    final check = await wire.computerUseCheck(office.id);
    expect(wire.args.last, {'id': office.id});
    expect(check.path, ComputerUsePath.desktop);
    expect(check.native.ok, isFalse);
    expect(check.native.code, 'TIMEOUT');
    expect(check.native.message, 'no answer within 30 s');
    expect(check.desktop.ok, isTrue);

    final preview = await wire.computerUsePreview(office.id, maxSize: 320);
    expect(wire.args.last, {'id': office.id, 'max_size': 320});
    expect(preview.bytes, _Wire.picture);
    expect((preview.width, preview.height), (640, 360));
    expect(preview.tier, ComputerUsePath.native);

    Future<void> sends(
      Future<void> call,
      String op,
      Map<String, Object?> args,
    ) async {
      await call;
      expect(wire.ops.last, op);
      expect(wire.args.last, args);
    }

    // No port unless one is given.
    await sends(
      wire.computerUseSetGateway(enabled: true),
      'computer_use_set_gateway',
      {'enabled': true},
    );
    await sends(
      wire.computerUseSetGateway(enabled: true, port: 47400),
      'computer_use_set_gateway',
      {'enabled': true, 'port': 47400},
    );
    await sends(
      wire.computerUseAdd('pbc1.x', name: 'Lab'),
      'computer_use_add',
      {'invitation': 'pbc1.x', 'name': 'Lab'},
    );
    await sends(
      wire.computerUseSetHost(enabled: true, shell: false, files: true),
      'computer_use_set_host',
      {'enabled': true, 'shell': false, 'files': true},
    );
  });

  test('the vault whose key seals the phone is unlocked before what agents '
      'were let use is restored, and a vault that stays locked stops '
      'nothing', () async {
    final api = FakeDesktopApi();
    api.computerUse.supportPhone();
    List<String>? askedAtUnlock;
    final s = ComputerUseStore(
      api: api,
      changes: changes.stream,
      hostView: hostView,
      platformSupported: true,
      unlockVault: () async => askedAtUnlock = [...api.ops],
    );
    addTearDown(s.dispose);
    await s.start();
    expect(askedAtUnlock, isEmpty);
    expect(count(api, 'computer_use_restore'), 1);

    final locked = FakeDesktopApi();
    locked.computerUse.supportPhone();
    final t = ComputerUseStore(
      api: locked,
      changes: changes.stream,
      hostView: hostView,
      platformSupported: true,
      unlockVault: () async => throw StateError('the Keystore refused'),
    );
    addTearDown(t.dispose);
    await t.start();
    expect(count(locked, 'computer_use_restore'), 1);
    expect(t.status.supported.host, isTrue);
  });

  test('an iPhone asks Rust nothing and shows nothing', () async {
    final api = FakeDesktopApi();
    api.computerUse.supportAll();
    final s = store(api, platformSupported: false);
    await s.start();
    s.watch();
    await s.refresh();
    expect(api.ops, isEmpty);
    expect(s.status.supported.any, isFalse);
    s.unwatch();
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

  test("a computer's last check is dropped once it leaves the list", () async {
    final api = FakeDesktopApi();
    api.computerUse.supportAll();
    final studio = api.computerUse.addComputer('Studio');
    final s = store(api);
    await s.start();
    await s.check(studio.id);
    expect(s.lastCheck(studio.id), isNotNull);
    await s.remove(studio.id);
    expect(s.computers, isEmpty);
    expect(s.lastCheck(studio.id), isNull);
  });

  test("a viewer session's computer is offered until it is listed, and again "
      'once it is removed', () async {
    final api = FakeDesktopApi();
    api.computerUse.supportAll();
    final s = store(api);
    await s.start();
    Matcher refused(String code) => throwsA(
      isA<DesktopCallException>().having((e) => e.code, 'code', code),
    );
    // No viewer: the offer stays.
    await expectLater(
      s.addSession(session: 'office', name: 'Office PC'),
      refused('NOT_FOUND'),
    );
    expect(s.sessionAdded('office'), isFalse);

    // Listed already: nothing is left to offer.
    api.viewerStatusValue = liveStatus();
    api.computerUse.addComputer('Office PC');
    await s.refresh();
    await expectLater(
      s.addSession(session: 'office', name: 'Office PC'),
      refused('ALREADY_EXISTS'),
    );
    expect(s.sessionAdded('office'), isTrue);

    // Added from its session, then removed: offered again.
    await s.addSession(session: 'lab', name: 'Lab');
    expect(s.sessionAdded('lab'), isTrue);
    await s.remove(s.computers.singleWhere((c) => c.name == 'Lab').id);
    expect(s.sessionAdded('lab'), isFalse);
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
      hostView: hostView,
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

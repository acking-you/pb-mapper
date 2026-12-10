import 'dart:convert';

import 'package:flutter/foundation.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pb_mapper_ui/src/ffi/desktop_api.dart';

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

void main() {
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
}

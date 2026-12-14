import 'dart:convert';

import 'package:flutter/foundation.dart';

/// Computer use: AI agents using this computer and the computers it reaches,
/// through the ops `computer_use_*` of the desktop call. The wire types, read
/// defensively: a field that is missing or of another type reads as unset.

Map<String, dynamic> _map(Object? value) =>
    value is Map ? Map<String, dynamic>.from(value) : const <String, dynamic>{};

/// A non-empty string, or null.
String? _text(Object? value) =>
    value is String && value.isNotEmpty ? value : null;

int? _int(Object? value) => value is num ? value.toInt() : null;

/// What computer use can do on this platform.
@immutable
class ComputerUseSupport {
  const ComputerUseSupport({
    this.host = false,
    this.gateway = false,
    this.remember = false,
  });

  factory ComputerUseSupport.fromJson(Object? json) {
    final data = _map(json);
    return ComputerUseSupport(
      host: data['host'] == true,
      gateway: data['gateway'] == true,
      remember: data['remember'] == true,
    );
  }

  /// Agents can use this computer: macOS and Windows.
  final bool host;

  /// The local MCP and REST endpoint agents connect to: macOS, Windows and
  /// Linux.
  final bool gateway;

  /// Added computers outlive the app, sealed in the Keychain or with DPAPI;
  /// elsewhere they last for the session.
  final bool remember;

  /// Anything for agents here; none on a phone.
  bool get any => host || gateway;

  static const none = ComputerUseSupport();
}

/// Why agents cannot use this computer now.
enum ComputerUseBlock {
  /// This app is not sharing this computer's desktop: the computer-use host
  /// shares the in-app desktop host's identity and runs only beside it.
  noDesktopHost,

  /// It is shared view-only; agents need control.
  viewOnly,

  /// The background service shares it, where agents cannot reach it.
  backgroundService,

  /// A reason this build does not know; also `unsupported`, which Rust says
  /// only where this computer cannot serve agents and the page shows no
  /// host card.
  other;

  static ComputerUseBlock? parse(Object? raw) => switch (raw) {
    null => null,
    'no_desktop_host' => noDesktopHost,
    'view_only' => viewOnly,
    'background_service' => backgroundService,
    _ => other,
  };
}

/// Agents using this computer: the setting, and whether it runs.
@immutable
class ComputerUseHost {
  const ComputerUseHost({
    this.enabled = false,
    this.running = false,
    this.service,
    this.invitation,
    this.shell = false,
    this.files = false,
    this.blocked,
    this.accessibility,
    this.error,
    this.errorCode,
  });

  factory ComputerUseHost.fromJson(Object? json) {
    final data = _map(json);
    return ComputerUseHost(
      enabled: data['enabled'] == true,
      running: data['running'] == true,
      service: _text(data['service']),
      invitation: _text(data['invitation']),
      shell: data['shell'] == true,
      files: data['files'] == true,
      blocked: ComputerUseBlock.parse(data['blocked']),
      accessibility: switch (data['accessibility']) {
        final bool on => on,
        _ => null,
      },
      error: _text(data['error']),
      errorCode: _text(data['error_code']),
    );
  }

  /// The owner lets agents use this computer; it [running] only while this
  /// app shares its desktop with control allowed.
  final bool enabled, running;

  /// `computer:NAME`, the desktop service's name under the computer prefix.
  final String? service;

  /// The `pbc1` invitation, which carries the desktop's `pbd1` for the
  /// fallback. A bearer secret: masked on screen, never logged.
  final String? invitation;

  /// Commands and files, each a separate opt-in, off by default.
  final bool shell, files;

  /// Why it cannot run now; null when nothing stands in its way.
  final ComputerUseBlock? blocked;

  /// On a phone, whether pb-mapper's accessibility service is on: agents
  /// see and work the screen only then, and use commands and files either
  /// way. Null on a computer, which has no such service.
  final bool? accessibility;

  /// This is a phone, whose host stands alone, its screen shared or not,
  /// under the phone's own identity, and no endpoint for agents here. While
  /// its screen is shared with control allowed, its invitation also carries
  /// its remote desktop, as the fallback.
  bool get phone => accessibility != null;

  /// Why it did not start, in Rust's words, and the FFI code the page
  /// words it by.
  final String? error, errorCode;
}

/// The endpoint agents on this computer connect to: MCP and REST on
/// 127.0.0.1 only, behind a bearer token.
@immutable
class ComputerUseGateway {
  const ComputerUseGateway({
    this.enabled = false,
    this.running = false,
    this.port = defaultPort,
    this.url,
    this.mcpUrl,
    this.token,
    this.error,
    this.errorCode,
  });

  factory ComputerUseGateway.fromJson(Object? json) {
    final data = _map(json);
    final port = _int(data['port']);
    return ComputerUseGateway(
      enabled: data['enabled'] == true,
      running: data['running'] == true,
      port: port != null && port > 0 && port < 65536 ? port : defaultPort,
      url: _text(data['url']),
      mcpUrl: _text(data['mcp_url']),
      token: _text(data['token']),
      error: _text(data['error']),
      errorCode: _text(data['error_code']),
    );
  }

  static const defaultPort = 47391;

  final bool enabled, running;
  final int port;

  /// `http://127.0.0.1:PORT` and its `/mcp`, while it runs.
  final String? url, mcpUrl;

  /// The bearer token agents send: a secret, masked on screen.
  final String? token;

  /// Why it did not start, in Rust's words, and the FFI code the page
  /// words it by (`ADDRESS_IN_USE` for a port another program holds).
  final String? error, errorCode;

  /// REST lives under `/v1` of [url].
  String? get restUrl => url == null ? null : '$url/v1';
}

/// Where a computer agents can use comes from.
enum AgentComputerSource {
  /// This computer, while agents may use it.
  thisComputer,

  /// A remote desktop the app remembers (its vault, while open).
  remembered,

  /// Added here, by invitation or from a viewer session.
  added,

  /// A source this build does not know.
  other;

  static AgentComputerSource parse(Object? raw) => switch (raw) {
    'this' => thisComputer,
    'remembered' => remembered,
    'added' => added,
    _ => other,
  };
}

DateTime? _observedAt(Object? value) {
  final ms = _int(value);
  if (ms == null || ms <= 0 || ms > 8640000000000000) return null;
  return DateTime.fromMillisecondsSinceEpoch(ms);
}

/// Refreshing this record never opens or keeps a remote connection.
@immutable
class AgentRecovery {
  const AgentRecovery._(
    this.picture,
    this.lastPicture,
    this.retry,
    this.nativeIdle,
    this.desktopIdle,
    this.application,
    this.reportedAt,
  );

  static AgentRecovery? fromJson(Object? json) {
    final data = _map(json);
    if (data.isEmpty) return null;
    final application = _map(data['application']);
    int? seconds(String key) {
      final ms = _int(data[key]);
      return ms == null || ms < 0 ? null : (ms + 999) ~/ 1000;
    }

    return AgentRecovery._(
      _text(data['picture']),
      _observedAt(_map(data['last_picture'])['observed_at']),
      seconds('native_retry_in_ms'),
      seconds('native_idle_in_ms'),
      seconds('desktop_idle_in_ms'),
      _text(application['state']),
      _observedAt(application['observed_at']),
    );
  }

  final String? picture, application;
  final int? retry, nativeIdle, desktopIdle;
  final DateTime? lastPicture, reportedAt;
}

/// One computer agents can use.
@immutable
class AgentComputer {
  const AgentComputer({
    required this.id,
    required this.name,
    this.source = AgentComputerSource.added,
    this.native = false,
    this.desktop = false,
    this.connected = false,
    this.recovery,
  });

  final AgentRecovery? recovery;

  /// Null without an id, which nothing could address.
  static AgentComputer? fromJson(Object? json) {
    final data = _map(json);
    final id = _text(data['id']);
    if (id == null) return null;
    return AgentComputer(
      id: id,
      name: _text(data['name']) ?? id,
      source: AgentComputerSource.parse(data['source']),
      native: data['native'] == true,
      desktop: data['desktop'] == true,
      connected: data['connected'] == true,
      recovery: AgentRecovery.fromJson(data['recovery']),
    );
  }

  final String id, name;
  final AgentComputerSource source;

  /// A computer invitation is known: agents use its own service.
  final bool native;

  /// A desktop invitation is known: agents can drive its remote desktop,
  /// the fallback, or the only way when [native] is not.
  final bool desktop;

  /// Agents are connected to it now.
  final bool connected;

  /// Only what was added here is renamed or removed here.
  bool get editable => source == AgentComputerSource.added;
}

/// `computer_use_status`, which every change answers too.
@immutable
class ComputerUseStatus {
  const ComputerUseStatus({
    this.supported = ComputerUseSupport.none,
    this.host = const ComputerUseHost(),
    this.gateway = const ComputerUseGateway(),
    this.computers = const [],
    this.addedUnavailable = false,
  });

  factory ComputerUseStatus.fromJson(Map<String, dynamic> json) =>
      ComputerUseStatus(
        supported: ComputerUseSupport.fromJson(json['supported']),
        host: ComputerUseHost.fromJson(json['host']),
        gateway: ComputerUseGateway.fromJson(json['gateway']),
        computers: [
          for (final c
              in json['computers'] is List
                  ? json['computers'] as List
                  : const [])
            ?AgentComputer.fromJson(c),
        ],
        addedUnavailable: json['added'] == 'unavailable',
      );

  /// Nothing for agents: a phone, or a library without computer use.
  static const none = ComputerUseStatus();

  final ComputerUseSupport supported;
  final ComputerUseHost host;
  final ComputerUseGateway gateway;
  final List<AgentComputer> computers;

  /// The computers added here cannot be read now: what seals them on this
  /// computer (the Keychain, Windows' protection) refused, locked or
  /// denied. They are kept as they were and left out of [computers];
  /// adding, renaming or removing one is `AGENT_COMPUTERS_UNAVAILABLE`
  /// until it answers.
  final bool addedUnavailable;

  AgentComputer? computer(String id) {
    for (final c in computers) {
      if (c.id == id) return c;
    }
    return null;
  }
}

/// Which way agents reach a computer, as a check found it.
enum ComputerUsePath {
  native,
  desktop,
  none;

  static ComputerUsePath parse(Object? raw) => switch (raw) {
    'native' => native,
    'desktop' => desktop,
    _ => none,
  };
}

/// One way to a computer, tried: whether it answered, and why not.
@immutable
class ComputerUseProbe {
  const ComputerUseProbe({
    this.ok = false,
    this.code,
    this.message,
    this.os,
    this.hostname,
  });

  factory ComputerUseProbe.fromJson(Object? json) {
    final data = _map(json);
    return ComputerUseProbe(
      ok: data['ok'] == true,
      code: _text(data['code']),
      message: _text(data['message']),
      os: _text(data['os']),
      hostname: _text(data['hostname']),
    );
  }

  final bool ok;

  /// The FFI's `ErrorCode` when it did not answer.
  final String? code;
  final String? message;

  /// What the computer says it is: native only.
  final String? os, hostname;
}

/// `computer_use_check`: the way agents would take, and each way's answer.
@immutable
class ComputerUseCheck {
  final DateTime? observedAt;

  const ComputerUseCheck({
    this.observedAt,
    this.path = ComputerUsePath.none,
    this.native = const ComputerUseProbe(),
    this.desktop = const ComputerUseProbe(),
  });

  factory ComputerUseCheck.fromJson(Map<String, dynamic> json) =>
      ComputerUseCheck(
        observedAt: _observedAt(json['observed_at']),
        path: ComputerUsePath.parse(json['path']),
        native: ComputerUseProbe.fromJson(json['native']),
        desktop: ComputerUseProbe.fromJson(json['desktop']),
      );

  final ComputerUsePath path;
  final ComputerUseProbe native, desktop;
}

/// `computer_use_preview`: a small screenshot, as an agent would see it.
@immutable
class ComputerUsePreview {
  final DateTime? observedAt;

  const ComputerUsePreview({
    this.observedAt,
    required this.bytes,
    this.width = 0,
    this.height = 0,
    this.tier = ComputerUsePath.native,
  });

  /// Throws a [FormatException] when the picture is not base64.
  factory ComputerUsePreview.fromJson(Map<String, dynamic> json) =>
      ComputerUsePreview(
        observedAt: _observedAt(json['observed_at']),
        bytes: base64Decode(_text(json['data']) ?? ''),
        width: _int(json['width']) ?? 0,
        height: _int(json['height']) ?? 0,
        tier: ComputerUsePath.parse(json['tier']),
      );

  /// The encoded picture, JPEG or PNG.
  final Uint8List bytes;
  final int width, height;

  /// The way it was taken: [ComputerUsePath.native] or the remote desktop.
  final ComputerUsePath tier;
}

/// Computer use's ops of the desktop call. Each change answers the
/// [ComputerUseStatus] it left. A refusal is a `DesktopCallException` with
/// the FFI's code, `UNSUPPORTED` where this computer cannot do that.
abstract interface class ComputerUseApi {
  Future<List<Map<String, dynamic>>> computerUseTools();
  Future<Map<String, dynamic>> computerUseTool(
    String id,
    String name,
    Map<String, Object?> arguments,
  );
  Future<List<Map<String, dynamic>>> computerUseActivity(String id);
  Future<void> computerUseStopSteps(String id);

  Future<ComputerUseStatus> computerUseStatus();

  /// Starts what the saved settings say: once, at start-up.
  Future<ComputerUseStatus> computerUseRestore();

  /// Whether agents may use this computer, and its commands and files.
  Future<ComputerUseStatus> computerUseSetHost({
    required bool enabled,
    required bool shell,
    required bool files,
  });

  /// The local endpoint on or off, on [port] when given. Throws
  /// `ADDRESS_IN_USE` for a port another program holds.
  Future<ComputerUseStatus> computerUseSetGateway({
    required bool enabled,
    int? port,
  });

  /// A new gateway token: agents set up with the old one must be set up
  /// again.
  Future<ComputerUseStatus> computerUseResetToken();

  /// Adds a computer by its `pbc1` or `pbd1` invitation. This and the
  /// other changes of the added computers throw
  /// `AGENT_COMPUTERS_UNAVAILABLE` while they cannot be read
  /// ([ComputerUseStatus.addedUnavailable]).
  Future<ComputerUseStatus> computerUseAdd(String invitation, {String? name});

  /// Adds the computer the live remote-desktop viewer shows.
  Future<ComputerUseStatus> computerUseAddSession({String? name});
  Future<ComputerUseStatus> computerUseRemove(String id);
  Future<ComputerUseStatus> computerUseRename(String id, String name);

  /// A single JPEG video session, following explicit local confirmation.
  Future<ComputerUseStatus> computerUseLegacyVideo(String id);

  /// Tries each way to the computer [id].
  Future<ComputerUseCheck> computerUseCheck(String id);

  /// A screenshot of [id] whose longest side is at most [maxSize].
  Future<ComputerUsePreview> computerUsePreview(String id, {int? maxSize});
}

/// [ComputerUseApi] over the desktop call: [computerUseCall] sends one op
/// and answers its `data`, or throws the FFI's refusal.
mixin ComputerUseCalls implements ComputerUseApi {
  @protected
  Future<Map<String, dynamic>> computerUseCall(
    String op, [
    Map<String, Object?> args = const {},
  ]);

  @override
  Future<List<Map<String, dynamic>>> computerUseTools() async =>
      ((await computerUseCall('computer_use_tools'))['tools'] as List)
          .map(_map)
          .toList();
  @override
  Future<Map<String, dynamic>> computerUseTool(
    String id,
    String name,
    Map<String, Object?> arguments,
  ) => computerUseCall('computer_use_tool', {
    'id': id,
    'name': name,
    'arguments': arguments,
  });
  @override
  Future<List<Map<String, dynamic>>> computerUseActivity(String id) async =>
      ((await computerUseCall('computer_use_activity', {'id': id}))['events']
              as List)
          .map(_map)
          .toList();
  @override
  Future<void> computerUseStopSteps(String id) async {
    await computerUseCall('computer_use_stop_steps', {'id': id});
  }

  Future<ComputerUseStatus> _status(
    String op, [
    Map<String, Object?> args = const {},
  ]) async => ComputerUseStatus.fromJson(await computerUseCall(op, args));

  @override
  Future<ComputerUseStatus> computerUseStatus() =>
      _status('computer_use_status');

  @override
  Future<ComputerUseStatus> computerUseRestore() =>
      _status('computer_use_restore');

  @override
  Future<ComputerUseStatus> computerUseSetHost({
    required bool enabled,
    required bool shell,
    required bool files,
  }) => _status('computer_use_set_host', {
    'enabled': enabled,
    'shell': shell,
    'files': files,
  });

  @override
  Future<ComputerUseStatus> computerUseSetGateway({
    required bool enabled,
    int? port,
  }) =>
      _status('computer_use_set_gateway', {'enabled': enabled, 'port': ?port});

  @override
  Future<ComputerUseStatus> computerUseResetToken() =>
      _status('computer_use_reset_token');

  @override
  Future<ComputerUseStatus> computerUseAdd(String invitation, {String? name}) =>
      _status('computer_use_add', {'invitation': invitation, 'name': ?name});

  @override
  Future<ComputerUseStatus> computerUseAddSession({String? name}) =>
      _status('computer_use_add_session', {'name': ?name});

  @override
  Future<ComputerUseStatus> computerUseRemove(String id) =>
      _status('computer_use_remove', {'id': id});

  @override
  Future<ComputerUseStatus> computerUseRename(String id, String name) =>
      _status('computer_use_rename', {'id': id, 'name': name});

  @override
  Future<ComputerUseStatus> computerUseLegacyVideo(String id) =>
      _status('computer_use_legacy_video', {'id': id});

  @override
  Future<ComputerUseCheck> computerUseCheck(String id) async =>
      ComputerUseCheck.fromJson(
        await computerUseCall('computer_use_check', {'id': id}),
      );

  @override
  Future<ComputerUsePreview> computerUsePreview(
    String id, {
    int? maxSize,
  }) async => ComputerUsePreview.fromJson(
    await computerUseCall('computer_use_preview', {
      'id': id,
      'max_size': ?maxSize,
    }),
  );
}

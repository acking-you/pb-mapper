import 'dart:convert';

import 'package:pb_mapper_ui/src/ffi/desktop_api.dart';

/// Computer use as Rust keeps it, in memory: see [FakeComputerUse].
class FakeComputerUseState {
  /// What this platform can do: nothing until a test says otherwise, as on
  /// a phone, so every other test's pages look as they did.
  ComputerUseSupport supported = ComputerUseSupport.none;

  /// Agents may use this computer, with commands and files.
  bool hostEnabled = false, shell = false, files = false;

  /// On a phone, whether its accessibility service is on; null on a
  /// computer.
  bool? accessibility;

  /// The endpoint agents connect to.
  bool gatewayEnabled = false;
  int port = ComputerUseGateway.defaultPort;
  String token = 'pbcu-fake-token-1';
  int _tokens = 1;

  /// The computers added or remembered; this one is listed while agents may
  /// use it.
  final computers = <AgentComputer>[];

  /// What seals the added computers refuses now, as a locked or denied
  /// Keychain does: status says so and lists none of them, and changing
  /// them is refused.
  bool addedUnavailable = false;

  /// What checking a computer answers, by id; otherwise both ways answer
  /// and agents go native.
  final checks = <String, ComputerUseCheck>{};

  /// Each added computer's service, by id: an invitation for one already
  /// listed is refused.
  final _services = <String, String>{};
  int _ids = 0;

  /// Lists a computer as Rust would after adding it.
  AgentComputer addComputer(
    String name, {
    AgentComputerSource source = AgentComputerSource.added,
    bool native = true,
    bool desktop = true,
    bool connected = false,
  }) {
    final computer = AgentComputer(
      id: 'c${++_ids}',
      name: name,
      source: source,
      native: native,
      desktop: desktop,
      connected: connected,
    );
    computers.add(computer);
    _services[computer.id] = name.toLowerCase();
    return computer;
  }

  /// Everything a desktop can do: macOS or Windows, which also remember.
  void supportAll() => supported = const ComputerUseSupport(
    host: true,
    gateway: true,
    remember: true,
  );

  /// An Android phone: agents use it through its accessibility service, its
  /// host standing alone, with no endpoint and no computers added here.
  void supportPhone({bool accessibility = false}) {
    supported = const ComputerUseSupport(host: true);
    this.accessibility = accessibility;
  }
}

/// A 1×1 PNG, the picture every preview answers.
final fakePreviewPng = base64Decode(
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=',
);

/// Computer use's ops for a desktop fake, answering from [computerUse].
/// Agents' use of this computer rides on the fake's desktop host as Rust's
/// does: it runs while the app's own host shares with control allowed, and
/// otherwise says why not. Every op is logged through [logComputerUse], so
/// the desktop fake's `failNext` scripts its refusals too.
mixin FakeComputerUse implements ComputerUseApi {
  @override
  Future<List<Map<String, dynamic>>> computerUseTools() async => [
    {
      'name': 'computer_status',
      'description': 'Status',
      'inputSchema': {'properties': <String, dynamic>{}},
    },
  ];
  @override
  Future<Map<String, dynamic>> computerUseTool(
    String id,
    String name,
    Map<String, Object?> arguments,
  ) async {
    logComputerUse('computer_use_tool', {
      'id': id,
      'name': name,
      'arguments': arguments,
    });
    if (name == 'screenshot') {
      return {
        'ok': true,
        'result': <String, dynamic>{
          'capture': 42,
          'width': 100,
          'height': 50,
          'tier': 'desktop',
        },
        'images': [
          {'data': base64Encode(fakePreviewPng)},
        ],
      };
    }
    return {
      'ok': true,
      'result': <String, dynamic>{
        'completed': (arguments['steps'] as List?)?.length,
      },
    };
  }

  @override
  Future<List<Map<String, dynamic>>> computerUseActivity(String id) async => [];
  @override
  Future<void> computerUseStopSteps(String id) async {}

  final computerUse = FakeComputerUseState();

  /// Logs [op] as every other call of the desktop fake, throwing what was
  /// scripted for it.
  void logComputerUse(String op, [Map<String, Object?> args = const {}]);

  /// This app's desktop host, which agents' use of this computer rides on.
  DesktopHostSnapshot get computerUseDesktopHost;

  /// A remote-desktop viewer is connected.
  bool get computerUseViewerLive;

  ComputerUseBlock? get _blocked {
    // Rust's `unsupported`, which reads as other.
    if (!computerUse.supported.host) return ComputerUseBlock.other;
    final snapshot = computerUseDesktopHost;
    if (snapshot.host case final host?) {
      return host.controlAllowed ? null : ComputerUseBlock.viewOnly;
    }
    // As Rust: the service shares the desktop, or holds it to.
    final background = snapshot.background;
    if (background != null && (background.enabled || background.configured)) {
      return ComputerUseBlock.backgroundService;
    }
    return ComputerUseBlock.noDesktopHost;
  }

  /// What `computer_use_status` answers now.
  ComputerUseStatus get computerUseSnapshot {
    final s = computerUse;
    if (s.accessibility case final accessibility?) {
      // As Rust on Android: no desktop to wait for.
      final running = s.hostEnabled;
      return ComputerUseStatus(
        supported: s.supported,
        host: ComputerUseHost(
          enabled: s.hostEnabled,
          running: running,
          service: running ? 'computer:android-1a2b3c4d' : null,
          invitation: running ? 'pbc1.android.SECRET-AGENT-TOKEN-0001' : null,
          shell: s.shell,
          files: s.files,
          accessibility: accessibility,
        ),
      );
    }
    final blocked = _blocked;
    final running = s.hostEnabled && blocked == null;
    final service = computerUseDesktopHost.host?.service ?? 'desktop:here';
    final name = service.startsWith('desktop:')
        ? service.substring('desktop:'.length)
        : service;
    final listening = s.supported.gateway && s.gatewayEnabled;
    final url = 'http://127.0.0.1:${s.port}';
    return ComputerUseStatus(
      supported: s.supported,
      host: ComputerUseHost(
        enabled: s.hostEnabled,
        running: running,
        service: running ? 'computer:$name' : null,
        invitation: running ? 'pbc1.$name.SECRET-AGENT-TOKEN-0001' : null,
        shell: s.shell,
        files: s.files,
        blocked: blocked,
      ),
      gateway: ComputerUseGateway(
        enabled: s.gatewayEnabled,
        running: listening,
        port: s.port,
        url: listening ? url : null,
        mcpUrl: listening ? '$url/mcp' : null,
        token: listening ? s.token : null,
      ),
      computers: [
        if (running)
          AgentComputer(
            id: 'this',
            name: name,
            source: AgentComputerSource.thisComputer,
            native: true,
            desktop: true,
          ),
        for (final c in s.computers)
          if (!s.addedUnavailable || c.source != AgentComputerSource.added) c,
      ],
      addedUnavailable: s.addedUnavailable,
    );
  }

  /// As Rust: the added computers must be read before they change.
  void _needAdded() {
    if (computerUse.addedUnavailable) {
      throw const DesktopCallException(
        'AGENT_COMPUTERS_UNAVAILABLE',
        'the keychain did not unlock them',
      );
    }
  }

  AgentComputer _listed(String id) {
    for (final c in computerUseSnapshot.computers) {
      if (c.id == id) return c;
    }
    throw DesktopCallException('NOT_FOUND', 'no computer $id');
  }

  int _added(String id) => computerUse.computers.indexWhere((c) => c.id == id);

  @override
  Future<ComputerUseStatus> computerUseStatus() async {
    logComputerUse('computer_use_status');
    return computerUseSnapshot;
  }

  @override
  Future<ComputerUseStatus> computerUseRestore() async {
    logComputerUse('computer_use_restore');
    return computerUseSnapshot;
  }

  @override
  Future<ComputerUseStatus> computerUseSetHost({
    required bool enabled,
    required bool shell,
    required bool files,
  }) async {
    logComputerUse('computer_use_set_host', {
      'enabled': enabled,
      'shell': shell,
      'files': files,
    });
    computerUse
      ..hostEnabled = enabled
      ..shell = shell
      ..files = files;
    return computerUseSnapshot;
  }

  @override
  Future<ComputerUseStatus> computerUseSetGateway({
    required bool enabled,
    int? port,
  }) async {
    logComputerUse('computer_use_set_gateway', {
      'enabled': enabled,
      'port': ?port,
    });
    final s = computerUse;
    s
      ..port = port ?? s.port
      ..gatewayEnabled = enabled;
    return computerUseSnapshot;
  }

  @override
  Future<ComputerUseStatus> computerUseResetToken() async {
    logComputerUse('computer_use_reset_token');
    computerUse.token = 'pbcu-fake-token-${++computerUse._tokens}';
    return computerUseSnapshot;
  }

  @override
  Future<ComputerUseStatus> computerUseAdd(
    String invitation, {
    String? name,
  }) async {
    logComputerUse('computer_use_add', {
      'invitation': invitation,
      'name': ?name,
    });
    final text = invitation.trim();
    final native = text.startsWith('pbc1.');
    final service = native || text.startsWith('pbd1.')
        ? RegExp(r'^[a-z0-9-]+').stringMatch(text.substring(5))
        : null;
    if (service == null) {
      throw const DesktopCallException(
        'INVALID_INVITATION',
        'not a computer or desktop invitation',
      );
    }
    _needAdded();
    if (computerUse._services.containsValue(service)) {
      throw DesktopCallException('ALREADY_EXISTS', '$service is listed');
    }
    final computer = computerUse.addComputer(
      name ?? service,
      native: native,
      desktop: true,
    );
    computerUse._services[computer.id] = service;
    return computerUseSnapshot;
  }

  @override
  Future<ComputerUseStatus> computerUseAddSession({String? name}) async {
    logComputerUse('computer_use_add_session', {'name': ?name});
    if (!computerUseViewerLive) {
      throw const DesktopCallException(
        'NOT_FOUND',
        'no remote desktop session is live',
      );
    }
    _needAdded();
    final service = (name ?? 'remote').toLowerCase();
    if (computerUse._services.containsValue(service)) {
      throw DesktopCallException('ALREADY_EXISTS', '$service is listed');
    }
    computerUse.addComputer(name ?? 'remote', native: false, desktop: true);
    return computerUseSnapshot;
  }

  @override
  Future<ComputerUseStatus> computerUseRemove(String id) async {
    logComputerUse('computer_use_remove', {'id': id});
    _needAdded();
    computerUse.computers.removeAt(_added(id));
    computerUse._services.remove(id);
    return computerUseSnapshot;
  }

  @override
  Future<ComputerUseStatus> computerUseRename(String id, String name) async {
    logComputerUse('computer_use_rename', {'id': id, 'name': name});
    _needAdded();
    final at = _added(id);
    final c = computerUse.computers[at];
    computerUse.computers[at] = AgentComputer(
      id: c.id,
      name: name.trim(),
      source: c.source,
      native: c.native,
      desktop: c.desktop,
      connected: c.connected,
    );
    return computerUseSnapshot;
  }

  @override
  Future<ComputerUseStatus> computerUseLegacyVideo(String id) async {
    logComputerUse('computer_use_legacy_video', {'id': id});
    _listed(id);
    return computerUseSnapshot;
  }

  @override
  Future<ComputerUseCheck> computerUseCheck(String id) async {
    logComputerUse('computer_use_check', {'id': id});
    final c = _listed(id);
    return computerUse.checks[id] ??
        ComputerUseCheck(
          path: ComputerUsePath.native,
          native: ComputerUseProbe(ok: true, os: 'macos', hostname: c.name),
          desktop: const ComputerUseProbe(ok: true),
        );
  }

  @override
  Future<ComputerUsePreview> computerUsePreview(
    String id, {
    int? maxSize,
  }) async {
    logComputerUse('computer_use_preview', {'id': id, 'max_size': ?maxSize});
    _listed(id);
    return ComputerUsePreview(bytes: fakePreviewPng, width: 1568, height: 882);
  }
}

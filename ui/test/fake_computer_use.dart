import 'dart:convert';
import 'dart:typed_data';

import 'package:pb_mapper_ui/src/ffi/desktop_api.dart';

/// Computer use as Rust keeps it, in memory: see [FakeComputerUse].
class FakeComputerUseState {
  /// What this platform can do: nothing until a test says otherwise, as on
  /// a phone, so every other test's pages look as they did.
  ComputerUseSupport supported = ComputerUseSupport.none;

  /// Agents may use this computer, with commands and files.
  bool hostEnabled = false, shell = false, files = false;
  String? hostError;

  /// The endpoint agents connect to.
  bool gatewayEnabled = false;
  int port = ComputerUseGateway.defaultPort;
  String token = 'pbcu-fake-token-1';
  int _tokens = 1;

  /// The token exists: made when the endpoint is first turned on, or reset,
  /// and said from then on, whether or not the endpoint runs.
  bool _tokenMade = false;

  /// Why the endpoint did not start, as `computer_use_restore` found it,
  /// and its code.
  String? gatewayError, gatewayErrorCode;

  /// The picture a preview answers: a 1×1 PNG unless a test gives another.
  Uint8List previewPicture = fakePreviewPng;

  /// Ports another program holds: the endpoint cannot listen there.
  final portsInUse = <int>{};

  /// The computers added or remembered; this one is listed while agents may
  /// use it.
  final computers = <AgentComputer>[];

  /// What seals the added computers refuses now, as a locked or denied
  /// Keychain does: status says so and lists none of them, and changing
  /// them is refused.
  bool addedUnavailable = false;

  /// What checking a computer answers, by id; otherwise each way it has
  /// answers.
  final checks = <String, ComputerUseCheck>{};

  /// Which way a preview of each computer comes, by id; native by default.
  final previewTiers = <String, ComputerUsePath>{};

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
  final computerUse = FakeComputerUseState();

  /// Logs [op] as every other call of the desktop fake, throwing what was
  /// scripted for it.
  void logComputerUse(String op, [Map<String, Object?> args = const {}]);

  /// This app's desktop host, which agents' use of this computer rides on.
  DesktopHostSnapshot get computerUseDesktopHost;

  /// A remote-desktop viewer is connected.
  bool get computerUseViewerLive;

  ComputerUseBlock? get _blocked {
    if (!computerUse.supported.host) return ComputerUseBlock.unsupported;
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
    final blocked = _blocked;
    final running = s.hostEnabled && blocked == null;
    final service = computerUseDesktopHost.host?.service ?? 'desktop:here';
    final name = service.startsWith('desktop:')
        ? service.substring('desktop:'.length)
        : service;
    final listening =
        s.supported.gateway && s.gatewayEnabled && s.gatewayError == null;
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
        error: s.hostError,
      ),
      gateway: ComputerUseGateway(
        enabled: s.gatewayEnabled,
        running: listening,
        port: s.port,
        url: listening ? url : null,
        mcpUrl: listening ? '$url/mcp' : null,
        token: s._tokenMade || listening ? s.token : null,
        error: s.gatewayError,
        errorCode: s.gatewayErrorCode,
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

  void _needHost() {
    if (!computerUse.supported.host) {
      throw const DesktopCallException('UNSUPPORTED', 'not on this computer');
    }
  }

  void _needGateway() {
    if (!computerUse.supported.gateway) {
      throw const DesktopCallException('UNSUPPORTED', 'not on this computer');
    }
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

  /// An added computer, which alone is renamed or removed.
  int _added(String id) {
    final computer = _listed(id);
    if (!computer.editable) {
      throw DesktopCallException('INVALID_ARGUMENT', '$id was not added here');
    }
    return computerUse.computers.indexWhere((c) => c.id == id);
  }

  @override
  Future<ComputerUseStatus> computerUseStatus() async {
    logComputerUse('computer_use_status');
    return computerUseSnapshot;
  }

  @override
  Future<ComputerUseStatus> computerUseRestore() async {
    logComputerUse('computer_use_restore');
    final s = computerUse;
    if (s.gatewayEnabled && s.portsInUse.contains(s.port)) {
      s
        ..gatewayError = 'another program listens on port ${s.port}'
        ..gatewayErrorCode = 'ADDRESS_IN_USE';
    }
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
    _needHost();
    computerUse
      ..hostEnabled = enabled
      ..shell = shell
      ..files = files;
    return computerUseSnapshot;
  }

  /// As Rust: a port another program holds is refused and changes nothing,
  /// the endpoint staying as it was, on the port it had.
  @override
  Future<ComputerUseStatus> computerUseSetGateway({
    required bool enabled,
    int? port,
  }) async {
    logComputerUse('computer_use_set_gateway', {
      'enabled': enabled,
      'port': ?port,
    });
    _needGateway();
    final s = computerUse;
    final next = port ?? s.port;
    if (next < 1 || next > 65535) {
      throw DesktopCallException('INVALID_ARGUMENT', 'no port $next');
    }
    if (enabled && s.portsInUse.contains(next)) {
      throw DesktopCallException('ADDRESS_IN_USE', '127.0.0.1:$next is in use');
    }
    s
      ..port = next
      ..gatewayEnabled = enabled
      .._tokenMade = s._tokenMade || enabled
      ..gatewayError = null
      ..gatewayErrorCode = null;
    return computerUseSnapshot;
  }

  @override
  Future<ComputerUseStatus> computerUseResetToken() async {
    logComputerUse('computer_use_reset_token');
    _needGateway();
    computerUse
      ..token = 'pbcu-fake-token-${++computerUse._tokens}'
      .._tokenMade = true;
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
    _needGateway();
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
    _needGateway();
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
    _needGateway();
    _needAdded();
    computerUse.computers.removeAt(_added(id));
    computerUse._services.remove(id);
    return computerUseSnapshot;
  }

  @override
  Future<ComputerUseStatus> computerUseRename(String id, String name) async {
    logComputerUse('computer_use_rename', {'id': id, 'name': name});
    _needGateway();
    if (name.trim().isEmpty) {
      throw const DesktopCallException('INVALID_ARGUMENT', 'an empty name');
    }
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
  Future<ComputerUseCheck> computerUseCheck(String id) async {
    logComputerUse('computer_use_check', {'id': id});
    _needGateway();
    final c = _listed(id);
    if (computerUse.checks[id] case final check?) return check;
    return ComputerUseCheck(
      path: c.native
          ? ComputerUsePath.native
          : c.desktop
          ? ComputerUsePath.desktop
          : ComputerUsePath.none,
      native: c.native
          ? ComputerUseProbe(ok: true, os: 'macos', hostname: c.name)
          : const ComputerUseProbe(
              code: 'SERVER_UNREACHABLE',
              message: 'the computer serves no agents',
            ),
      desktop: c.desktop
          ? const ComputerUseProbe(ok: true)
          : const ComputerUseProbe(
              code: 'NOT_FOUND',
              message: 'no desktop invitation',
            ),
    );
  }

  @override
  Future<ComputerUsePreview> computerUsePreview(
    String id, {
    int? maxSize,
  }) async {
    logComputerUse('computer_use_preview', {'id': id, 'max_size': ?maxSize});
    _needGateway();
    _listed(id);
    return ComputerUsePreview(
      bytes: computerUse.previewPicture,
      width: 1568,
      height: 882,
      tier: computerUse.previewTiers[id] ?? ComputerUsePath.native,
    );
  }
}

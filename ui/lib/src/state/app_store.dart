import 'dart:async';
import 'dart:io' show Directory, Platform;
import 'desktop_store.dart';

import 'package:flutter/foundation.dart';
import 'package:path_provider/path_provider.dart';
import 'package:pb_mapper_ui/src/common/polling.dart';
import 'package:pb_mapper_ui/src/common/state_change.dart';
import 'package:pb_mapper_ui/src/ffi/pb_mapper_api.dart';
import 'package:pb_mapper_ui/src/ffi/pb_mapper_service.dart';
import 'package:pb_mapper_ui/src/ffi/remote_computer_vault.dart';
import 'package:pb_mapper_ui/src/state/remote_computers.dart';
import 'package:pb_mapper_ui/src/state/remote_service.dart';
import 'package:pb_mapper_ui/src/state/sharing_prefs.dart';
import 'package:pb_mapper_ui/src/state/tunnel.dart';

export 'package:pb_mapper_ui/src/state/remote_service.dart';

/// Where the relay stands, as far as this window knows.
enum RelayState {
  /// No address configured.
  unset,

  /// An address, but no answer yet.
  checking,
  online,
  offline,
}

/// Everything the pages show, read once and kept fresh in one place.
///
/// Each page used to fetch its own copy and subscribe to the change stream
/// separately, so the same list was read three times after one click and two
/// pages could disagree for a moment about whether a tunnel was up. The pages
/// and the galaxy now listen to this, and every write goes through it.
///
/// Freshness comes from the Rust change stream (a tunnel's state moving, a
/// terminal command, a config edit), a slow relay check, since nothing on this
/// side is told when another computer registers a key, and, while one of this
/// computer's tunnels runs, a periodic read of what its events leave out (see
/// [tunnelInterval]).
class AppStore extends ChangeNotifier {
  DesktopStore? _desktop;
  DesktopStore get desktop => _desktop ??= DesktopStore(
    api.desktop,
    onRestartReady: onRestartReady,
    unlockVault: unlockPhoneIdentity,
    sharing: sharing,
  );
  AppStore({
    required this.api,
    Stream<StateChange>? changes,
    this.relayInterval = const Duration(seconds: 12),
    this.tunnelInterval = const Duration(seconds: 6),
    this.onRestartReady,
    this.sharing,
    RemoteComputerVault? vault,
    Future<Directory> Function()? thumbnailDir,
  }) : _changes = changes ?? PbMapperService.changeStream,
       _vault = vault,
       _thumbnailDir = thumbnailDir ?? _defaultThumbnailDir;

  final PbMapperApiClient api;
  final Future<void> Function()? onRestartReady;

  /// What goes with this device's shared screen; none remembered without.
  final SharingPrefs? sharing;
  final Stream<StateChange> _changes;
  final RemoteComputerVault? _vault;
  final Future<Directory> Function() _thumbnailDir;
  RemoteComputerStore? _computers;

  /// The computers this device remembers, read in [start].
  RemoteComputerStore get computers => _computers ??= RemoteComputerStore(
    _vault ?? defaultRemoteComputerVault(),
    thumbnailDir: _thumbnailDir,
  );

  static Future<Directory> _defaultThumbnailDir() async => Directory(
    '${(await getApplicationSupportDirectory()).path}/desktop-thumbnails',
  );

  /// How often the relay is asked what it holds while nothing else asks.
  final Duration relayInterval;

  /// How often this computer's tunnels are read again while one runs. Their
  /// change events say when a tunnel's state or the paths its sessions take
  /// change, but not its session counts or the message a failing one
  /// carries; this read keeps those fresh. A stopped tunnel's read never
  /// changes, and starting one is always announced, so with none running
  /// nothing is read.
  final Duration tunnelInterval;

  ConfigStatus config = const ConfigStatus(
    serverAddress: '',
    keepAliveEnabled: true,
    msgHeaderKey: '',
  );

  /// What this computer shares and what it connects to, oldest first.
  List<Tunnel> shares = const [];
  List<Tunnel> connections = const [];

  /// The relay's last answer, or null before the first one.
  ServerStatusDetail? relay;

  /// Whether the first read finished, so a page can tell "nothing yet" from
  /// "nothing at all".
  bool loaded = false;

  bool _checking = false;
  int _relayAsk = 0;

  /// The config writes, one after another: each sends the whole config,
  /// taking what it does not change from [config], which must then be what
  /// the write before it left rather than what was there when it was asked.
  Future<void> _configWrites = Future.value();
  bool _started = false;
  bool _disposed = false;
  ChangeSubscription? _subscription;
  Timer? _relayTimer;
  Timer? _tunnelTimer;
  final Completer<bool> _firstRead = Completer<bool>();

  String get relayAddress => config.serverAddress.trim();

  bool get hasRelay => relayAddress.isNotEmpty;

  RelayState get relayState {
    if (!hasRelay) return RelayState.unset;
    final relay = this.relay;
    if (relay == null) return RelayState.checking;
    return relay.serverAvailable ? RelayState.online : RelayState.offline;
  }

  /// Every tunnel this computer owns, shares first.
  List<Tunnel> get tunnels => [...shares, ...connections];

  /// Who this computer's credential is to the relay, read with each relay
  /// check: it decides which namespace this computer's own tunnels are in,
  /// and whether every namespace is in view.
  RelayIdentity identity = RelayIdentity.unknown;

  /// The administrator listing of every namespace's services, while this
  /// computer holds the administrator key and the relay answers it.
  List<RelayService>? _everyService;

  /// This computer's own namespace: a temporary credential's key id, or the
  /// administrator's, 0.
  int get ownNamespace =>
      identity.role == RelayRole.temporary ? identity.keyId ?? 0 : 0;

  /// The key id of this computer's credential: a temporary credential's
  /// id, 0 for the administrator key; null until it is known. Remote
  /// desktop trust binds to the credential, not to a namespace, which a
  /// temporary key can share with others (D29).
  int? get credentialKeyId => switch (identity.role) {
    RelayRole.admin => 0,
    RelayRole.temporary => identity.keyId,
    RelayRole.none => null,
  };

  /// Every service the relay lists right now; empty while it is not
  /// answering. With the administrator key, every namespace's: the
  /// administrator can connect to any of them. Otherwise this credential's
  /// own, which is all it can see.
  List<RemoteService> get relayServices {
    final relay = this.relay;
    if (relay == null || !relay.serverAvailable) return const [];
    if (_everyService case final every?) {
      return [
        for (final s in every)
          RemoteService(name: s.name, namespace: s.namespace, owner: s.keyId),
      ];
    }
    return [
      for (final name in relay.registeredServices)
        RemoteService(name: name, namespace: ownNamespace),
    ];
  }

  /// Services on the relay that this computer does not share itself: what
  /// there is to connect to, by name. A remote desktop's service is not a
  /// tunnel's to connect to: it is in Remote desktop (D26).
  List<RemoteService> get remoteServices {
    final mine = {for (final s in shares) s.key};
    return [
      for (final s in relayServices)
        if (!s.isDesktop &&
            (s.namespace != ownNamespace || !mine.contains(s.name)))
          s,
    ]..sort((a, b) {
      final byName = a.name.compareTo(b.name);
      return byName != 0 ? byName : a.namespace.compareTo(b.namespace);
    });
  }

  /// The desktop services this computer's viewer can reach, by name: what
  /// says a remembered computer is sharing (D22). A temporary credential
  /// sees only its own namespace's services already; the administrator
  /// sees every namespace's, but its viewer connects in its own, 0 (D29).
  Set<String> get desktopServiceNames => {
    for (final s in relayServices)
      if (s.isDesktop && (!identity.isAdmin || s.namespace == 0)) s.name,
  };

  /// The service on the relay that [id] names, if it lists one.
  RemoteService? remoteById(String id) =>
      relayServices.firstWhereOrNull((s) => s.id == id);

  /// The namespace [connection] subscribes in, as the relay knows it: where
  /// a running one was started, else where starting it now would put it.
  int namespaceOf(Tunnel connection) =>
      connection.routedNamespace ?? connection.namespace ?? ownNamespace;

  /// This computer's connection to [service], if it has one.
  Tunnel? connectionTo(RemoteService service) => connections.firstWhereOrNull(
    (c) => c.key == service.name && namespaceOf(c) == service.namespace,
  );

  /// The namespace to connect to [service] in: its own, when that is not
  /// this computer's. Only the administrator key sees such a service.
  int? connectNamespace(RemoteService service) =>
      service.namespace == ownNamespace ? null : service.namespace;

  /// The tunnel of [kind] for [key], if there is one.
  Tunnel? find(TunnelKind kind, String key) =>
      (kind == TunnelKind.share ? shares : connections).firstWhereOrNull(
        (t) => t.key == key,
      );

  /// Completes once [start]'s first read of the config and the tunnels is in,
  /// without waiting for the relay to answer, with whether every read
  /// succeeded.
  Future<bool> get ready => _firstRead.future;

  /// Begin reading and listening. Safe to call more than once.
  Future<void> start() async {
    if (_started) return;
    _started = true;
    _subscription = ChangeSubscription.listen(_changes, {
      StateChangeKind.services,
      StateChangeKind.clients,
      StateChangeKind.server,
      StateChangeKind.config,
    }, _onChange);
    _relayTimer = Timer.periodic(relayInterval, (_) => checkRelay());
    _tunnelTimer = Timer.periodic(tunnelInterval, (_) {
      if (tunnels.any((t) => t.isLive)) unawaited(_loadTunnels());
    });
    unawaited(computers.load());
    await refresh(force: true);
    if (!_disposed) unawaited(desktop.restoreOnStartup());
  }

  /// On Android, unlocks the remembered computers' vault, whose key seals
  /// the phone's identity, so the phone keeps its invitations across
  /// restarts: before the agents' host is restored and before the phone
  /// shares its screen. Nothing elsewhere. Never throws: a vault that stays
  /// locked leaves the phone an identity of this run's.
  Future<void> unlockPhoneIdentity() async {
    if (kIsWeb || !Platform.isAndroid) return;
    try {
      await computers.load();
    } catch (error) {
      debugPrint('The vault did not unlock: $error');
    }
  }

  /// Re-read whatever a burst of changes touched.
  void _onChange(Set<StateChangeKind> kinds) {
    if (_disposed) return;
    if (kinds.contains(StateChangeKind.unknown)) {
      unawaited(refresh());
      return;
    }
    if (kinds.contains(StateChangeKind.services)) unawaited(_loadShares());
    if (kinds.contains(StateChangeKind.clients)) unawaited(_loadConnections());
    // A change of the relay settings asks the relay again anyway, at its new
    // address; one of this computer's own preferences does not.
    if (kinds.contains(StateChangeKind.config)) {
      unawaited(_reloadConfig(server: kinds.contains(StateChangeKind.server)));
    } else if (kinds.contains(StateChangeKind.server)) {
      unawaited(checkRelay());
    }
  }

  Future<void> _reloadConfig({required bool server}) async {
    final before = config;
    await _loadConfig();
    if (!config.sameRelay(before)) {
      await checkRelay(force: true);
    } else if (server) {
      await checkRelay();
    }
  }

  /// Read everything again; [force] makes the relay answer now rather than
  /// from the Rust side's cache.
  Future<void> refresh({bool force = false}) async {
    final read = await Future.wait([_loadConfig(), _loadTunnels()]);
    loaded = true;
    if (!_firstRead.isCompleted) _firstRead.complete(read.every((ok) => ok));
    _notify();
    await checkRelay(force: force);
  }

  /// Ask the relay what it holds. A periodic check gives way to one already
  /// running; a [force]d one does not, and the latest ask owns the answer, so
  /// a slow reply about an old address cannot land after a new one.
  Future<void> checkRelay({bool force = false}) async {
    if (_disposed) return;
    if (!hasRelay) {
      if (relay != null) {
        relay = null;
        _notify();
      }
      return;
    }
    if (_checking && !force) return;
    final ask = ++_relayAsk;
    _checking = true;
    ServerStatusDetail next;
    try {
      next = force
          ? await api.forceRefreshServerStatus()
          : await api.getServerStatusDetail();
    } catch (error) {
      // The relay's own reasons arrive in the status, as sentences for a
      // person. Anything thrown here is a fault in this app, not something
      // the relay said, so it goes to the log rather than the page.
      debugPrint('Checking the relay failed: $error');
      next = const ServerStatusDetail(
        serverAvailable: false,
        registeredServices: [],
        serverMap: '',
        activeConnections: '',
        idleConnections: '',
      );
    }
    // Who this computer is decides what it can see: the administrator key
    // sees every namespace's services, so it asks for all of them. The
    // identity is read from this computer's own credential, without the
    // relay.
    var identity = this.identity;
    try {
      identity = await api.relayIdentity();
    } catch (error) {
      debugPrint('Reading this computer\'s identity failed: $error');
    }
    List<RelayService>? every;
    if (next.serverAvailable && identity.isAdmin) {
      try {
        every = await api.adminServices();
      } catch (error) {
        // This credential's own namespace, from the status, is still there.
        debugPrint('Listing every namespace\'s services failed: $error');
      }
    }
    if (ask != _relayAsk) return;
    _checking = false;
    relay = next;
    this.identity = identity;
    _everyService = every;
    _notify();
  }

  // Each read says whether it succeeded, and keeps what it had when not.

  Future<bool> _loadConfig() async {
    try {
      config = await api.fetchConfig();
      return true;
    } catch (_) {
      // Keep what was there: a failed read is not a cleared config.
      return false;
    } finally {
      _notify();
    }
  }

  Future<bool> _loadShares() async {
    try {
      final next =
          (await api.getServiceConfigs()).map(Tunnel.fromService).toList()
            ..sort((a, b) => a.createdAtMs.compareTo(b.createdAtMs));
      if (!listEquals(next, shares)) {
        shares = next;
        _notify();
      }
      return true;
    } catch (_) {
      return false;
    }
  }

  Future<bool> _loadConnections() async {
    try {
      final next =
          (await api.getClientConfigs()).map(Tunnel.fromClient).toList()
            ..sort((a, b) => a.createdAtMs.compareTo(b.createdAtMs));
      if (!listEquals(next, connections)) {
        connections = next;
        _notify();
      }
      return true;
    } catch (_) {
      return false;
    }
  }

  Future<bool> _loadTunnels() async {
    if (_disposed) return false;
    final read = await Future.wait([_loadShares(), _loadConnections()]);
    return read.every((ok) => ok);
  }

  Future<void> _reload(TunnelKind kind) =>
      kind == TunnelKind.share ? _loadShares() : _loadConnections();

  // --- Writes. Each returns the Rust side's verdict for the caller to show.

  /// Start the tunnel [draft] describes. Accepting the request is not the
  /// same as coming up: follow with [settle] to learn how it went.
  Future<OperationResult> create(TunnelDraft draft) async {
    final result = await _apply(draft);
    await _reload(draft.kind);
    return result;
  }

  Future<OperationResult> _apply(TunnelDraft draft) => switch (draft.kind) {
    TunnelKind.share => api.registerService(
      serviceKey: draft.key,
      localAddress: draft.localAddress,
      protocol: draft.protocol,
      enableEncryption: draft.encrypted,
      enableKeepAlive: draft.keepAlive,
      allowDirect: draft.allowDirect,
      portMapping: draft.portMapping,
    ),
    TunnelKind.connect => api.connectService(
      serviceKey: draft.key,
      localAddress: draft.localAddress,
      protocol: draft.protocol,
      enableKeepAlive: draft.keepAlive,
      namespace: draft.namespace,
      allowDirect: draft.allowDirect,
      portMapping: draft.portMapping,
    ),
  };

  /// Replace [old] with [next], putting [old] back if [next] is refused.
  ///
  /// A share or connection under the same key is replaced in place by the
  /// Rust side. A connection is stopped first, since the new one usually binds
  /// the port the old one holds. A share is not: the Rust side refuses a share
  /// (bad address, relay unreachable) before it touches the one it would
  /// replace, so a refused share edit normally leaves the old share running.
  /// Whatever the refusal left down that was up before is started again.
  Future<OperationResult> update(Tunnel old, TunnelDraft next) async {
    if (old.kind == TunnelKind.connect && old.isLive) {
      await api.disconnectService(old.key);
    }
    final result = await _apply(next);
    if (result.success) {
      if (old.key != next.key) await _remove(old);
    } else if (old.isLive) {
      await _reload(old.kind);
      if (find(old.kind, old.key)?.isLive != true) await _apply(old.draft);
    }
    await _reload(old.kind);
    return result;
  }

  /// Start a stopped tunnel again with what it was saved with.
  Future<OperationResult> resume(Tunnel tunnel) => create(tunnel.draft);

  /// Start [shares] and [connections] again with what they were saved with,
  /// so each takes this computer's credential as it is now. A tunnel keeps
  /// the credential it started with, which a rotated administrator key
  /// leaves useless. Each start takes the relay and credential configured at
  /// that moment, so none starts once they are no longer [relay] and
  /// [credential]: it would land on another relay. A connection is stopped
  /// first, as in [update], for the port it holds. Returns those that did
  /// not start, each with why.
  Future<List<String>> restart({
    required List<String> shares,
    required List<String> connections,
    required String relay,
    required String credential,
  }) async {
    final failed = <String>[];
    Future<void> again(TunnelKind kind, String key) async {
      // Read again: one stopped since the rotation stays stopped.
      await _reload(kind);
      final tunnel = find(kind, key);
      if (tunnel == null || !tunnel.isLive) return;
      if (config.serverAddress != relay || config.msgHeaderKey != credential) {
        failed.add('$key (this computer now uses another relay or key)');
        return;
      }
      if (kind == TunnelKind.connect) await api.disconnectService(key);
      final result = await _apply(tunnel.draft);
      if (!result.success) failed.add('$key (${result.message})');
    }

    for (final key in shares) {
      await again(TunnelKind.share, key);
    }
    for (final key in connections) {
      await again(TunnelKind.connect, key);
    }
    await Future.wait([_reload(TunnelKind.share), _reload(TunnelKind.connect)]);
    return failed;
  }

  /// Stop [tunnel]'s background task, keeping it saved.
  Future<OperationResult> stop(Tunnel tunnel) async {
    final result = tunnel.kind == TunnelKind.share
        ? await api.unregisterService(tunnel.key)
        : await api.disconnectService(tunnel.key);
    await _reload(tunnel.kind);
    return result;
  }

  /// Stop [tunnel] and forget it.
  Future<OperationResult> remove(Tunnel tunnel) async {
    final result = await _remove(tunnel);
    await _reload(tunnel.kind);
    return result;
  }

  Future<OperationResult> _remove(Tunnel tunnel) =>
      tunnel.kind == TunnelKind.share
      ? api.deleteServiceConfig(tunnel.key)
      : api.deleteClientConfig(tunnel.key);

  /// Wait for the tunnel to leave its retry loop, and return where it landed
  /// (null if it never appeared). Retrying counts as unsettled; a relay that
  /// is down keeps it there until [timeout].
  Future<Tunnel?> settle(
    TunnelKind kind,
    String key, {
    Duration timeout = const Duration(seconds: 20),
  }) async {
    await waitUntilSettled(
      timeout: timeout,
      changes: _changes,
      attempt: () async {
        if (_disposed) return true;
        await _reload(kind);
        final tunnel = find(kind, key);
        return tunnel != null && tunnel.health != TunnelHealth.retrying;
      },
    );
    return find(kind, key);
  }

  /// Save the relay's address, this computer's credential and how it
  /// reaches the relay — the carrier it has unless [relayTransport] says
  /// otherwise — then ask the relay whether it answers. When the carrier
  /// changed, the result's `move` lists the tunnels still on the old one:
  /// see [moveCarrier].
  Future<OperationResult> saveRelay({
    required String address,
    required String credential,
    required bool keepAlive,
    RelayTransport? relayTransport,
  }) async {
    final result = await _writeConfig(
      () => api.updateConfig(
        serverAddress: address.trim(),
        keepAlive: keepAlive,
        msgHeaderKey: credential.trim(),
        relayTransport: relayTransport ?? config.relayTransport,
        lanFirst: config.lanFirst,
        lanTransport: config.lanTransport,
      ),
    );
    relay = null;
    _notify();
    await checkRelay(force: true);
    return result;
  }

  Future<OperationResult> setKeepAwake(bool enabled) =>
      _writeConfig(() => api.setKeepAwake(enabled));

  /// Whether this computer tries a local network it shares with the other
  /// end first, saved at once with the relay settings as they are. Nothing
  /// about the relay changed, so it is not asked anything. Running tunnels
  /// and a running remote-desktop host keep what they started with; when it
  /// changed, the result's `lanFirst` lists the tunnels on this relay, under
  /// this credential, that starting again would change: see [restart].
  Future<OperationResult> setLanFirst(bool on) => _writeConfig(
    () => api.updateConfig(
      serverAddress: config.serverAddress,
      keepAlive: config.keepAliveEnabled,
      msgHeaderKey: config.msgHeaderKey,
      relayTransport: config.relayTransport,
      lanFirst: on,
      lanTransport: config.lanTransport,
    ),
  );

  /// What a local network this computer shares with the other end carries
  /// for what it dials, saved at once as [setLanFirst] is. When it changed,
  /// the result's `lanTransport` lists the connections on this relay, under
  /// this credential, that starting again would change: see [restart].
  Future<OperationResult> setLanTransport(LanTransport transport) =>
      _writeConfig(
        () => api.updateConfig(
          serverAddress: config.serverAddress,
          keepAlive: config.keepAliveEnabled,
          msgHeaderKey: config.msgHeaderKey,
          relayTransport: config.relayTransport,
          lanFirst: config.lanFirst,
          lanTransport: transport,
        ),
      );

  /// Run [write] once the writes before it are answered and read back, so
  /// the config it fills in from is theirs, then read back its own.
  Future<OperationResult> _writeConfig(
    Future<OperationResult> Function() write,
  ) {
    final written = _configWrites.then((_) async {
      final result = await write();
      await _loadConfig();
      return result;
    });
    _configWrites = written.then((_) {}, onError: (_) {});
    return written;
  }

  /// Start [move]'s tunnels again, so that they reach the relay over the
  /// carrier Settings names now; their open sessions reconnect. Returns
  /// those that did not start, each with why.
  Future<List<String>> moveCarrier(CarrierMove move) => restart(
    shares: move.shares,
    connections: move.connections,
    relay: config.serverAddress,
    credential: config.msgHeaderKey,
  );

  /// The UDP port the relay offers QUIC on, as it last said; null when it
  /// offers none, or has not said. See [relayQuicKnown].
  int? get relayQuicPort => relay?.quicPort;

  /// Whether the relay has said whether it offers QUIC. It is asked over
  /// TCP, so it can say so while QUIC itself does not get through.
  bool get relayQuicKnown => relay?.quicKnown ?? false;

  void _notify() {
    if (!_disposed) notifyListeners();
  }

  @override
  void dispose() {
    _disposed = true;
    _desktop?.dispose();
    _computers?.dispose();
    _subscription?.cancel();
    _relayTimer?.cancel();
    _tunnelTimer?.cancel();
    super.dispose();
  }
}

import 'dart:ui' show AppLifecycleState;

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pb_mapper_ui/src/common/secret_clipboard.dart';
import 'package:pb_mapper_ui/src/ffi/android_clipboard.dart';
import 'package:pb_mapper_ui/src/ffi/mac_pasteboard.dart';
import 'package:pb_mapper_ui/src/ffi/desktop_api.dart';
import 'package:pb_mapper_ui/src/state/desktop_store.dart';
import 'package:pb_mapper_ui/src/state/exchange_store.dart';

import 'fake_desktop_api.dart';

void main() {
  testWidgets(
    'a direct reconnect without a first picture recovers over the relay',
    (tester) async {
      final api = FakeDesktopApi();
      final store = DesktopStore(api, now: tester.binding.clock.now);
      final viewer = store.demand(DesktopDemand.viewer);
      const target = DesktopTarget(invitation: 'pbd1.test', name: 'Desk');
      await store.connect(target);
      api.viewerStatusValue = liveStatus();
      await tester.pump(const Duration(seconds: 1));
      api.viewerStatusValue = stoppedStatus('transport');
      await tester.pump(const Duration(seconds: 2));
      expect(store.session.value.reconnectAttempt, 1);

      // The new direct session authenticates and receives video, but the
      // previous session's still is the only picture on screen.
      api.viewerStatusValue = liveStatus(
        fresh: false,
      ).copyWith(presentedFrameId: () => null);
      await tester.pump(const Duration(seconds: 8));
      expect(api.argsOf('connect').map((call) => call['relay_only']), [
        false,
        false,
        true,
      ]);
      api.viewerStatusValue = liveStatus(
        stats: const DesktopStats(path: 'relay'),
      );
      await tester.pump(const Duration(seconds: 1));
      expect(store.session.value.phase, DesktopPhase.live);
      expect(store.session.value.path, 'relay');
      expect(store.session.value.target!.relayOnly, isFalse);
      viewer.dispose();
      store.dispose();
    },
  );

  testWidgets(
    'automatic control respects visibility, policy and a manual View across reconnects',
    (tester) async {
      final api = FakeDesktopApi();
      final store = DesktopStore(api);
      const target = DesktopTarget(invitation: 'pbd1.test', name: 'Desk');
      await store.connect(target);
      api.viewerStatusValue = liveStatus();
      await tester.pump(const Duration(seconds: 1));
      expect(api.argsOf('control'), isEmpty);
      api.viewerStatusValue = liveStatus(fresh: false);
      final viewer = store.demand(DesktopDemand.viewer);
      await tester.pump(const Duration(seconds: 1));
      expect(api.argsOf('control'), isEmpty);
      api.viewerStatusValue = liveStatus(controlAllowed: false);
      await tester.pump(const Duration(seconds: 1));
      expect(store.session.value.controlWanted, isFalse);
      expect(api.argsOf('control'), isEmpty);
      api.viewerStatusValue = liveStatus();
      await tester.pump(const Duration(milliseconds: 500));
      await tester.pump(const Duration(milliseconds: 500));
      expect(store.session.value.inputLive, isTrue);
      api.viewerStatusValue = liveStatus(
        generation: 2,
        reason: 'control_denied',
      );
      await tester.pump(const Duration(milliseconds: 500));
      expect(store.session.value.inputLive, isFalse);
      expect(store.session.value.controlIssue, DesktopControlIssue.unavailable);
      store.control(false);
      await tester.pump(const Duration(seconds: 5));
      await store.connect(target);
      api.viewerStatusValue = liveStatus(generation: 3);
      await tester.pump(const Duration(seconds: 1));
      expect(store.session.value.controlWanted, isFalse);
      expect(api.argsOf('control'), [
        {'enabled': true},
        {'enabled': false},
      ]);
      store.control(true);
      await tester.pump(const Duration(milliseconds: 500));
      expect(store.session.value.inputLive, isTrue);
      api.viewerStatusValue = liveStatus(generation: 4, controlAllowed: false);
      await tester.pump(const Duration(seconds: 5));
      expect(store.session.value.inputLive, isFalse);
      expect(api.argsOf('control'), hasLength(3));
      viewer.dispose();
      store.dispose();
    },
  );

  testWidgets(
    'a viewer that may control joins what its host shares, also when the host '
    'opens it later, and leaves with the session',
    (tester) async {
      final api = FakeDesktopApi();
      final store = DesktopStore(api);
      final viewer = store.demand(DesktopDemand.viewer);
      await store.connect(
        const DesktopTarget(invitation: 'pbd1.test', name: 'Desk'),
      );
      api.viewerStatusValue = liveStatus();
      for (var second = 0; second < 60; second++) {
        await tester.pump(const Duration(seconds: 1));
      }
      expect(api.ops, contains('exchange_snapshot'));
      expect(store.viewerExchange.active, isFalse);
      api.viewerExchange = FakeDesktopApi.exchange(ssh: true);
      await tester.pump(const Duration(seconds: 30));
      expect(store.viewerExchange.active, isTrue);
      expect(store.viewerExchange.ssh, isTrue);
      await store.disconnect();
      expect(store.viewerExchange.active, isFalse);
      viewer.dispose();
      store.dispose();
    },
  );

  testWidgets(
    'Android receives in the background without reading and only sends from the current shortcut',
    (tester) async {
      final api = _ClipboardHost();
      final sharing = ExchangeStore(
        api,
        host: true,
        android: AndroidClipboard(),
      )..others = [];
      final messenger = tester.binding.defaultBinaryMessenger;
      const channel = AndroidClipboard.channel;
      // No Mac tells how often its pasteboard changed.
      messenger.setMockMethodCallHandler(MacPasteboard.channel, (_) => null);
      var binding = 0;
      var text = 'already on phone';
      var reads = 0;
      messenger.setMockMethodCallHandler(SystemChannels.platform, (call) async {
        if (call.method == 'Clipboard.getData') {
          reads++;
          return {'text': text};
        }
        return null;
      });
      messenger.setMockMethodCallHandler(channel, (call) async {
        if (call.method == 'bind') {
          binding = (call.arguments as Map)['binding'] as int;
        } else if (call.method == 'write') {
          text = (call.arguments as Map)['text'] as String;
        }
        return null;
      });
      Future<void> send(int id) => messenger.handlePlatformMessage(
        channel.name,
        channel.codec.encodeMethodCall(
          MethodCall('send', {'binding': id, 'text': text}),
        ),
        (_) {},
      );
      try {
        tester.binding.handleAppLifecycleStateChanged(
          AppLifecycleState.resumed,
        );
        await sharing.enter();
        await sharing.startAuto();
        final first = binding;
        final before = reads;
        tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.paused);
        api.publish('sent by computer');
        await sharing.refresh();
        expect(text, 'sent by computer');
        text = ' 003901\n';
        await sharing.refresh();
        expect(api.sent, isEmpty);
        await send(first);
        expect(reads, before);
        expect(api.sent, [' 003901\n']);
        tester.binding.handleAppLifecycleStateChanged(
          AppLifecycleState.resumed,
        );
        await sharing.refresh();
        sharing.reset();
        await sharing.enter();
        await sharing.startAuto();
        text = 'copied after reconnect';
        await send(first);
        expect(api.sent, hasLength(1));
      } finally {
        sharing.dispose();
        tester.binding.handleAppLifecycleStateChanged(
          AppLifecycleState.resumed,
        );
        messenger.setMockMethodCallHandler(SystemChannels.platform, null);
        messenger.setMockMethodCallHandler(channel, null);
        messenger.setMockMethodCallHandler(MacPasteboard.channel, null);
      }
    },
  );

  testWidgets(
    'automatic clipboard sharing transfers new text unchanged in both directions and stops with the exchange',
    (tester) async {
      final api = _ClipboardHost();
      final store = DesktopStore(api);
      final sharing = store.viewerExchange;
      final messenger = tester.binding.defaultBinaryMessenger;
      var clipboard = 'previous text';
      messenger.setMockMethodCallHandler(MacPasteboard.channel, (_) => null);
      messenger.setMockMethodCallHandler(SystemChannels.platform, (call) async {
        if (call.method == 'Clipboard.getData') return {'text': clipboard};
        if (call.method == 'Clipboard.setData') {
          clipboard = (call.arguments as Map)['text'] as String;
        }
        return null;
      });
      try {
        await sharing.enter();
        await sharing.startAuto();
        await sharing.refresh();
        expect(api.sent, isEmpty);
        // Chosen while controlling another device, it opens nothing of this
        // device's own share.
        await sharing.setClipboard(false);
        await sharing.setClipboard(true);
        expect(sharing.automatic, isTrue);
        expect(store.sharing.clipboard, isFalse);
        clipboard = ' 004260 ';
        await sharing.refresh();
        expect(api.sent, [' 004260 ']);
        api.publish('from the other end');
        await sharing.refresh();
        expect(clipboard, 'from the other end');
        await sharing.refresh();
        expect(api.sent, hasLength(1));
        // The other device's owner takes no clipboard text: what is copied
        // meanwhile stays here, also once they take it again.
        api.takes = false;
        clipboard = 'a password';
        await sharing.refresh();
        expect(sharing.automatic, isFalse);
        api.takes = true;
        await sharing.refresh();
        expect(sharing.automatic, isTrue);
        await sharing.refresh();
        expect(api.sent, hasLength(1));
        // An invitation this app copied may open more than those in the
        // share were let to: it is left out, and the next copy is not.
        await SecretClipboard.copy('pbd1.owner');
        expect(clipboard, 'pbd1.owner');
        await sharing.refresh();
        expect(api.sent, hasLength(1));
        clipboard = 'copied after it';
        await sharing.refresh();
        expect(api.sent.removeLast(), 'copied after it');
        // This device's own share, with nobody viewing: a copy is not left
        // in the exchange for whoever joins later.
        final own = ExchangeStore(api, host: true, idle: () => true)
          ..others = [];
        await own.enter();
        await own.startAuto();
        clipboard = 'a password';
        await own.refresh();
        expect(own.automatic, isTrue);
        expect(api.sent, hasLength(1));
        own.dispose();
        sharing.reset();
        clipboard = 'after disconnect';
        await sharing.refresh();
        expect(api.sent, hasLength(1));
      } finally {
        store.dispose();
        messenger.setMockMethodCallHandler(SystemChannels.platform, null);
        messenger.setMockMethodCallHandler(MacPasteboard.channel, null);
      }
    },
  );

  testWidgets('a sharing or configured host always has its invitation', (
    tester,
  ) async {
    void holds(DesktopStore store) {
      void check() {
        final view = store.hostView.value;
        if (view.sharing || view.configured) {
          expect(view.invitation, isNotNull, reason: '$view');
        }
      }

      store.hostView.addListener(check);
    }

    final api = FakeDesktopApi()..trust = const DesktopTrust(supported: true);
    final store = DesktopStore(api);
    holds(store);
    final page = store.demand(DesktopDemand.page);
    await tester.pump();
    DesktopHostView view() => store.hostView.value;
    expect(view().loaded, isTrue);
    expect(view().configured, isFalse);
    expect(view().invitation, isNull);

    // Local sharing, then stopped with its grant remembered: paused.
    await store.enableHost(
      displayId: 1,
      allowControl: true,
      ordinaryOnly: true,
    );
    expect(view().sharing, isTrue);
    expect(view().invitation, FakeDesktopApi.localInvitation);
    // A poll while a lifecycle call holds the host keeps it; the next read
    // that is not busy says what became of it.
    api.hostSnapshot = const DesktopHostSnapshot(busy: true);
    await tester.pump(const Duration(seconds: 1));
    expect(view().sharing, isTrue);
    expect(view().invitation, FakeDesktopApi.localInvitation);
    await store.stopHost();
    expect(view().sharing, isFalse);
    expect(view().configured, isTrue);
    expect(view().invitation, FakeDesktopApi.localInvitation);

    // Background sharing, also once stopped.
    await store.enableHost(displayId: 1, allowControl: true);
    expect(view().sharing, isTrue);
    expect(view().background, isTrue);
    expect(view().invitation, FakeDesktopApi.backgroundInvitation);
    await store.stopHost();
    expect(view().sharing, isFalse);
    expect(view().configured, isTrue);
    expect(view().invitation, FakeDesktopApi.backgroundInvitation);
    await store.revokeTrust();
    expect(view().configured, isFalse);
    expect(view().invitation, isNull);
    page.dispose();
    store.dispose();

    // After a restart, a grant remembered for this relay is paused with its
    // invitation; one remembered under another relay is not enabled at all.
    for (final matches in [true, false]) {
      final restarted = FakeDesktopApi()
        ..trust = DesktopTrust(
          supported: true,
          matchesRelay: matches,
          saved: DesktopTrustedHost(
            relay: 'test',
            service: 'desktop:here',
            displayId: 1,
            invitation: matches ? FakeDesktopApi.localInvitation : null,
          ),
        );
      final next = DesktopStore(restarted);
      holds(next);
      await next.restoreOnStartup();
      expect(next.hostView.value.loaded, isTrue);
      expect(next.hostView.value.sharing, isFalse);
      expect(next.hostView.value.configured, matches);
      expect(
        next.hostView.value.invitation,
        matches ? FakeDesktopApi.localInvitation : isNull,
      );
      next.dispose();
    }
  });
}

class _ClipboardHost extends FakeDesktopApi {
  final sent = <String>[];
  int seq = 1;
  bool takes = true;
  String? current;
  void publish(String value) {
    current = value;
    seq++;
  }

  @override
  Future<Map<String, dynamic>> exchangeCall(
    String action,
    Map<String, Object?> arguments,
  ) async {
    if (action == 'publish') {
      final value = arguments['text'] as String;
      sent.add(value);
      publish(value);
      return {'seq': seq};
    }
    return {
      'takes_clipboard': takes && arguments['since'] != null,
      'snapshot': arguments['since'] == seq
          ? null
          : <String, dynamic>{
              'session': 'session',
              'revision': seq,
              'clipboard': current == null
                  ? null
                  : <String, dynamic>{'text': current, 'seq': seq},
            },
    };
  }
}

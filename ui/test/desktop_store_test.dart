import 'package:flutter_test/flutter_test.dart';
import 'package:pb_mapper_ui/src/ffi/desktop_api.dart';
import 'package:pb_mapper_ui/src/state/desktop_store.dart';

import 'fake_desktop_api.dart';

void main() {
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

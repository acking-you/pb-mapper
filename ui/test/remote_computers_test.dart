import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:pb_mapper_ui/src/ffi/pb_mapper_api.dart';
import 'package:pb_mapper_ui/src/state/remote_computers.dart';

import 'fake_remote_computer_vault.dart';

const _office = DesktopInvitationInfo(
  service: 'desktop:office',
  name: 'office',
  fingerprint: 'AB12-CD34-EF56-7890',
  format: DesktopInvitationFormat.pbd1,
);

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  test('a changed identity is a conflict, not a duplicate, and a computer '
      'replaced or forgotten takes its thumbnail with it', () async {
    final dir = await Directory.systemTemp.createTemp('pbm-remote-');
    addTearDown(() => dir.delete(recursive: true));
    final vault = FakeRemoteComputerVault();
    final store = RemoteComputerStore(vault, thumbnailDir: () async => dir);
    addTearDown(store.dispose);
    await store.load();
    expect(store.support.available, isTrue);

    final id = store.newId();
    expect(id, matches(RegExp(r'^[0-9a-f]{32}$')));
    final saved = await store.rememberSession(
      id: id,
      name: 'Office',
      service: _office.service,
      fingerprint: _office.fingerprint,
      relayOnly: false,
      quality: DesktopQuality.balanced,
    );
    expect(saved?.id, id);

    // The same identity is the saved computer; a new certificate under the
    // same service is a conflict to replace on purpose, never a duplicate.
    const reissued = DesktopInvitationInfo(
      service: 'desktop:office',
      name: 'office',
      fingerprint: 'FFFF-0000-FFFF-0000',
      format: DesktopInvitationFormat.pbd1,
    );
    expect(store.sameIdentity(_office)?.id, id);
    expect(store.sameServiceOtherIdentity(_office), isNull);
    expect(store.sameIdentity(reissued), isNull);
    expect(store.sameServiceOtherIdentity(reissued)?.id, id);

    // Replaced under another id, its last picture goes with its record.
    final replaced = store.thumbnailFile(id)!;
    await replaced.writeAsBytes(const [1, 2, 3]);
    final next = store.newId();
    await store.rememberSession(
      id: next,
      name: 'Office',
      service: reissued.service,
      fingerprint: reissued.fingerprint,
      relayOnly: false,
      quality: DesktopQuality.balanced,
      replaceId: id,
    );
    expect(store.computers.map((c) => c.id), [next]);
    expect(await replaced.exists(), isFalse);

    final thumbnail = store.thumbnailFile(next)!;
    await thumbnail.writeAsBytes(const [1, 2, 3]);

    await store.forget(next);
    expect(await thumbnail.exists(), isFalse);
    expect(store.computers, isEmpty);
    expect(vault.records, isEmpty);
  });
}

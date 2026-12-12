import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:crypto/crypto.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pb_mapper_ui/src/updates/release.dart';
import 'package:pb_mapper_ui/src/updates/update_controller.dart';
import 'package:pb_mapper_ui/src/updates/update_installers.dart';
import 'package:pb_mapper_ui/src/updates/update_record.dart';
import 'package:pb_mapper_ui/src/updates/update_source.dart';

const _site = 'https://github.com/acking-you/pb-mapper';
Uri _file(String tag, String name) =>
    Uri.parse('$_site/releases/download/$tag/$name');

Map<String, Object?> _release(
  String tag,
  List<String> names, {
  bool draft = false,
}) => {
  'tag_name': tag,
  'draft': draft,
  'prerelease': false,
  'html_url': '$_site/releases/tag/$tag',
  'assets': [
    for (final name in names)
      {'name': name, 'browser_download_url': '${_file(tag, name)}'},
  ],
};

/// GitHub, as far as the updater sees it.
class _FakeHttp implements UpdateHttp {
  final Map<Uri, List<int>> bodies = {};
  final Map<Uri, List<int>> files = {};

  @override
  Future<List<int>> get(
    Uri url, {
    int limit = 1 << 20,
    UpdateCancel? cancel,
  }) async {
    final body = bodies[url];
    if (body == null) {
      throw UpdateException(UpdateFailure.network, 'HTTP 404 from $url');
    }
    return body;
  }

  @override
  Future<String> download(
    Uri url,
    File target, {
    required int size,
    required void Function(int received) onProgress,
    UpdateCancel? cancel,
  }) async {
    final body = files[url]!;
    await target.writeAsBytes(body);
    onProgress(body.length);
    return sha256.convert(body).toString();
  }
}

class _FakeVerifier implements SignatureVerifier {
  bool valid = true;

  @override
  bool verify(List<int> message, List<int> signature, List<int> publicKey) =>
      valid;
}

class _FakeInstaller implements UpdateInstaller {
  final List<String> calls = [];

  @override
  Future<void> replaceMacBundle(
    File diskImage, {
    required Version version,
    String? bundleId,
    UpdateCancel? cancel,
  }) async {
    cancel?.commit();
    calls.add(
      'macbundle ${diskImage.uri.pathSegments.last} $version'
      '${bundleId == null ? '' : ' $bundleId'}',
    );
  }

  @override
  Future<void> startInstaller(File installer) async {
    calls.add('installer ${installer.uri.pathSegments.last}');
  }

  @override
  Future<void> replaceAppImage(
    File download,
    String appImage, {
    UpdateCancel? cancel,
  }) async {
    cancel?.commit();
    calls.add('appimage $appImage');
  }

  @override
  Future<void> replacePortable(File archive, {UpdateCancel? cancel}) async {
    cancel?.commit();
    calls.add('portable ${archive.uri.pathSegments.last}');
  }

  @override
  Future<String> saveToDownloads(File download, String name) async {
    calls.add('save $name');
    return '/downloads/$name';
  }

  @override
  Future<void> installAndroidPackage(File package) async {
    calls.add('android ${package.uri.pathSegments.last}');
  }
}

/// The note an update leaves for the next launch, kept in memory.
class _MemoryRecord implements UpdateRecord {
  PendingUpdate? pending;

  @override
  Future<void> write(PendingUpdate pending) async => this.pending = pending;

  @override
  Future<PendingUpdate?> take() async {
    final taken = pending;
    pending = null;
    return taken;
  }
}

/// A newest release `v0.9.1-ui` carrying every platform's package, signed,
/// over older releases and a CLI release that must be ignored; each download
/// is [corrupt] when given.
class _World {
  _World({List<int>? corrupt}) {
    const version = '0.9.1';
    const tag = 'v$version-ui';
    final packages = {
      'pb-mapper-windows-x86_64-setup.exe': utf8.encode('setup'),
      'pb-mapper-windows-x86_64.zip': utf8.encode('portable'),
      'pb-mapper-linux.AppImage': utf8.encode('appimage'),
      'pb-mapper-macos-arm64.dmg': utf8.encode('dmg'),
      'pb-mapper-arm64-v8a.apk': utf8.encode('apk'),
    };
    final manifest = utf8.encode(
      jsonEncode({
        'version': version,
        'assets': [
          for (final MapEntry(key: name, value: body) in packages.entries)
            {
              'name': name,
              'size': body.length,
              'sha256': sha256.convert(body).toString(),
            },
        ],
      }),
    );
    final names = [...packages.keys, manifestName, signatureName];
    http.bodies[UpdateSource.releasesUrl] = utf8.encode(
      jsonEncode([
        _release('v0.10.0-ui', names, draft: true),
        _release('v$version', ['pb-mapper-x86_64-pc-windows-msvc.zip']),
        _release(tag, names),
        _release('v0.9.0-ui', ['pb-mapper-windows-x86_64.zip']),
      ]),
    );
    http.bodies[_file(tag, manifestName)] = manifest;
    http.bodies[_file(tag, signatureName)] = utf8.encode('c2lnbmVk\n');
    for (final MapEntry(key: name, value: body) in packages.entries) {
      http.files[_file(tag, name)] = corrupt ?? body;
    }
    addTearDown(() => downloads.deleteSync(recursive: true));
  }

  /// Where this world's downloads land, rather than the real temp folder:
  /// a handed-off installer's folder is never removed by the app.
  final downloads = Directory.systemTemp.createTempSync('pb-mapper-test-');
  final http = _FakeHttp();
  final verifier = _FakeVerifier();
  final installer = _FakeInstaller();
  final record = _MemoryRecord();
  int quits = 0;

  UpdateController controller({String installed = '0.9.0'}) => UpdateController(
    quit: () async => quits++,
    source: UpdateSource(http: http, verifier: verifier),
    installer: installer,
    record: record,
    loadInstalled: () async => Version.tryParse(installed)!,
    loadHost: () async =>
        const UpdateHost(os: 'windows', arch: 'x64', windowsInstalled: true),
    workDir: () => downloads.createTemp('update-'),
    replaceSelf: true,
  );
}

void main() {
  group('the trust check', () {
    test('a bad signature stops everything', () async {
      final world = _World()..verifier.valid = false;
      final updates = world.controller();
      await updates.check();
      expect(updates.failure?.kind, UpdateFailure.signature);
      expect(updates.plan, isNull);
    });

    test('a download that does not match is thrown away', () async {
      final world = _World(corrupt: utf8.encode('tampered'));
      final updates = world.controller();
      await updates.check();
      await updates.start();
      expect(updates.failure?.kind, UpdateFailure.checksum);
      expect(world.installer.calls, isEmpty);
      expect(world.quits, 0);
    });
  });

  group('the flow', () {
    test('Windows installs after quitting', () async {
      final world = _World();
      final updates = world.controller();
      await updates.check();
      expect(updates.plan?.asset.name, 'pb-mapper-windows-x86_64-setup.exe');
      await updates.start();
      expect(world.installer.calls, [
        'installer pb-mapper-windows-x86_64-setup.exe',
      ]);
      expect(world.quits, 1);
      expect(updates.stage, UpdateStage.installing);
      final installer = File(world.record.pending!.installer!);
      File('${installer.parent.path}/setup.log').writeAsStringSync('log');

      // The app that opens next says what happened, once: the installer
      // reopens it out of sight, and a failed install looks the same. It
      // also removes what the installer ran from, which it could not.
      final updated = world.controller(installed: '0.9.1');
      final outcome = await updated.takeOutcome();
      expect('${outcome?.to}', '0.9.1');
      expect(outcome?.installed, isTrue);
      expect(installer.parent.existsSync(), isFalse);
      expect(await updated.takeOutcome(), isNull);
    });
  });

  group('the network', () {
    test(
      'the update proxy carries the requests, with its credentials',
      () async {
        // A plain HTTP proxy: absolute-form requests, which it answers itself.
        final proxy = await HttpServer.bind(InternetAddress.loopbackIPv4, 0);
        addTearDown(() => proxy.close(force: true));
        final seen = <String>[];
        final auth = <String?>[];
        proxy.listen((request) async {
          seen.add('${request.uri}');
          auth.add(request.headers.value(HttpHeaders.proxyAuthorizationHeader));
          request.response.add(utf8.encode('through the proxy'));
          await request.response.close();
        });
        final http = IoUpdateHttp(
          proxy: () => UpdateProxy.custom(
            'http://updater:p%40ss@127.0.0.1:${proxy.port}',
          ),
        );
        // A name that resolves nowhere: only the proxy can answer it.
        final url = Uri.parse('http://updates.invalid/releases');
        expect(utf8.decode(await http.get(url)), 'through the proxy');
        expect(seen, ['$url']);
        expect(auth, ['Basic ${base64Encode(utf8.encode('updater:p@ss'))}']);
      },
    );

    test(
      'an update shows its progress and cancels mid-download, leaving nothing',
      () async {
        final world = _World();
        const name = 'pb-mapper-windows-x86_64-setup.exe';
        final body = world.http.files[_file('v0.9.1-ui', name)]!;
        // Half the file, then nothing: a download that only a cancel ends.
        final server = await HttpServer.bind(InternetAddress.loopbackIPv4, 0);
        addTearDown(() => server.close(force: true));
        server.listen((request) async {
          request.response
            ..bufferOutput = false
            ..contentLength = body.length;
          request.response.add(body.sublist(0, body.length ~/ 2));
          await request.response.flush();
        });
        final local = Uri.parse('http://127.0.0.1:${server.port}/$name');
        final updates = UpdateController(
          quit: () async => world.quits++,
          source: UpdateSource(
            http: _LocalDownloads(world.http, local),
            verifier: world.verifier,
          ),
          installer: world.installer,
          record: world.record,
          loadInstalled: () async => Version.tryParse('0.9.0')!,
          loadHost: () async => const UpdateHost(
            os: 'windows',
            arch: 'x64',
            windowsInstalled: true,
          ),
          workDir: () => world.downloads.createTemp('update-'),
          replaceSelf: true,
        );
        await updates.check();
        expect(updates.stage, UpdateStage.available);

        final halfway = Completer<void>();
        updates.addListener(() {
          if (updates.received > 0 && !halfway.isCompleted) {
            halfway.complete();
          }
        });
        final started = updates.start();
        await halfway.future.timeout(const Duration(seconds: 10));
        expect(updates.stage, UpdateStage.downloading);
        expect(updates.received, body.length ~/ 2);
        expect(updates.progress, (body.length ~/ 2) / body.length);
        expect(updates.canCancel, isTrue);

        updates.cancel();
        await started.timeout(const Duration(seconds: 10));
        expect(updates.stage, UpdateStage.available);
        expect(updates.failure, isNull);
        expect(world.installer.calls, isEmpty);
        expect(world.quits, 0);
        expect(world.downloads.listSync(), isEmpty);
      },
    );
  });
}

/// Releases from [listing], files from a real server at [url].
class _LocalDownloads implements UpdateHttp {
  _LocalDownloads(this.listing, this.url);

  final UpdateHttp listing;
  final Uri url;
  final _io = IoUpdateHttp(proxy: () => const UpdateProxy.direct());

  @override
  Future<List<int>> get(Uri url, {int limit = 1 << 20, UpdateCancel? cancel}) =>
      listing.get(url, limit: limit, cancel: cancel);

  @override
  Future<String> download(
    Uri url,
    File target, {
    required int size,
    required void Function(int received) onProgress,
    UpdateCancel? cancel,
  }) => _io.download(
    this.url,
    target,
    size: size,
    onProgress: onProgress,
    cancel: cancel,
  );
}

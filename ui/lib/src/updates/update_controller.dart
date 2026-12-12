/// The one update flow: check, confirm, then fetch, verify and install.
///
/// A check runs when the user asks, or once a day in the background while
/// they let it (see `checkInBackground`); nothing is downloaded until they
/// press Update. Either can be cancelled at any moment until the update is
/// handed to what installs it; see [UpdateController.canCancel].
library;

import 'dart:async';
import 'dart:io';

import 'package:crypto/crypto.dart';
import 'package:flutter/foundation.dart';
import 'package:package_info_plus/package_info_plus.dart';
import 'package:path_provider/path_provider.dart';
import 'package:pb_mapper_ui/src/updates/release.dart';
import 'package:pb_mapper_ui/src/updates/update_installers.dart';
import 'package:pb_mapper_ui/src/updates/update_record.dart';
import 'package:pb_mapper_ui/src/updates/update_source.dart';

/// Whether this build can update itself. iOS builds are unsigned
/// development packages, installed by hand.
bool get updatesSupported =>
    !kIsWeb &&
    (Platform.isWindows ||
        Platform.isMacOS ||
        Platform.isLinux ||
        Platform.isAndroid);

enum UpdateStage {
  idle,
  checking,
  upToDate,
  available,

  /// A newer release exists, without a file for this device.
  noPackage,
  downloading,
  verifying,

  /// Handed over: the app quits so the update can replace it, on Windows
  /// once the installer runs (Windows may first ask for permission).
  installing,

  /// Saved to Downloads for the user to finish.
  saved,

  /// Android's installer is open; the user may return without installing.
  installerOpened,

  /// Debug builds verify everything and stop short of replacing themselves.
  verifiedOnly,
  failed,
}

/// What became of an update handed off before the app last quit.
class UpdateOutcome {
  const UpdateOutcome({required this.to, required this.installed});

  /// The version it was installing.
  final Version to;

  /// Whether this app is that version now.
  final bool installed;
}

class UpdateController extends ChangeNotifier {
  UpdateController({
    required this.quit,
    UpdateSource? source,
    this.installer = const PlatformUpdateInstaller(),
    this.record = const FileUpdateRecord(),
    this.loadInstalled = _loadInstalled,
    this.loadHost = _loadHost,
    this.workDir = _workDir,
    bool? replaceSelf,
  }) : source = source ?? UpdateSource(),
       replaceSelf = replaceSelf ?? !kDebugMode;

  /// Quit through the app's own path (tray removed, tunnels stopped).
  final Future<void> Function() quit;
  final UpdateSource source;
  final UpdateInstaller installer;
  final UpdateRecord record;
  final Future<Version> Function() loadInstalled;
  final Future<UpdateHost> Function() loadHost;

  /// A fresh folder for one download. A Windows installer stays in it after
  /// the app quits, until the launch after the update removes it.
  final Future<Directory> Function() workDir;

  /// How long after a hand-off its outcome is still news. The installer
  /// reopens the app within a minute; a record older than this belongs to a
  /// launch nobody is waiting on.
  static const outcomeWindow = Duration(hours: 1);

  /// Off in debug builds: trying the flow from a development build verifies
  /// the download and stops, so it cannot clobber itself.
  final bool replaceSelf;

  UpdateStage _stage = UpdateStage.idle;
  Version? _installed;
  UpdateHost? _host;
  PublishedRelease? _published;
  UpdatePlan? _plan;
  UpdateException? _failure;
  String? _savedPath;
  int _received = 0;
  double _bytesPerSecond = 0;
  bool _disposed = false;
  UpdateCancel? _operation;
  File? _verifiedFile;

  UpdateStage get stage => _stage;
  Version? get installed => _installed;

  /// The newest release, once a check has found one.
  PublishedRelease? get published => _published;
  UpdatePlan? get plan => _plan;
  UpdateException? get failure => _failure;
  String? get savedPath => _savedPath;
  int get received => _received;
  double get bytesPerSecond => _bytesPerSecond;

  double get progress {
    final size = _plan?.asset.size ?? 0;
    return size == 0 ? 0 : _received / size;
  }

  /// Whether the last check found a release newer than this one, installable
  /// from here or not.
  bool get newer {
    final published = _published;
    final installed = _installed;
    return published != null &&
        installed != null &&
        published.version > installed;
  }

  bool get busy =>
      _stage == UpdateStage.checking ||
      _stage == UpdateStage.downloading ||
      _stage == UpdateStage.verifying ||
      _stage == UpdateStage.installing;

  /// Whether [cancel] would stop what is running: a check, or an update
  /// that has not yet started its installer or the helper that replaces the
  /// app. Past that point stopping would leave a broken install.
  bool get canCancel => busy && (_operation?.cancellable ?? false);

  /// Whether a cancel has been asked for and the work is still unwinding
  /// (closing its connection, removing what it wrote).
  bool get cancelling => busy && (_operation?.cancelled ?? false);

  /// A fresh operation for [cancel] to reach. Committing it (the hand-off)
  /// is news to the dialog, whose Cancel goes away.
  UpdateCancel _begin() => _operation = UpdateCancel(
    onCommit: () {
      if (!_disposed) notifyListeners();
    },
  );

  void _set(UpdateStage stage) {
    _stage = stage;
    if (!_disposed) notifyListeners();
  }

  void _fail(UpdateException failure) {
    _failure = failure;
    debugPrint('Update failed: $failure');
    _set(UpdateStage.failed);
  }

  /// Ask GitHub for the newest release and, when it is newer than this app,
  /// read its signed manifest. A [quiet] check that fails leaves no trace
  /// beyond the log: nobody asked for it, so whatever the last check found
  /// stays on offer. False when it did not run or was cancelled.
  Future<bool> check({bool quiet = false}) async {
    if (busy || _disposed) return false;
    final previousFile = _verifiedFile;
    _verifiedFile = null;
    final stage = _stage;
    // Kept until the check ends, so a cancelled check leaves it as it was. A
    // file handed to Android must remain readable by its installer.
    void dropPrevious() {
      if (stage != UpdateStage.installerOpened) {
        unawaited(_discard(previousFile));
      }
    }

    final published = _published;
    final plan = _plan;
    final failure = _failure;
    final operation = _begin();
    _failure = null;
    _plan = null;
    _set(UpdateStage.checking);
    void restore(Object error) {
      debugPrint('Background update check failed: $error');
      _verifiedFile = previousFile;
      _published = published;
      _plan = plan;
      _failure = failure;
      _set(stage);
    }

    try {
      final installed = _installed ??= await loadInstalled();
      final host = _host ??= await loadHost();
      final release = await source.newest(cancel: operation);
      if (_disposed) return false;
      _published = release;
      if (release == null || !(release.version > installed)) {
        _set(UpdateStage.upToDate);
        return true;
      }
      final manifest = await source.manifest(release, cancel: operation);
      if (_disposed) return false;
      _plan = planUpdate(manifest, host);
      _set(_plan == null ? UpdateStage.noPackage : UpdateStage.available);
    } on UpdateCancelled {
      // Back to whatever was on show before, as if it had not been asked.
      if (_disposed) return false;
      _verifiedFile = previousFile;
      _published = published;
      _plan = plan;
      _failure = failure;
      _set(stage == UpdateStage.checking ? UpdateStage.idle : stage);
      return false;
    } on UpdateException catch (failure) {
      if (!quiet) {
        _fail(failure);
      } else if (failure.kind == UpdateFailure.unsigned) {
        // A newer release that cannot be installed from here is still worth
        // pointing at.
        debugPrint('Background update check: $failure');
        _set(UpdateStage.noPackage);
      } else {
        restore(failure);
      }
    } catch (error) {
      if (quiet) {
        restore(error);
      } else {
        _fail(UpdateException(UpdateFailure.network, '$error'));
      }
    } finally {
      if (!identical(_verifiedFile, previousFile)) dropPrevious();
    }
    return true;
  }

  /// The user confirmed: fetch the file, check it, and put it in place.
  Future<void> start() async {
    final published = _published;
    final plan = _plan;
    if (published == null || plan == null || busy || _disposed) return;
    final url = published.files[plan.asset.name];
    if (url == null) {
      _fail(
        UpdateException(
          UpdateFailure.network,
          '${plan.asset.name} is listed but not attached',
        ),
      );
      return;
    }
    final stage = _stage;
    final failure = _failure;
    _failure = null;
    final operation = _begin();
    _received = 0;
    _bytesPerSecond = 0;
    _set(UpdateStage.downloading);
    final started = DateTime.now();
    File? file;
    var reused = false;
    try {
      final cached = _verifiedFile;
      if (cached != null && await cached.exists()) {
        file = cached;
        reused = true;
        _set(UpdateStage.verifying);
        // The permission screen may have been open for a while. Recheck the
        // local bytes before each hand-off, without downloading again.
        if (await cached.length() != plan.asset.size ||
            await _hash(cached, operation) != plan.asset.sha256) {
          throw const UpdateException(UpdateFailure.checksum);
        }
      } else {
        _verifiedFile = null;
        final work = await workDir();
        file = File('${work.path}${Platform.pathSeparator}${plan.asset.name}');
        _ensureActive(operation);
        final digest = await source.http.download(
          url,
          file,
          size: plan.asset.size,
          cancel: operation,
          onProgress: (received) {
            _received = received;
            final seconds =
                DateTime.now().difference(started).inMilliseconds / 1000;
            _bytesPerSecond = seconds <= 0 ? 0 : received / seconds;
            if (!_disposed) notifyListeners();
          },
        );
        _set(UpdateStage.verifying);
        if (digest != plan.asset.sha256) {
          throw UpdateException(
            UpdateFailure.checksum,
            '${plan.asset.name} hashes to $digest, the manifest lists '
            '${plan.asset.sha256}',
          );
        }
      }
      _ensureActive(operation);
      // Kept for Retry when the installer does not go ahead: Android's
      // confirmation was left, or Windows was not given permission.
      if (plan.method == UpdateMethod.systemInstaller ||
          plan.method == UpdateMethod.installer) {
        _verifiedFile = file;
      }
      await _apply(plan, file, operation);
    } on UpdateCancelled {
      _received = 0;
      _bytesPerSecond = 0;
      if (reused) {
        // A Retry of a file kept from before, which Android's installer may
        // still be reading: back to where it was, file and all.
        if (_disposed) return;
        _failure = failure;
        _set(stage);
        return;
      }
      // A new download goes with its folder, staging and all: kept, it
      // would outlive the app in the temporary folder once the app quits.
      _verifiedFile = null;
      await _discard(file);
      if (!_disposed) _set(UpdateStage.available);
    } on UpdateException catch (failure) {
      if (_verifiedFile == null || failure.kind == UpdateFailure.checksum) {
        _verifiedFile = null;
        await _discard(file);
      }
      _fail(failure);
    } catch (error) {
      _verifiedFile = null;
      await _discard(file);
      _fail(UpdateException(UpdateFailure.install, '$error'));
    }
  }

  void _ensureActive(UpdateCancel operation) {
    operation.check();
    if (_disposed) throw const UpdateCancelled();
  }

  /// [file]'s SHA-256, read in chunks so a cancel stops it between them.
  static Future<String> _hash(File file, UpdateCancel operation) async {
    final digest = _LastDigest();
    final hasher = sha256.startChunkedConversion(digest);
    await for (final chunk in file.openRead()) {
      operation.check();
      hasher.add(chunk);
    }
    hasher.close();
    return '${digest.value}';
  }

  Future<void> _apply(
    UpdatePlan plan,
    File file,
    UpdateCancel operation,
  ) async {
    final replacesSelf =
        plan.method == UpdateMethod.replaceBundle ||
        plan.method == UpdateMethod.installer ||
        plan.method == UpdateMethod.replaceAppImage ||
        plan.method == UpdateMethod.replacePortable ||
        plan.method == UpdateMethod.systemInstaller;
    if (replacesSelf && !replaceSelf) {
      operation.commit();
      _verifiedFile = null;
      await _discard(file);
      _set(UpdateStage.verifiedOnly);
      return;
    }
    switch (plan.method) {
      case UpdateMethod.replaceBundle:
        final version = _published?.version;
        if (version == null) {
          throw const UpdateException(
            UpdateFailure.install,
            'No target release version',
          );
        }
        try {
          await installer.replaceMacBundle(
            file,
            version: version,
            bundleId: _host?.bundleId,
            cancel: operation,
          );
        } on FileSystemException catch (error) {
          // Not ours to replace (a read-only volume or an Applications folder
          // owned by another account): save and open the verified disk image.
          debugPrint('Could not replace the macOS bundle: $error');
          operation.commit();
          _savedPath = await installer.saveToDownloads(file, plan.asset.name);
          await _discard(file);
          _set(UpdateStage.saved);
          return;
        }
        await _remember();
        await _discard(file);
        _set(UpdateStage.installing);
        await quit();
      case UpdateMethod.installer:
        // Noted before the installer starts, so a running installer always
        // has its note; taken back when it ended before installing, which
        // fails here with the app still open and the download kept. Once
        // it starts, it runs to its end whatever the app does.
        operation.commit();
        await _remember(installer: file);
        _set(UpdateStage.installing);
        try {
          await installer.startInstaller(file);
        } catch (_) {
          await _forget();
          rethrow;
        }
        await quit();
      case UpdateMethod.replaceAppImage:
        final appImage = _host?.appImage;
        try {
          if (appImage == null) {
            throw const FileSystemException('Not running from an AppImage');
          }
          await installer.replaceAppImage(file, appImage, cancel: operation);
        } on FileSystemException catch (error) {
          // Not ours to replace (a read-only or root-owned folder): hand
          // the new AppImage to the user instead.
          debugPrint('Could not replace the AppImage: $error');
          operation.commit();
          _savedPath = await installer.saveToDownloads(file, plan.asset.name);
          await _discard(file);
          _set(UpdateStage.saved);
          return;
        }
        await _remember();
        await _discard(file);
        _set(UpdateStage.installing);
        await quit();
      case UpdateMethod.replacePortable:
        try {
          await installer.replacePortable(file, cancel: operation);
        } on FileSystemException catch (error) {
          // Not ours to replace (a read-only or root-owned folder): save the
          // verified archive to Downloads instead.
          debugPrint('Could not replace the portable directory: $error');
          operation.commit();
          _savedPath = await installer.saveToDownloads(file, plan.asset.name);
          await _discard(file);
          _set(UpdateStage.saved);
          return;
        }
        await _remember();
        await _discard(file);
        _set(UpdateStage.installing);
        await quit();
      case UpdateMethod.saveDownload:
        operation.commit();
        _savedPath = await installer.saveToDownloads(file, plan.asset.name);
        await _discard(file);
        _set(UpdateStage.saved);
      case UpdateMethod.systemInstaller:
        // Android's installer, once open, is the user's to confirm or leave.
        operation.commit();
        _set(UpdateStage.installing);
        await installer.installAndroidPackage(file);
        // Handoff is not installation success. Android owns confirmation;
        // returning from it must leave Close and Retry available.
        _set(UpdateStage.installerOpened);
    }
  }

  /// Write down where this update is going, for the launch after it to check,
  /// and the [installer] it runs, for that launch to remove. Best effort: an
  /// update is not refused for want of a note.
  Future<void> _remember({File? installer}) async {
    final from = _installed;
    final to = _published?.version;
    if (from == null || to == null) return;
    try {
      await record.write(
        PendingUpdate(
          from: from,
          to: to,
          at: DateTime.now(),
          installer: installer?.path,
        ),
      );
    } catch (error) {
      debugPrint('Could not record the update: $error');
    }
  }

  /// Take back the note [_remember] wrote, for an update that is not going
  /// ahead after all. Best effort, like the note.
  Future<void> _forget() async {
    try {
      await record.take();
    } catch (error) {
      debugPrint('Could not clear the update record: $error');
    }
  }

  /// What became of the update handed off before this app last quit: null
  /// when there was none, or when it is too old to be the one just made.
  /// Read once; the next launch hears nothing. The Windows installer it ran
  /// is removed here, which it could not do itself.
  Future<UpdateOutcome?> takeOutcome() async {
    try {
      final pending = await record.take();
      if (pending == null) return null;
      final installed = _installed ??= await loadInstalled();
      final outcome = UpdateOutcome(
        to: pending.to,
        installed: !(pending.to > installed),
      );
      if (pending.installer case final installer?) {
        await WindowsInstallerUpdate.removeDownload(
          installer,
          installed: outcome.installed,
        );
      }
      return DateTime.now().difference(pending.at) > outcomeWindow
          ? null
          : outcome;
    } catch (error) {
      debugPrint('Could not read the last update: $error');
      return null;
    }
  }

  /// Remove the download's temporary folder. Not after handing it to the
  /// Windows installer, which runs from it after the app has quit.
  static Future<void> _discard(File? file) async {
    if (file == null) return;
    try {
      await file.parent.delete(recursive: true);
    } catch (_) {}
  }

  /// Stop the check or update in flight, if it can still be stopped
  /// ([canCancel]): its connection is closed and any process unpacking or
  /// checking the download is ended. A check goes back to what was shown
  /// before it, an update to offering the same release, with what it had
  /// downloaded or staged removed.
  /// Returns whether the operation was still cancellable and now stops.
  bool cancel() {
    if (!busy) return false;
    final stopped = _operation?.cancel() ?? false;
    if (stopped && !_disposed) notifyListeners();
    return stopped;
  }

  @override
  void dispose() {
    _disposed = true;
    _operation?.cancel();
    super.dispose();
  }

  static Future<Directory> _workDir() async {
    if (!Platform.isAndroid) {
      return Directory.systemTemp.createTemp('pb-mapper-update-');
    }
    final cache = await getTemporaryDirectory();
    final updates = await Directory(
      '${cache.path}/pb-mapper-updates',
    ).create(recursive: true);
    return updates.createTemp('download-');
  }

  static Future<Version> _loadInstalled() async {
    final info = await PackageInfo.fromPlatform();
    final version = Version.tryParse(info.version);
    if (version == null) {
      // Without its own version the app would take every release for an
      // update.
      throw UpdateException(
        UpdateFailure.install,
        'The app does not know its version (${info.version})',
      );
    }
    return version;
  }

  static Future<UpdateHost> _loadHost() async {
    // Dart names the processor it was compiled for at the end of its
    // version: `... on "windows_x64"`.
    final target = RegExp(r'on "\w+_(\w+)"').firstMatch(Platform.version);
    String? bundleId;
    if (Platform.isMacOS) {
      final info = await PackageInfo.fromPlatform();
      if (info.packageName.isNotEmpty) bundleId = info.packageName;
    }
    return UpdateHost(
      os: Platform.operatingSystem,
      arch: target?[1] ?? 'unknown',
      windowsInstalled:
          Platform.isWindows && WindowsInstallerUpdate.isInstalled(),
      appImage: Platform.isLinux ? AppImageUpdate.current() : null,
      bundleId: bundleId,
      androidAbis: Platform.isAndroid
          ? await AndroidPackageUpdate.abis()
          : const [],
    );
  }
}

class _LastDigest implements Sink<Digest> {
  Digest? value;

  @override
  void add(Digest data) => value = data;

  @override
  void close() {}
}

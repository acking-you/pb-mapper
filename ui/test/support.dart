import 'dart:async';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pb_mapper_ui/src/app.dart';
import 'package:pb_mapper_ui/src/common/state_change.dart';
import 'package:pb_mapper_ui/src/ffi/desktop_api.dart';
import 'package:pb_mapper_ui/src/ffi/remote_computer_vault.dart';
import 'package:pb_mapper_ui/src/shell/app_prefs.dart';
import 'package:pb_mapper_ui/src/shell/app_scope.dart';
import 'package:pb_mapper_ui/src/state/sharing_prefs.dart';
import 'package:pb_mapper_ui/src/state/viewer_prefs.dart';
import 'package:pb_mapper_ui/src/updates/update_controller.dart';
import 'package:toastification/toastification.dart' show toastification;

import 'fake_pb_mapper_api.dart';
import 'fake_remote_computer_vault.dart';

/// The root the app is pumped under, for screenshots.
const Key appRootKey = Key('app-root');

/// Change events a test can send, standing in for the Rust callback.
final changes = StreamController<StateChange>.broadcast();

/// Pump the whole app over [api] at [size], opening on [page], with motion
/// reduced so the galaxy settles and pumpAndSettle can finish. Remembered
/// computers live in [vault], an in-memory one unless a test passes its own,
/// and their last pictures in [thumbnails], a fresh temporary directory
/// unless a test passes its own (it must exist: a widget test's clock never
/// finishes creating one). A null [needsSetup] leaves first-run setup for
/// the app to decide from what [api] holds. [desktop] runs the window's
/// desktop life (the tray, closing to it), whose `window_manager` and
/// `tray_manager` channels the test must answer.
Future<void> pumpApp(
  WidgetTester tester,
  FakePbMapperApi api, {
  bool? needsSetup = false,
  AppPage page = AppPage.overview,
  Size size = const Size(1280, 820),
  ThemeMode themeMode = ThemeMode.light,
  Locale? locale = const Locale('en'),
  bool reducedMotion = true,
  UpdateController? updates,
  ViewerPrefs? viewerPrefs,
  SharingPrefs? sharingPrefs,
  RemoteComputerVault? vault,
  Directory? thumbnails,
  bool desktop = false,
}) async {
  if (thumbnails == null) {
    final temp = Directory.systemTemp.createTempSync('pbm-thumbnails-');
    addTearDown(() => temp.deleteSync(recursive: true));
    thumbnails = temp;
  }
  final thumbnailDir = thumbnails;
  tester.view.physicalSize = size;
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  if (reducedMotion) {
    tester.platformDispatcher.accessibilityFeaturesTestValue =
        const FakeAccessibilityFeatures(disableAnimations: true);
    addTearDown(tester.platformDispatcher.clearAccessibilityFeaturesTestValue);
  }
  // Where a share stages its files.
  const paths = MethodChannel('plugins.flutter.io/path_provider');
  final messenger = tester.binding.defaultBinaryMessenger;
  messenger.setMockMethodCallHandler(paths, (_) async => thumbnailDir.path);
  addTearDown(() => messenger.setMockMethodCallHandler(paths, null));
  final prefs = AppPrefs(persist: false)
    ..themeMode = themeMode
    ..locale = locale;
  await tester.pumpWidget(
    RepaintBoundary(
      key: appRootKey,
      child: PbMapperApp(
        api: api,
        changes: changes.stream,
        prefs: prefs,
        needsSetup: needsSetup,
        initialPage: page,
        updates: updates,
        viewerPrefs: viewerPrefs ?? ViewerPrefs(persist: false),
        sharingPrefs: sharingPrefs ?? SharingPrefs(persist: false),
        vault: vault ?? FakeRemoteComputerVault(),
        thumbnailDir: () async => thumbnailDir,
        desktop: desktop,
      ),
    ),
  );
  await settle(tester);
}

/// This computer shared, with a viewer connected to it.
DesktopHostSnapshot viewedHost({
  bool controlling = false,
  bool paused = false,
}) => DesktopHostSnapshot(
  host: DesktopHostStatus(
    state: 'streaming',
    controlAllowed: true,
    service: 'desktop:here',
    invitation: 'pbd1.here',
    viewer: DesktopHostViewer(
      controlling: controlling,
      paused: paused,
      path: 'direct',
      since: DateTime(2026, 11, 7, 9),
    ),
  ),
);

/// Opens the Remote page's orbit and, from it, the panel of [planet]
/// (`share`, `agents` or `add`): what this device offers lies there, not on
/// the page.
Future<void> openPlanet(WidgetTester tester, String planet) async {
  await tester.tap(find.byKey(const Key('remote-orb')));
  await settle(tester);
  await tester.tap(find.byKey(Key('orbit-$planet')));
  await settle(tester);
}

/// Let async loads land and the galaxy's camera come to rest.
Future<void> settle(WidgetTester tester) async {
  for (var i = 0; i < 4; i++) {
    await tester.pump(const Duration(milliseconds: 50));
  }
  await tester.pumpAndSettle(const Duration(milliseconds: 16));
}

/// Close every toast, unmount the app, and let any toast's timer run out, so
/// no timer outlives the test. An error toast stays until closed, and one left
/// open would keep toastification holding an overlay the next test no longer
/// has — that test's toasts would then never appear.
Future<void> finish(WidgetTester tester) async {
  toastification.dismissAll(delayForAnimation: false);
  await tester.pump(const Duration(seconds: 1));
  await tester.pumpWidget(const SizedBox.shrink());
  await tester.pump(const Duration(seconds: 6));
}

/// Load the app's real typefaces, which `flutter test` otherwise draws as
/// boxes, for the tests that render images meant to be looked at: both of
/// Lucide's strokes the app uses. Material's icon font is not loaded, so a
/// stray Material glyph shows as a box.
Future<void> loadRealFonts() async {
  Future<void> family(String name, List<String> assets) async {
    final loader = FontLoader(name);
    for (final asset in assets) {
      loader.addFont(rootBundle.load(asset));
    }
    await loader.load();
  }

  await family('GoogleSansFlex', [
    'assets/fonts/GoogleSansFlex-Regular.ttf',
    'assets/fonts/GoogleSansFlex-Medium.ttf',
    'assets/fonts/GoogleSansFlex-SemiBold.ttf',
    'assets/fonts/GoogleSansFlex-Bold.ttf',
  ]);
  await family('GeistMono', [
    'assets/fonts/GeistMono-Regular.ttf',
    'assets/fonts/GeistMono-Medium.ttf',
    'assets/fonts/GeistMono-SemiBold.ttf',
  ]);
  await family('NotoSansSC', [
    'assets/fonts/NotoSansSC-Regular.subset.ttf',
    'assets/fonts/NotoSansSC-Medium.subset.ttf',
    'assets/fonts/NotoSansSC-SemiBold.subset.ttf',
  ]);
  await family('packages/lucide_icons_flutter/Lucide400', [
    'packages/lucide_icons_flutter/assets/build_font/LucideVariable-w400.ttf',
  ]);
  await family('packages/lucide_icons_flutter/Lucide300', [
    'packages/lucide_icons_flutter/assets/build_font/LucideVariable-w300.ttf',
  ]);
}

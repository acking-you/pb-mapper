import 'dart:ui' as ui;

import 'package:flutter/foundation.dart';
import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pb_mapper_ui/l10n/app_localizations.dart';
import 'package:pb_mapper_ui/src/pages/remote/viewer/desktop_viewer.dart';
import 'package:pb_mapper_ui/src/state/desktop_store.dart';
import 'package:pb_mapper_ui/src/state/viewer_prefs.dart';
import 'package:pb_mapper_ui/src/theme/viewer_palette.dart';

import 'fake_desktop_api.dart';

const _target = DesktopTarget(invitation: 'pbd1.office', name: 'Office');

/// [child] as the app shows a viewer: localised, in the viewer's theme.
Widget _app(Widget child) => MaterialApp(
  localizationsDelegates: AppLocalizations.localizationsDelegates,
  supportedLocales: AppLocalizations.supportedLocales,
  home: Builder(
    builder: (context) => Theme(data: viewerTheme(context), child: child),
  ),
);

void _size(WidgetTester tester, Size size) {
  tester.view
    ..physicalSize = size
    ..devicePixelRatio = 1;
  addTearDown(tester.view.reset);
}

/// A 16:9 picture, encoded as PNG: the store decodes it like a JPEG.
Future<Uint8List> _png(WidgetTester tester) async =>
    (await tester.runAsync(() async {
      final recorder = ui.PictureRecorder();
      Canvas(recorder).drawRect(
        const Rect.fromLTWH(0, 0, 320, 180),
        Paint()..color = const Color(0xff26445e),
      );
      final picture = recorder.endRecording();
      final image = await picture.toImage(320, 180);
      final bytes = await image.toByteData(format: ui.ImageByteFormat.png);
      image.dispose();
      picture.dispose();
      return bytes!.buffer.asUint8List();
    }))!;

void main() {
  testWidgets(
    'the pointer maps to display pixels and nothing is sent unless input is '
    'live',
    (tester) async {
      _size(tester, const Size(1280, 800));
      final api = FakeDesktopApi();
      final store = DesktopStore(api);
      final demand = store.demand(DesktopDemand.viewer);
      final png = await _png(tester);
      await tester.pumpWidget(
        _app(
          DesktopViewer(
            desktop: store,
            prefs: ViewerPrefs(persist: false),
            title: 'Office',
          ),
        ),
      );
      await store.connect(_target);
      // The host lets this viewer watch only.
      api.viewerStatusValue = liveStatus(generation: 3, controlAllowed: false);
      api.emitJpeg(png, generation: 3, frameId: 1);
      for (var i = 0; i < 20 && find.byType(RawImage).evaluate().isEmpty; i++) {
        await tester.runAsync(
          () => Future<void>.delayed(const Duration(milliseconds: 10)),
        );
        await tester.pump();
      }
      await tester.pump(const Duration(milliseconds: 500));
      expect(find.byType(RawImage), findsOneWidget);
      expect(api.argsOf('presented'), [
        {'consumer': 1, 'generation': 3, 'frame_id': 1},
      ]);
      expect(find.byKey(const Key('viewer-view-only')), findsOneWidget);
      final mouse = await tester.createGesture(kind: PointerDeviceKind.mouse);
      await mouse.addPointer(location: Offset.zero);
      await mouse.moveTo(tester.getCenter(find.byType(RawImage)));
      await tester.tap(find.byType(RawImage));
      await tester.pump();
      expect(api.inputs, isEmpty);

      // No manual request is required after the host permits input.
      expect(api.argsOf('control'), isEmpty);
      api.viewerStatusValue = liveStatus(generation: 3);
      await tester.pump(const Duration(milliseconds: 500));
      expect(api.argsOf('control'), [
        {'enabled': true},
      ]);
      await tester.pump(const Duration(milliseconds: 500));
      expect(store.session.value.inputLive, isTrue);
      await tester.tap(find.byType(RawImage));
      await tester.pump();
      expect(api.inputs.map((e) => e['kind']), ['move', 'button', 'button']);
      expect(api.inputs.first['x'], 960);
      expect(api.inputs.first['y'], 540);
      expect(api.inputs.last['down'], false);
      final viewer = tester.getRect(find.byType(RawImage));
      await mouse.moveTo(viewer.topLeft + viewer.size.center(Offset.zero) / 2);
      await tester.pump(const Duration(milliseconds: 5));
      expect(api.inputs.length, 4);
      expect(api.inputs.last, containsPair('kind', 'move'));
      expect(api.inputs.last['x'], 480);
      expect(api.inputs.last['y'], 270);

      // A stale picture takes no input.
      api.viewerStatusValue = liveStatus(
        generation: 3,
        controlling: true,
        fresh: false,
      );
      await tester.pump(const Duration(milliseconds: 500));
      await mouse.moveTo(viewer.center);
      await tester.tap(find.byType(RawImage), warnIfMissed: false);
      await tester.pump(const Duration(milliseconds: 5));
      expect(api.inputs.length, 4);

      // A rejected injection releases the grant. Never replay the click
      // or switch the viewer to View without the user's choice.
      api.viewerStatusValue = liveStatus(generation: 4, reason: 'input_failed');
      await tester.pump(const Duration(milliseconds: 500));
      expect(find.byKey(const Key('viewer-control-retry')), findsOneWidget);
      expect(store.session.value.controlWanted, isTrue);
      expect(store.session.value.inputLive, isFalse);
      await tester.pump(const Duration(seconds: 2));
      expect(api.argsOf('control'), hasLength(1));
      await tester.pump(const Duration(seconds: 1));
      await tester.pump(const Duration(milliseconds: 500));
      expect(api.argsOf('control'), hasLength(2));
      // The grant and fresh presentation arrive on the next status poll.
      await tester.pump(const Duration(milliseconds: 500));
      expect(store.session.value.inputLive, isTrue);
      expect(find.byKey(const Key('viewer-control-retry')), findsNothing);
      expect(api.inputs.length, 4);
      await mouse.removePointer();
      expect(tester.takeException(), isNull);
      await tester.pumpWidget(const SizedBox.shrink());
      demand.dispose();
      store.dispose();
      await tester.pump(const Duration(seconds: 1));
    },
  );
}

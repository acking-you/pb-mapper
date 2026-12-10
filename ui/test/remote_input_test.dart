import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pb_mapper_ui/src/pages/remote/viewer/remote_text_input.dart';
import 'package:pb_mapper_ui/src/state/desktop_store.dart';

import 'remote_viewer_harness.dart';

Duration _ms(int value) => Duration(milliseconds: value);

void main() {
  testWidgets(
    'a trackpad drag presses at the double tap and takes the host to where the finger slid while the press waited',
    (tester) async {
      final h = await ViewerHarness.live(tester);
      // The picture is 1920 px wide: a finger's pixel is a display pixel.
      h.viewport.layout(const Size(1920, 1200));
      final machine = h.machine;
      const at = Offset(200, 150);
      h.sent();

      // The second touch slides 120 px before the press is due at 580 ms.
      machine.down(1, at, _ms(0));
      machine.up(1, at, _ms(60));
      machine.down(2, at, _ms(160));
      machine.move(2, at + const Offset(30, 0), _ms(200));
      machine.move(2, at + const Offset(120, 0), _ms(300));
      expect(h.sent(), [
        ['move 960,540', 'left↓', 'left↑'],
      ]);
      machine.timeout(_ms(580));
      machine.up(2, at + const Offset(120, 0), _ms(700));
      expect(h.sent(), [
        ['move 960,540', 'left↓ drag'],
        ['move 1080,540'],
        ['left↑'],
      ]);

      // Lifted before the press is due, the drag still goes whole. (The
      // pump reopens the store's move gate, so the move goes on its own.)
      await tester.pump(const Duration(milliseconds: 100));
      machine.down(3, at, _ms(2000));
      machine.up(3, at, _ms(2060));
      machine.down(4, at, _ms(2160));
      machine.move(4, at + const Offset(30, 0), _ms(2200));
      machine.move(4, at + const Offset(120, 0), _ms(2300));
      machine.up(4, at + const Offset(120, 0), _ms(2400));
      expect(h.sent(), [
        ['move 1080,540', 'left↓', 'left↑'],
        ['move 1080,540', 'left↓ drag'],
        ['move 1200,540'],
        ['left↑'],
      ]);

      h.dispose();
    },
  );

  /// The picture as a viewer has it: focused, keys to [input].
  Future<FocusNode> picture(WidgetTester tester, ViewerHarness h) async {
    final node = FocusNode();
    addTearDown(node.dispose);
    await tester.pumpWidget(
      Focus(
        key: ObjectKey(h),
        focusNode: node,
        autofocus: true,
        onKeyEvent: h.input.handleHardwareKey,
        child: const SizedBox.expand(),
      ),
    );
    await tester.pump();
    return node;
  }

  /// Pressed and released through the platform's key path, as the picture
  /// gets them: whether the picture kept the down.
  Future<bool> press(
    WidgetTester tester,
    LogicalKeyboardKey key, {
    String? character,
    String platform = 'windows',
  }) => tester.sendKeyDownEvent(key, character: character, platform: platform);
  Future<bool> lift(
    WidgetTester tester,
    LogicalKeyboardKey key, {
    String platform = 'windows',
  }) => tester.sendKeyUpEvent(key, platform: platform);

  testWidgets(
    'local mode: modifiers wait, chords and special keys take them along, '
    'and printable keys and composing belong to the input method',
    (tester) async {
      final h = await ViewerHarness.live(tester);
      final text = RemoteTextInput(input: h.input)..show();
      h.input.textInput = text;
      await picture(tester, h);
      h.sent();

      // A lone Shift, and Ctrl+Shift, switch this computer's input method:
      // nothing reaches the host, and the input method sees them.
      expect(await press(tester, LogicalKeyboardKey.shiftLeft), isFalse);
      await lift(tester, LogicalKeyboardKey.shiftLeft);
      await press(tester, LogicalKeyboardKey.controlLeft);
      await press(tester, LogicalKeyboardKey.shiftLeft);
      await lift(tester, LogicalKeyboardKey.shiftLeft);
      await lift(tester, LogicalKeyboardKey.controlLeft);
      expect(h.sent(), isEmpty);

      // A capital goes to the input method with Shift, and its text comes
      // back through the client; Shift never reached the host.
      await press(tester, LogicalKeyboardKey.shiftLeft);
      expect(
        await press(tester, LogicalKeyboardKey.keyA, character: 'A'),
        isFalse,
      );
      text.updateEditingValue(
        TextEditingValue(
          text: '${'1' * 64}A',
          selection: const TextSelection.collapsed(offset: 65),
        ),
      );
      await lift(tester, LogicalKeyboardKey.keyA);
      await lift(tester, LogicalKeyboardKey.shiftLeft);
      expect(h.sent(), [
        ['text "A"'],
      ]);

      // Ctrl+C: Ctrl goes first, with the C, and both come up.
      await press(tester, LogicalKeyboardKey.controlLeft);
      expect(await press(tester, LogicalKeyboardKey.keyC), isTrue);
      await lift(tester, LogicalKeyboardKey.keyC);
      await lift(tester, LogicalKeyboardKey.controlLeft);
      expect(h.sent(), [
        ['control↓', 'c↓'],
        ['c↑'],
        ['control↑'],
      ]);

      // Ctrl+/ is not in an older host's vocabulary: it stays here.
      await press(tester, LogicalKeyboardKey.controlLeft);
      await press(tester, LogicalKeyboardKey.slash);
      await lift(tester, LogicalKeyboardKey.slash);
      await lift(tester, LogicalKeyboardKey.controlLeft);
      expect(h.sent(), isEmpty);

      // Shift and a click: Shift goes first, and comes up on its own.
      await press(tester, LogicalKeyboardKey.shiftLeft);
      h.input.click(RemoteButton.left, const Offset(0.5, 0.5));
      await lift(tester, LogicalKeyboardKey.shiftLeft);
      expect(h.sent(), [
        ['move 960,540', 'shift↓', 'left↓', 'left↑'],
        ['shift↑'],
      ]);

      // Shift+Enter: a special key takes the modifiers along.
      await press(tester, LogicalKeyboardKey.shiftLeft);
      expect(await press(tester, LogicalKeyboardKey.enter), isTrue);
      await lift(tester, LogicalKeyboardKey.enter);
      await lift(tester, LogicalKeyboardKey.shiftLeft);
      expect(h.sent(), [
        ['shift↓', 'enter↓'],
        ['enter↑'],
        ['shift↑'],
      ]);

      // While the input method composes, Enter, Backspace, the arrows and
      // Escape are its own.
      text.updateEditingValue(
        TextEditingValue(
          text: '${'1' * 64}Ani',
          selection: const TextSelection.collapsed(offset: 67),
          composing: const TextRange(start: 65, end: 67),
        ),
      );
      for (final key in [
        LogicalKeyboardKey.enter,
        LogicalKeyboardKey.backspace,
        LogicalKeyboardKey.arrowLeft,
        LogicalKeyboardKey.escape,
      ]) {
        expect(await press(tester, key), isFalse);
        await lift(tester, key);
      }
      expect(h.sent(), isEmpty);

      text.dispose();
      h.dispose();
    },
  );
}

import 'dart:async';

import 'package:flutter/services.dart';

/// One Android shortcut destination for the whole Flutter engine. The
/// system action is scoped to this activation, even after a reconnect to
/// the same device. No clipboard text goes into an intent or notification.
class AndroidClipboard {
  static const channel = MethodChannel('pb_mapper/clipboard');
  int _generation = 0;

  Future<void> bind({
    required bool host,
    required Future<bool> Function(String) send,
  }) async {
    final binding = ++_generation;
    channel.setMethodCallHandler((call) async {
      if (call.method != 'send') throw MissingPluginException();
      final args = call.arguments as Map;
      if (binding != _generation || args['binding'] != binding) return false;
      return send(args['text'] as String);
    });
    await channel.invokeMethod<void>('bind', {
      'binding': binding,
      'host': host,
    });
  }

  void unbind() {
    final binding = _generation++;
    channel.setMethodCallHandler(null);
    unawaited(_release(binding));
  }

  Future<void> _release(int binding) async {
    try {
      await channel.invokeMethod<void>('unbind', binding);
    } on PlatformException {
      // The engine also detaches the shortcut when destroyed.
    } on MissingPluginException {
      // The native side already went away.
    }
  }

  /// Android permits writes while another app has input focus. The
  /// receiver checks the binding again on the platform thread.
  Future<void> write(String text) => channel.invokeMethod<void>('write', {
    'binding': _generation,
    'text': text,
  });

  Future<void> addTile() => channel.invokeMethod<void>('addTile');
}

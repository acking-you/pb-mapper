import 'dart:io' show Platform;

import 'package:flutter/services.dart';

/// Whether the Mac's pasteboard changed, told without reading it: macOS may
/// ask the owner each time an app reads what another one copied.
abstract final class MacPasteboard {
  static const channel = MethodChannel('pb_mapper/pasteboard');

  /// Grows with every copy; null where nothing tells.
  static Future<int?> changeCount() async {
    if (!Platform.isMacOS) return null;
    try {
      return await channel.invokeMethod<int>('changeCount');
    } on MissingPluginException {
      return null;
    }
  }
}

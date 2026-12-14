import 'dart:io';

import 'package:flutter/services.dart';

/// Stage one Android document at a time. The shared display name is
/// independent of the private path and no file bytes go through Dart.
abstract final class AndroidDocuments {
  static const _channel = MethodChannel('pb_mapper/documents');

  static Stream<({String path, String name})> pick() async* {
    final count = await _channel.invokeMethod<int>('pick');
    if (count == null) return;
    try {
      for (var index = 0; index < count; index++) {
        final item = await _channel.invokeMapMethod<String, String>(
          'read',
          index,
        );
        if (item == null) break;
        final path = item['path']!;
        try {
          yield (path: path, name: item['name']!);
        } finally {
          try {
            await File(path).delete();
          } on FileSystemException {
            // Android can evict files in the cache at any time.
          }
        }
      }
    } finally {
      await _channel.invokeMethod<void>('release');
    }
  }

  /// Only offer a file to the system save dialog after its digest
  /// has been verified by the exchange.
  static Future<void> save(String path) =>
      _channel.invokeMethod<void>('save', path);
}

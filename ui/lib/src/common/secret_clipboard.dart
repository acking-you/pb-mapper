import 'dart:convert';

import 'package:crypto/crypto.dart';
import 'package:flutter/services.dart';

/// The invitations, credentials and tokens this app put on the clipboard.
/// Clipboard sync hands what is copied to everyone in a share, agents
/// included, and these may open more than their readers were let to: it
/// leaves them where they were copied. Known by digest, for this run only.
abstract final class SecretClipboard {
  static final _copied = <Digest>{};

  static Digest _digest(String text) => sha256.convert(utf8.encode(text));

  static Future<void> copy(String secret) async {
    // First: the clipboard may be read as soon as it is written.
    _copied.add(_digest(secret));
    await Clipboard.setData(ClipboardData(text: secret));
  }

  static bool holds(String text) => _copied.contains(_digest(text));
}

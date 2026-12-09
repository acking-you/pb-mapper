import 'package:flutter/services.dart';

/// Android's settings that let agents use this phone (`ComputerSettings.kt`):
/// Accessibility, where the owner turns pb-mapper's service on, and the
/// app's App info, where Android 13 and later first ask to allow restricted
/// settings for an app installed outside a store.
///
/// Best effort: false where nothing answers, as in tests.
class PhoneSettings {
  PhoneSettings._();

  static const channel = MethodChannel('pb_mapper/computer_settings');

  static Future<bool> accessibility() => _open('accessibility');
  static Future<bool> appInfo() => _open('appInfo');

  static Future<bool> _open(String which) async {
    try {
      return await channel.invokeMethod<bool>(which) ?? false;
    } on PlatformException {
      return false;
    } on MissingPluginException {
      return false;
    }
  }
}

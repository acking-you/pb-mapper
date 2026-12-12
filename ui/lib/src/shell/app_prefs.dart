import 'dart:ui' show Locale, PlatformDispatcher;

import 'package:flutter/material.dart';
import 'package:pb_mapper_ui/src/common/locale_controller.dart';
import 'package:pb_mapper_ui/src/updates/update_proxy.dart';
import 'package:shared_preferences/shared_preferences.dart';

/// The user's choices about the app itself: theme, language, and the page it
/// last showed. Remembered across launches; a failed read or write only costs
/// the choice, never the launch.
class AppPrefs extends ChangeNotifier {
  AppPrefs({this.persist = true});

  /// Off in tests, which have no preference store.
  final bool persist;

  static const _themeKey = 'theme_mode';
  static const _pageKey = 'last_page';
  static const _autoUpdateKey = 'update_auto_check';
  static const _lastUpdateCheckKey = 'update_last_check_ms';
  static const _announcedUpdateKey = 'update_announced';
  static const _updateProxyModeKey = 'update_proxy_mode';
  static const _updateProxyAddressKey = 'update_proxy_address';

  ThemeMode themeMode = ThemeMode.system;

  /// Null follows the system language.
  Locale? locale;

  /// The page shown when the app last closed.
  String? lastPage;

  /// Whether the app looks for a newer release on its own, about twice a
  /// day. Nothing is downloaded without the user.
  bool autoCheckUpdates = true;

  /// When it last did.
  DateTime? lastUpdateCheck;

  /// The newest version the user has been told about, so each is announced
  /// once.
  String? announcedUpdate;

  /// The proxy update checks and downloads go through, and nothing else.
  UpdateProxy updateProxy = const UpdateProxy.environment();

  /// The custom proxy's address while it is in use, and empty otherwise:
  /// choosing another mode forgets it, since it may hold a password.
  String customUpdateProxy = '';

  Future<void> load() async {
    if (!persist) return;
    try {
      final prefs = await SharedPreferences.getInstance();
      themeMode = switch (prefs.getString(_themeKey)) {
        'light' => ThemeMode.light,
        'dark' => ThemeMode.dark,
        _ => ThemeMode.system,
      };
      lastPage = prefs.getString(_pageKey);
      autoCheckUpdates = prefs.getBool(_autoUpdateKey) ?? true;
      final last = prefs.getInt(_lastUpdateCheckKey);
      lastUpdateCheck = last == null
          ? null
          : DateTime.fromMillisecondsSinceEpoch(last);
      announcedUpdate = prefs.getString(_announcedUpdateKey);
      final proxyMode = prefs.getString(_updateProxyModeKey);
      if (proxyMode == 'custom') {
        customUpdateProxy = prefs.getString(_updateProxyAddressKey) ?? '';
      } else {
        // Left by a switch away from custom that was cut short.
        await prefs.remove(_updateProxyAddressKey);
      }
      updateProxy = switch (proxyMode) {
        'direct' => const UpdateProxy.direct(),
        // Without its address (a write cut short) there is nothing to use.
        'custom' when customUpdateProxy.trim().isNotEmpty => UpdateProxy.custom(
          customUpdateProxy,
        ),
        _ => const UpdateProxy.environment(),
      };
    } catch (_) {}
    locale = await LocaleController.load();
    notifyListeners();
  }

  /// The language actually shown.
  Locale get activeLocale =>
      locale ?? LocaleController.resolve(PlatformDispatcher.instance.locale);

  Future<void> setThemeMode(ThemeMode mode) async {
    if (mode == themeMode) return;
    themeMode = mode;
    notifyListeners();
    if (!persist) return;
    try {
      final prefs = await SharedPreferences.getInstance();
      await prefs.setString(_themeKey, mode.name);
    } catch (_) {}
  }

  /// [next] null follows the system again.
  Future<void> setLocale(Locale? next) async {
    if (next == locale) return;
    locale = next;
    notifyListeners();
    if (!persist) return;
    await LocaleController.save(next);
  }

  Future<void> setLastPage(String page) async {
    lastPage = page;
    if (!persist) return;
    try {
      final prefs = await SharedPreferences.getInstance();
      await prefs.setString(_pageKey, page);
    } catch (_) {}
  }

  Future<void> setAutoCheckUpdates(bool value) async {
    if (value == autoCheckUpdates) return;
    autoCheckUpdates = value;
    notifyListeners();
    if (!persist) return;
    try {
      final prefs = await SharedPreferences.getInstance();
      await prefs.setBool(_autoUpdateKey, value);
    } catch (_) {}
  }

  Future<void> markUpdateCheck(DateTime at) async {
    lastUpdateCheck = at;
    if (!persist) return;
    try {
      final prefs = await SharedPreferences.getInstance();
      await prefs.setInt(_lastUpdateCheckKey, at.millisecondsSinceEpoch);
    } catch (_) {}
  }

  Future<void> markUpdateAnnounced(String version) async {
    announcedUpdate = version;
    if (!persist) return;
    try {
      final prefs = await SharedPreferences.getInstance();
      await prefs.setString(_announcedUpdateKey, version);
    } catch (_) {}
  }

  Future<void> setUpdateProxy(UpdateProxy value) async {
    if (value == updateProxy) return;
    updateProxy = value;
    // A custom address is kept only while it is in use: it may hold a
    // password, which leaving the custom proxy should not leave behind.
    final custom = value.mode == UpdateProxyMode.custom;
    customUpdateProxy = custom ? value.address : '';
    notifyListeners();
    if (!persist) return;
    try {
      final prefs = await SharedPreferences.getInstance();
      // Ordered so the mode saved never names an address that is not: the
      // address before custom, and after any other mode.
      if (custom) {
        await prefs.setString(_updateProxyAddressKey, value.address);
        await prefs.setString(_updateProxyModeKey, value.mode.name);
      } else {
        await prefs.setString(_updateProxyModeKey, value.mode.name);
        await prefs.remove(_updateProxyAddressKey);
      }
    } catch (_) {}
  }
}

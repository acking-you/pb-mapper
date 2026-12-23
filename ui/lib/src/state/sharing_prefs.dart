import 'dart:io' show Platform;

import 'package:flutter/foundation.dart';
import 'package:shared_preferences/shared_preferences.dart';

/// What goes with this device's shared screen, as its owner chose:
/// files and messages, the clipboard and SSH. Turning sharing on chooses
/// them all; a share from before then has none until its owner does.
/// Beside them, and apart, whether the clipboard follows a device this one
/// controls. Remembered across launches; a failed read or write only costs
/// the choice.
class SharingPrefs extends ChangeNotifier {
  SharingPrefs({this.persist = true});

  /// Off in tests, which have no preference store.
  final bool persist;

  static const _filesKey = 'sharing_files';
  static const _clipboardKey = 'sharing_clipboard';
  static const _clipboardOutKey = 'viewing_clipboard';
  static const _sshKey = 'sharing_ssh';
  static const _loginKey = 'sharing_ssh_login';

  bool _files = false, _clipboard = false, _ssh = false;
  bool? _clipboardOut;
  String? _sshLogin;

  /// Controllers may exchange files and messages with this device. The
  /// clipboard and SSH go the same way, so neither is there without it.
  bool get files => _files;

  /// Copies made here reach whoever controls this device, and theirs
  /// reach it.
  bool get clipboard => _clipboard;

  /// The same towards a device this one controls: on until turned off,
  /// except on iOS, which asks at every read. A choice of its own: made
  /// while controlling another device, it must not open this one's share.
  bool get clipboardOut => _clipboardOut ?? !Platform.isIOS;

  /// Controllers may reach this computer's own SSH service.
  bool get ssh => _ssh;

  /// The login controllers are told; empty tells none, and null is the
  /// account this app runs as.
  String? get sshLogin => _sshLogin;

  Future<void> load() async {
    if (!persist) return;
    try {
      final prefs = await SharedPreferences.getInstance();
      _files = prefs.getBool(_filesKey) ?? false;
      _clipboard = prefs.getBool(_clipboardKey) ?? false;
      _clipboardOut = prefs.getBool(_clipboardOutKey);
      _ssh = prefs.getBool(_sshKey) ?? false;
      _sshLogin = prefs.getString(_loginKey);
    } catch (_) {}
    notifyListeners();
  }

  /// What is not given stays as it is.
  Future<void> set({
    bool? files,
    bool? clipboard,
    bool? clipboardOut,
    bool? ssh,
  }) => _changed(() {
    _files = files ?? _files;
    _clipboard = clipboard ?? _clipboard;
    _clipboardOut = clipboardOut ?? _clipboardOut;
    _ssh = ssh ?? _ssh;
  });

  Future<void> setSshLogin(String login) => _changed(() => _sshLogin = login);

  /// Tell what follows them at once, then remember the choice.
  Future<void> _changed(void Function() change) async {
    change();
    notifyListeners();
    if (!persist) return;
    try {
      final prefs = await SharedPreferences.getInstance();
      await prefs.setBool(_filesKey, _files);
      await prefs.setBool(_clipboardKey, _clipboard);
      await prefs.setBool(_sshKey, _ssh);
      if (_clipboardOut case final out?) {
        await prefs.setBool(_clipboardOutKey, out);
      }
      if (_sshLogin case final login?) await prefs.setString(_loginKey, login);
    } catch (_) {}
  }
}

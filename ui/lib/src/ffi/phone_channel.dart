import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';

/// The phone now, as the app's Android side reads it.
@immutable
class PhoneStatus {
  const PhoneStatus({
    this.sdk = 0,
    this.model = '',
    this.accessibility = false,
    this.sharing = false,
    this.notifications = true,
    this.batteryUnrestricted = true,
  });

  /// What `status` answers. A value it leaves out is taken to need nothing
  /// from the owner, so nothing is asked for on a guess.
  factory PhoneStatus.fromMap(Map<Object?, Object?> map) => PhoneStatus(
    sdk: switch (map['sdk']) {
      final int sdk => sdk,
      _ => 0,
    },
    model: switch (map['model']) {
      final String model => model,
      _ => '',
    },
    accessibility: map['accessibility'] == true,
    sharing: map['sharing'] == true,
    notifications: map['notifications'] != false,
    batteryUnrestricted: map['batteryUnrestricted'] != false,
  );

  /// Android's API level, and the phone's model.
  final int sdk;
  final String model;

  /// The app's accessibility service is on: viewers may control the phone,
  /// and agents see and work its screen.
  final bool accessibility;

  /// The screen is shared now: Android's consent is held.
  final bool sharing;

  /// The app may post notifications; always true below Android 13. The
  /// one that shows while the screen is shared carries Stop.
  final bool notifications;

  /// The app is exempt from battery optimisation, so Android does not cut
  /// its connection while the phone sleeps.
  final bool batteryUnrestricted;

  @override
  bool operator ==(Object other) =>
      other is PhoneStatus &&
      other.sdk == sdk &&
      other.model == model &&
      other.accessibility == accessibility &&
      other.sharing == sharing &&
      other.notifications == notifications &&
      other.batteryUnrestricted == batteryUnrestricted;
  @override
  int get hashCode => Object.hash(
    sdk,
    model,
    accessibility,
    sharing,
    notifications,
    batteryUnrestricted,
  );
}

/// The app's Android side (`PhoneChannel.kt`): the phone's state, the
/// settings that let viewers and agents work it, Android's consent to share
/// its screen, and the permissions that keep a shared phone reachable.
///
/// Best effort: where nothing answers (another platform, a test) or a call
/// fails, a question answers false or null and an action does nothing. No
/// call ever throws.
class PhoneChannel {
  const PhoneChannel([this._channel = defaultChannel]);

  static const defaultChannel = MethodChannel('pb_mapper/phone');

  final MethodChannel _channel;

  /// The phone now; null where nothing answers.
  Future<PhoneStatus?> status() async {
    try {
      final map = await _channel.invokeMapMethod<Object?, Object?>('status');
      return map == null ? null : PhoneStatus.fromMap(map);
    } on PlatformException {
      return null;
    } on MissingPluginException {
      return null;
    }
  }

  /// Opens Android's Accessibility settings, where the owner turns the
  /// app's service on.
  Future<bool> accessibility() => _ask('accessibility');

  /// Opens the app's App info, where Android 13 and later first ask to allow
  /// restricted settings for an app installed outside a store.
  Future<bool> appInfo() => _ask('appInfo');

  /// Shows Android's dialog that asks to share the screen. True once the
  /// screen-share service holds the consent and the host may start; false
  /// when the owner declined, or the phone cannot (below Android 11).
  Future<bool> startSharing() => _ask('startSharing');

  /// Stops the screen-share service: only to give back a consent whose host
  /// then failed to start, since stopping the host stops it.
  Future<void> stopSharing() async {
    try {
      await _channel.invokeMethod<void>('stopSharing');
    } on PlatformException {
      // Nothing to give back.
    } on MissingPluginException {
      // Nothing to give back.
    }
  }

  /// Android 13 and later: asks to let the app post notifications; whether
  /// it may.
  Future<bool> requestNotifications() => _ask('requestNotifications');

  /// Opens Android's dialog that lets the app run unrestricted in the
  /// background.
  Future<bool> requestBatteryExemption() => _ask('requestBatteryExemption');

  Future<bool> _ask(String method) async {
    try {
      return await _channel.invokeMethod<bool>(method) ?? false;
    } on PlatformException {
      return false;
    } on MissingPluginException {
      return false;
    }
  }
}

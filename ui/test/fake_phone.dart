import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:pb_mapper_ui/src/ffi/desktop_api.dart';
import 'package:pb_mapper_ui/src/ffi/phone_channel.dart';

import 'fake_desktop_api.dart';
import 'fake_pb_mapper_api.dart';

/// An Android phone's desktop as Rust serves it: it can host from Android
/// 11 (API 30), its one display listed only while the screen is shared, and
/// a host starts only while the screen-share service holds the owner's
/// consent ([sharing]), which [FakePhone] gives. Nothing is remembered.
/// When the host stops, Rust stops the screen share with it.
class FakePhoneDesktop extends FakeDesktopApi {
  FakePhoneDesktop({this.sdk = 34, bool accessibility = false})
    : _accessibility = accessibility;

  /// The name Rust shares the phone under unless it is renamed.
  static const service = 'desktop:android-1a2b3c4d';

  /// Android's API level.
  int sdk;

  /// The screen-share service holds the owner's consent.
  bool sharing = false;

  bool _accessibility;

  /// The app's accessibility service is on, for the remote desktop and, on
  /// a phone set up for agents, for computer use too.
  bool get accessibility => _accessibility;
  set accessibility(bool on) {
    _accessibility = on;
    if (computerUse.accessibility != null) computerUse.accessibility = on;
  }

  @override
  Future<DesktopCapabilities> capabilities() {
    available = sdk < 30
        ? DesktopCapabilities(
            reason: 'platform',
            backgroundService: false,
            permissions: DesktopHostPermissions(input: accessibility),
            phone: true,
          )
        : DesktopCapabilities(
            host: true,
            phone: true,
            backgroundService: false,
            permissions: DesktopHostPermissions(
              screenCapture: sharing,
              input: accessibility,
            ),
            displays: sharing
                ? const [DesktopDisplay(0, 'android:0', 1080, 2400)]
                : const [],
            defaultService: service,
          );
    return super.capabilities();
  }

  /// The name the app last asked a host under, as it sent it.
  String? askedService;

  /// As Rust: no consent, no host; and no name is the phone's own.
  @override
  Future<String> startHost({
    required String service,
    required int displayId,
    required bool allowControl,
    bool relayOnly = false,
    bool privileged = false,
    bool remember = false,
    bool autoStart = false,
    bool background = false,
  }) {
    if (!sharing) failNext('host_start', 'PERMISSION_MISSING');
    askedService = service;
    return super.startHost(
      service: service.isEmpty ? FakePhoneDesktop.service : service,
      displayId: displayId,
      allowControl: allowControl,
      relayOnly: relayOnly,
      privileged: privileged,
      remember: remember,
      autoStart: autoStart,
      background: background,
    );
  }

  @override
  Future<void> stopHost({bool onExit = false}) async {
    await super.stopHost(onExit: onExit);
    sharing = false;
  }

  /// As Rust: the host stops, the screen share ends with it, and the phone
  /// is given another identity.
  @override
  Future<void> revokeTrust() async {
    await super.revokeTrust();
    sharing = false;
  }

  /// The owner ends the share from the status bar or the notification, or
  /// Android does as the screen locks: Rust stops the host by itself and
  /// says so.
  void endShare() {
    sharing = false;
    hostSnapshot = const DesktopHostSnapshot();
    announceHostChange();
  }
}

/// The app over [FakePhoneDesktop].
class FakePhoneApi extends FakePbMapperApi {
  FakePhoneApi({int sdk = 34, bool accessibility = false})
    : _phone = FakePhoneDesktop(sdk: sdk, accessibility: accessibility);

  final FakePhoneDesktop _phone;

  @override
  FakePhoneDesktop get desktop => _phone;
}

/// The app's Android side, `pb_mapper/phone`, as `PhoneChannel.kt` answers
/// it over [desktop]: Android's dialog gives the screen-share consent that
/// Rust's host needs, unless the owner declines ([allowSharing]).
class FakePhone {
  FakePhone(this.desktop);

  final FakePhoneDesktop desktop;

  /// What the owner answers in Android's dialog.
  bool allowSharing = true;

  /// The service attaches once the owner agrees; false stands in for a
  /// consent Android took back before the host started.
  bool attaches = true;

  /// Whether the app may post notifications, and what asking answers.
  bool notifications = true, grantNotifications = true;

  /// Whether the app runs unrestricted, and what Android's dialog answers.
  bool batteryUnrestricted = true, grantBattery = true;

  /// Every method called, in order.
  final calls = <String>[];

  /// Answers the channel until the test ends.
  void install() {
    final messenger =
        TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
    messenger.setMockMethodCallHandler(PhoneChannel.defaultChannel, _answer);
    addTearDown(
      () =>
          messenger.setMockMethodCallHandler(PhoneChannel.defaultChannel, null),
    );
  }

  Future<Object?> _answer(MethodCall call) async {
    calls.add(call.method);
    switch (call.method) {
      case 'status':
        return {
          'sdk': desktop.sdk,
          'model': 'Pixel 8',
          'accessibility': desktop.accessibility,
          'sharing': desktop.sharing,
          'notifications': notifications,
          'batteryUnrestricted': batteryUnrestricted,
        };
      case 'accessibility' || 'appInfo':
        return true;
      case 'startSharing':
        if (desktop.sdk < 30) throw PlatformException(code: 'unsupported');
        if (!allowSharing) return false;
        if (attaches) desktop.sharing = true;
        return true;
      case 'stopSharing':
        desktop.sharing = false;
        return null;
      case 'requestNotifications':
        return notifications = grantNotifications;
      case 'requestBatteryExemption':
        return batteryUnrestricted = grantBattery;
    }
    throw MissingPluginException(call.method);
  }
}

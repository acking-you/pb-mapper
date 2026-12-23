import 'dart:convert';
import 'dart:io';

import 'package:url_launcher/url_launcher.dart';

/// Local, owner-facing actions. These are outside the remote protocol and
/// the tool catalogue. Never interpolate a peer or login into a script.
abstract final class OpenSsh {
  static bool get hostSupported => Platform.isMacOS || Platform.isWindows;

  static Future<bool> hasClient() async {
    if (Platform.isAndroid || Platform.isIOS) return false;
    final windows = Platform.isWindows;
    // The app may inherit a GUI search path different from the terminal.
    if (!windows && await File('/usr/bin/ssh').exists()) return true;
    final path = Platform.environment['PATH'] ?? '';
    final binary = windows ? 'ssh.exe' : 'ssh';
    for (final directory in path.split(windows ? ';' : ':')) {
      if (directory.isNotEmpty && await File('$directory/$binary').exists()) {
        return true;
      }
    }
    return false;
  }

  static Future<ProcessResult> _powershell(String script) => Process.run(
    '${Platform.environment['SystemRoot']}\\System32\\WindowsPowerShell\\v1.0\\powershell.exe',
    ['-NoProfile', '-NonInteractive', '-Command', script],
    stdoutEncoding: utf8,
    stderrEncoding: null,
  );

  // Match the exchange's portable login names for both host suggestions
  // and locally edited commands. Rust also validates every request.
  static final _login = RegExp(r'^[\p{Alphabetic}\p{N}_.@ -]+$', unicode: true);
  static bool validLogin(String name) =>
      name.isNotEmpty &&
      !name.startsWith('-') &&
      name.trim() == name &&
      name.length <= 128 &&
      utf8.encode(name).length <= 128 &&
      _login.hasMatch(name);

  /// The account this app runs as.
  static String? get currentLogin {
    final name = Platform.environment[Platform.isWindows ? 'USERNAME' : 'USER'];
    return name != null && validLogin(name) ? name : null;
  }

  /// Offer the current short name first, then local login accounts.
  /// The owner alone chooses which name to suggest to controllers.
  static Future<List<String>> accounts() async {
    final names = <String>{};
    try {
      if (Platform.isMacOS) {
        final current = await Process.run('/usr/bin/id', ['-un']);
        if (current.exitCode == 0) names.add('${current.stdout}'.trim());
        final list = await Process.run('/usr/bin/dscl', [
          '.',
          '-list',
          '/Users',
          'UniqueID',
        ]);
        if (list.exitCode == 0) {
          for (final line in const LineSplitter().convert(
            list.stdout as String,
          )) {
            final parts = line.trim().split(RegExp(r'\s+'));
            if (parts.length == 2 &&
                (int.tryParse(parts.last) ?? 0) >= 501 &&
                !parts.first.startsWith('_')) {
              names.add(parts.first);
            }
          }
        }
      } else if (Platform.isWindows) {
        final current = Platform.environment['USERNAME'];
        if (current != null) names.add(current);
        final list = await _powershell(r'''
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
Get-LocalUser | Where-Object Enabled | Select-Object -ExpandProperty Name
''');
        if (list.exitCode == 0) {
          names.addAll(const LineSplitter().convert(list.stdout as String));
        }
      }
    } on ProcessException {
      // A managed device can block the directory query. A controller can
      // still supply the login explicitly.
    }
    return names.where(validLogin).toList();
  }

  static Future<bool> openAccounts() => launchUrl(
    Uri.parse(
      Platform.isMacOS
          ? 'x-apple.systempreferences:com.apple.Users-Groups-Settings.extension'
          : 'ms-settings:otherusers',
    ),
  );

  static Future<bool> openOptionalFeatures() =>
      launchUrl(Uri.parse('ms-settings:optionalfeatures'));

  static Future<bool> prepareServer() async {
    if (Platform.isMacOS) {
      return launchUrl(
        Uri.parse(
          'x-apple.systempreferences:com.apple.Sharing-Settings.extension',
        ),
      );
    }
    if (!Platform.isWindows) return false;
    // Only after local confirmation. RunAs displays Windows' own elevation
    // prompt. Do not edit firewall, keys, accounts or sshd_config.
    final result = await _powershell(r'''
$ErrorActionPreference = 'Stop'
$setup = '$ErrorActionPreference = ''Stop''; if (!(Get-Service sshd -ErrorAction SilentlyContinue)) { Add-WindowsCapability -Online -Name OpenSSH.Server~~~~0.0.1.0 }; Set-Service sshd -StartupType Automatic; Start-Service sshd'
$job = Start-Process -FilePath "$PSHOME\powershell.exe" -Verb RunAs -ArgumentList '-NoProfile','-NonInteractive','-Command',$setup -Wait -PassThru
exit $job.ExitCode
''');
    return result.exitCode == 0;
  }
}

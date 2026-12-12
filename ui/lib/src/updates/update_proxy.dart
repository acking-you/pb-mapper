/// The proxy the updater reaches GitHub through, set apart from everything
/// else the app connects to: tunnels and the relay never use it.
library;

import 'dart:io';

enum UpdateProxyMode {
  /// What `HTTPS_PROXY`, `HTTP_PROXY` and `NO_PROXY` say, as before there was
  /// a choice.
  environment,

  /// No proxy, whatever the environment says.
  direct,

  /// An HTTP proxy of the user's.
  custom,
}

/// Where update traffic goes. A custom proxy is an HTTP proxy (`CONNECT` for
/// GitHub's HTTPS), optionally with a user name and password; SOCKS is not
/// something `dart:io` speaks.
class UpdateProxy {
  const UpdateProxy.environment()
    : mode = UpdateProxyMode.environment,
      address = '';
  const UpdateProxy.direct() : mode = UpdateProxyMode.direct, address = '';

  /// [address] as the user wrote it; see [parse].
  const UpdateProxy.custom(this.address) : mode = UpdateProxyMode.custom;

  final UpdateProxyMode mode;
  final String address;

  /// [address] read as a proxy: `host:port`, `http://host:port`, or
  /// `http://user:password@host:port`. Null when it is none of those, or names
  /// a scheme or credentials `dart:io` cannot pass on.
  static Uri? parse(String address) {
    final text = address.trim();
    if (text.isEmpty) return null;
    final Uri uri;
    try {
      uri = Uri.parse(text.contains('://') ? text : 'http://$text');
    } on FormatException {
      return null;
    }
    // `Uri.hasPort` is false for an explicit `:80`, so the port is looked
    // for in the text itself: it must be written out, never assumed.
    final authority = text.split('://').last.split('/').first;
    final hostPort = authority.substring(authority.lastIndexOf('@') + 1);
    if (uri.scheme != 'http' ||
        uri.host.isEmpty ||
        !RegExp(r'^(\[[^\]]*\]|[^:\[\]]+):\d+$').hasMatch(hostPort) ||
        uri.port < 1 ||
        uri.port > 65535 ||
        (uri.path.isNotEmpty && uri.path != '/') ||
        uri.hasQuery ||
        uri.hasFragment) {
      return null;
    }
    if (uri.userInfo.isNotEmpty && _credentials(uri) == null) return null;
    return uri;
  }

  /// The user name and password in [uri], decoded; null when there are
  /// none, or when they cannot be passed through `dart:io`'s proxy setting,
  /// which takes them as `user:password@` in a list split on `;`, trims them,
  /// and ends the user name at its first `:`.
  static (String, String)? _credentials(Uri uri) {
    final colon = uri.userInfo.indexOf(':');
    if (colon <= 0) return null;
    final String user;
    final String password;
    try {
      user = Uri.decodeComponent(uri.userInfo.substring(0, colon));
      password = Uri.decodeComponent(uri.userInfo.substring(colon + 1));
    } on ArgumentError {
      return null;
    }
    final splits = RegExp(r'[;\s]');
    if (user.isEmpty ||
        password.isEmpty ||
        user.contains(':') ||
        user.contains(splits) ||
        password.contains(splits)) {
      return null;
    }
    return (user, password);
  }

  /// Whether this can be used as it stands.
  bool get valid => mode != UpdateProxyMode.custom || parse(address) != null;

  /// What stands for a password wherever an address is shown.
  static const String mask = '••••';

  /// The custom proxy without its password, for showing. The user name
  /// stays encoded as it was typed, so the dialog can save it back as is.
  String get display {
    final uri = parse(address);
    if (uri == null) {
      // Not an address it can read, so whatever precedes an '@' may be a
      // password: mask it rather than show it.
      final text = address.trim();
      final at = text.lastIndexOf('@');
      if (at < 0) return text;
      final scheme = text.indexOf('://');
      final prefix = scheme < 0 || scheme > at
          ? ''
          : text.substring(0, scheme + 3);
      return '$prefix$mask@${text.substring(at + 1)}';
    }
    final host = uri.host.contains(':') ? '[${uri.host}]' : uri.host;
    final user = _credentials(uri) == null
        ? ''
        : '${uri.userInfo.substring(0, uri.userInfo.indexOf(':'))}:$mask@';
    return 'http://$user$host:${uri.port}';
  }

  /// Point [client] at this proxy. A custom proxy that does not parse sends
  /// nothing anywhere rather than going around it.
  void applyTo(HttpClient client) {
    switch (mode) {
      case UpdateProxyMode.environment:
        client.findProxy = HttpClient.findProxyFromEnvironment;
      case UpdateProxyMode.direct:
        client.findProxy = (_) => 'DIRECT';
      case UpdateProxyMode.custom:
        final uri = parse(address);
        if (uri == null) {
          throw ArgumentError.value(address, 'address', 'not an HTTP proxy');
        }
        final host = uri.host.contains(':') ? '[${uri.host}]' : uri.host;
        final user = switch (_credentials(uri)) {
          (final name, final password) => '$name:$password@',
          null => '',
        };
        client.findProxy = (_) => 'PROXY $user$host:${uri.port}';
    }
  }

  @override
  bool operator ==(Object other) =>
      other is UpdateProxy && other.mode == mode && other.address == address;

  @override
  int get hashCode => Object.hash(mode, address);
}

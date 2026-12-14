import 'dart:convert';

/// The words an agent is set up with, for the local endpoint at [url]
/// (`http://127.0.0.1:PORT`) and its MCP address [mcpUrl], each carrying
/// [token] as given: the page passes the real one to copy and a masked one
/// to show.
abstract final class AgentSnippets {
  /// Claude Code's own command, for every project of this user: its
  /// default scope is the folder the terminal happens to be in.
  static String claudeCode({required String mcpUrl, required String token}) =>
      'claude mcp add --transport http --scope user pb-mapper $mcpUrl '
      '--header "Authorization: Bearer $token"';

  /// An `mcpServers` entry, as Cursor and other clients that take a server
  /// by its URL read it.
  static String mcpJson({required String mcpUrl, required String token}) =>
      const JsonEncoder.withIndent('  ').convert({
        'mcpServers': {
          'pb-mapper': {
            'type': 'http',
            'url': mcpUrl,
            'headers': {'Authorization': 'Bearer $token'},
          },
        },
      });

  /// One call per operation. Each example is inert until the owner
  /// has selected a target and uncommented it.
  static String rest({
    required String url,
    required String token,
    required String computerId,
    required ({String list, String screenshot, String click, String file})
    comments,
  }) {
    final root = '$url/v1/computers';
    final target = '$root/${Uri.encodeComponent(computerId)}';
    return [
      'pbmapper_api() {',
      '  curl --noproxy "*" -fsS -H "Authorization: Bearer $token" "\$@"',
      '}',
      '',
      '# ${comments.list}',
      'pbmapper_api "$root"',
      '',
      '# ${comments.screenshot}',
      '# pbmapper_api -H "Content-Type: application/json" -d \'{"format":"jpeg"}\' "$target/tools/screenshot" | jq -er ".images[0].data" | base64 -d > screen.jpg',
      '',
      '# ${comments.click}',
      '# pbmapper_api -H "Content-Type: application/json" -d \'{"steps":[{"op":"swipe","direction":"up"},{"op":"wait","ms":350}],"screenshot":true}\' "$target/steps"',
      '',
      '# ${comments.file}',
      '# pbmapper_api --upload-file ./report.pdf "$target/files/report.pdf"',
      '# pbmapper_api --output ./received.pdf "$target/files/FILE_ID"',
    ].join('\n');
  }
}

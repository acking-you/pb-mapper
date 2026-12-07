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

  /// curl against the REST endpoint, as bash and zsh take it: the
  /// computers, a screenshot of [computerId], and a click on it, in the
  /// pixels of the capture it names: the id the screenshot answered, 1
  /// here for the example. Every
  /// tool is `/v1/computers/{id}/tools/{tool}`, with the MCP tool's
  /// arguments as JSON. [comments] say what each does, in the reader's
  /// language.
  static String rest({
    required String url,
    required String token,
    required String computerId,
    required ({String list, String screenshot, String click}) comments,
  }) {
    final auth = '-H "Authorization: Bearer $token"';
    const json = '-H "Content-Type: application/json"';
    final tools = '$url/v1/computers/$computerId/tools';
    return [
      '# ${comments.list}',
      'curl $auth $url/v1/computers',
      '',
      '# ${comments.screenshot}',
      "curl $auth $json -d '{\"max_size\": 1568}' $tools/screenshot",
      '',
      '# ${comments.click}',
      "curl $auth $json -d '{\"capture\": 1, \"x\": 640, \"y\": 360}' $tools/click",
    ].join('\n');
  }
}

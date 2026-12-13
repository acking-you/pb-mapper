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

  /// A short curl session. The example click stays commented until the
  /// caller checks the target and supplies a new action ID.
  static String rest({
    required String url,
    required String token,
    required String computerId,
    required ({String list, String screenshot, String click}) comments,
  }) {
    final auth = '-H "Authorization: Bearer $token"';
    const json = '-H "Content-Type: application/json"';
    final tools = '$url/v1/computers/${Uri.encodeComponent(computerId)}/tools';
    const session = r'-H "Pb-Mapper-Session-Id: $session"';
    return [
      '# ${comments.list}',
      'curl -fsS $auth "$url/v1/computers"',
      '',
      '# ${comments.screenshot}',
      'session=\$(curl -fsS -D - -o /dev/null $auth -X POST "$url/v1/sessions" | '
          r"""awk 'tolower($1) == "pb-mapper-session-id:" {gsub(/\r/,"",$2); print $2}')""",
      'shot=\$(curl -fsS $auth $session $json -d \'{"max_size":1568}\' "$tools/screenshot")',
      r"""capture=$(printf '%s' "$shot" | jq -er '.result.capture')""",
      r"""picture=$(mktemp) && printf '%s' "$shot" | jq -er '.images[0].data' | base64 -d > "$picture" && echo "$picture" """,
      '',
      '# ${comments.click}',
      '# click=\$(jq -nc --argjson capture "\$capture" --arg id "\$(uuidgen)" '
          r"""'{capture:$capture,x:640,y:360,action_id:$id}')""",
      '# curl -sS $auth $session $json -d "\$click" "$tools/click"',
      '# curl -fsS $auth $session -X DELETE "$url/v1/sessions"',
    ].join('\n');
  }
}

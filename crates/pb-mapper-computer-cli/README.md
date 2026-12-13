# pb-mapper-computer

Run the computer gateway for a local SDK client, provide MCP over stdio,
or share your own computer with agents. The GUI app includes a gateway too.
Use one gateway per set of permissions. A client with its bearer token
can reach every computer configured in that gateway.

## Install

```sh
cargo install pb-mapper-computer-cli --locked
pb-mapper-computer --help
```

The installed binary is `pb-mapper-computer`. The relay and tunnels are
distributed separately in `pb-mapper-cli`.

## Run a local gateway

Set these variables privately in the gateway process.

| Variable | Value |
| --- | --- |
| `PB_MAPPER_SERVER` | Relay host and port |
| `MSG_HEADER_KEY` | The relay credential for this namespace |
| `PB_MAPPER_GATEWAY_COMPUTERS` | Comma-separated invitations. Use one `pba1.` invitation per agent. The gateway also accepts `pbc1.` and `pbd1.`. |
| `PB_MAPPER_GATEWAY_TOKEN` | Private token for local clients. Omit it to generate a new one printed once at startup. |

Run `pb-mapper-computer gateway`. It serves REST at `http://127.0.0.1:47391/v1`
and MCP at `http://127.0.0.1:47391/mcp` by default. Use `--port` to select
another loopback port. Stop it with Ctrl+C. Starting the gateway does
not enable sharing on this machine.

Supply the local token to [the Node.js or Bun client](https://github.com/acking-you/pb-mapper/tree/master/js#computer-use).
Keep owner and manager invitations out of the fleet. For a single
stdio MCP connection use `pb-mapper-computer mcp` with
`PB_MAPPER_COMPUTER_INVITATION`.

See the [Rust SDK guide](https://github.com/acking-you/pb-mapper/tree/master/crates/pb-mapper#computer-use)
for embedding, shared control and rendering cursors. The
[computer use guide](https://github.com/acking-you/pb-mapper/blob/master/docs/computer-use.zh-CN.md)
covers host permissions and the CLI in Chinese.

# Relay

One always-on local MCP server that lets any MCP client (Claude Code, IDE
plugins, Mochi, Lumen, scripts) use any LLM agent CLI on this PC through one
interface: ask, run agent tasks that read and modify files, resume, steer,
hand off between providers, schedule, and see usage. Providers are TOML files,
not code. Design: [`docs/superpowers/specs/2026-11-30-relay-design.md`](docs/superpowers/specs/2026-11-30-relay-design.md).

## Install

```powershell
cargo build --release
.\target\release\relay.exe install        # --no-autostart, --no-claude to skip parts
```

`install` creates `%LOCALAPPDATA%\Relay\` (config, starter providers,
`relay.db`), copies `relay.exe`/`relayw.exe` to `%LOCALAPPDATA%\Relay\bin`,
starts Relay at login (no window, restarted if it crashes), adds `relay` to
Claude Code (user scope) with its own key, installs the `relay-provider`
skill, and starts the service on `http://127.0.0.1:4791/mcp`.

## Connect a project or client

Relay only listens on this PC, and only while it runs (it starts at login;
`relay restart` restarts it). A client connects one of two ways:

| Way | How | Key |
|---|---|---|
| stdio | starts `%LOCALAPPDATA%\Relay\bin\relay.exe stdio` | none needed: it reads `stdio.key`. All stdio clients show as `stdio` (`whoami`) |
| HTTP | `http://127.0.0.1:4791/mcp` with `Authorization: Bearer <key>` | its own: `relay mcp-config --name <n>` (prints the config) or `relay key add <n>`; `relay key list`, `relay key remove <n>` |

**Claude Code** already has Relay in every project (`install` adds it at user
scope).

**Register a project.** To give a project Relay for its own agents, put this
in the project's `.mcp.json`. It holds no secret, so it can be committed. A
coding agent can do this when asked to "register Relay in this project":

```json
{
  "mcpServers": {
    "relay": {
      "type": "stdio",
      "command": "${LOCALAPPDATA}\\Relay\\bin\\relay.exe",
      "args": ["stdio"]
    }
  }
}
```

Claude Code asks to approve it the next time `claude` starts in that folder.
Other clients use their own config file and may write the variable another
way (e.g. `${env:LOCALAPPDATA}`), or take the full path. When the project
needs its own name in Relay (to revoke it alone), use HTTP with its own key
instead, kept out of the repo: `"Authorization": "Bearer ${RELAY_KEY}"`.

**Call Relay from code.** Any MCP client library works. Python (`pip install
mcp`, tested with 2.3), with a key from `relay key add my-app` in `RELAY_KEY`:

```python
import asyncio, os
from mcp import ClientSession
from mcp.client.streamable_http import create_mcp_http_client, streamable_http_client

async def main():
    headers = {"Authorization": f"Bearer {os.environ['RELAY_KEY']}"}
    async with create_mcp_http_client(headers=headers) as http:
        async with streamable_http_client("http://127.0.0.1:4791/mcp", http_client=http) as (r, w, *_):
            async with ClientSession(r, w) as s:
                await s.initialize()
                t = await s.call_tool("run_task", {"prompt": "Fix the failing test",
                                                   "cwd": r"C:\path\to\project", "provider": "deepcode"})
                print(t.content[0].text)  # holds task_id; then task_result {task_id, wait_s}

asyncio.run(main())
```

Without a key, start `relay.exe stdio` with the library's stdio client
instead. To hear when a task ends without polling, read `GET /events` (below).

## Providers

`%LOCALAPPDATA%\Relay\providers\*.toml`. Shipped: `claude`, `opencode`, `ori`,
`deepcode`, and templates (`providers\templates\`) for `ollama`,
`claude-ollama`, `opencode-ollama` that load once you copy them with an
`endpoint`. Ask your agent to "add a Relay provider" (the `relay-provider`
skill), or write the file by hand and run `relay test <name>`.

Routes (`routes.toml`) are fallback chains: `provider[:model-glob]`.

## Tools

| Area | Tools |
|---|---|
| Providers | `providers`, `models`, `auth_status`, `usage`, `provider_test`, `provider_save`, `cli_extras`, `unbench`, `whoami` |
| One-shot | `ask` |
| Tasks | `run_task`, `task_status`, `task_result`, `task_log`, `task_changes`, `tasks`, `cancel`, `continue_task`, `steer`, `btw`, `slash`, `respond`, `handoff`, `task_merge`, `task_discard`, `task_decisions` |
| Sessions | `sessions`, `resume_session`, `transcript` |
| Scheduling | `schedule`, `schedules`, `unschedule` |

`GET /events` (SSE, same bearer key) streams task notices.

## CLI

```
relay serve | stdio | install | uninstall [--purge] | restart [--wait|--force]
relay key add|list|remove <name>      relay secret set <target>
relay test <provider>                 relay mcp-config
```

## Tests

```
cargo test                              # fake-cli integration tests, no network
cargo test -- --ignored live_           # one real prompt per provider
$env:RELAY_LIVE_OLLAMA="http://127.0.0.1:11435"; cargo test -- --ignored live_ollama
```

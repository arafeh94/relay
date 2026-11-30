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

Other clients: `relay mcp-config` prints an HTTP config with a new key;
stdio-only clients run `%LOCALAPPDATA%\Relay\bin\relay.exe stdio`.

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
relay serve | stdio | install | uninstall [--purge]
relay key add|list|remove <name>      relay secret set <target>
relay test <provider>                 relay mcp-config
```

## Tests

```
cargo test                              # fake-cli integration tests, no network
cargo test -- --ignored live_           # one real prompt per provider
$env:RELAY_LIVE_OLLAMA="http://127.0.0.1:11435"; cargo test -- --ignored live_ollama
```

# Relay conformance suite

Black-box tests for Relay. They start whichever Relay `RELAY_CMD` names as a
separate process and check it only through its public surface: the CLI, the HTTP
endpoints (`/health`, `/events`, `/admin/restart`), the MCP tools over streamable
HTTP (`/mcp`), and files in the data folder. The same suite runs against the Rust
build and the Node.js port.

The tests are ports of `tests/r1_core.rs` … `r5_stream.rs`, `restart.rs` and
`stdio_shim.rs` (one `*.test.js` per Rust file, same test names). `live.rs` (real
CLIs) is not ported.

## Run

Node.js 22.5 or later (`node:sqlite` is used by one test).

```powershell
cd conformance
npm ci

# Rust (default: ..\target\debug\relay.exe; build it first with `cargo build`)
npm test

# any other build
$env:RELAY_CMD = 'C:\path\to\relay.exe'; npm test
# the Node port: a command line, split into program + arguments
$env:RELAY_CMD = 'node C:\...\node\dist\relay.js'; npm test

# one file / one test
node --test --test-concurrency=1 r2_tasks.test.js
node --test --test-name-pattern=steer_btw_slash r3_sessions.test.js
```

Tests run one at a time (`--test-concurrency=1`); a full run takes about three
minutes.

## What the harness does (`harness.js`)

- Makes a temp data dir under `%TEMP%` (`relay-conf-home-*`) and writes
  `relay.toml` (`port = <free port>`, `default_route = "main"`), `routes.toml` and
  `providers\*.toml`. It never touches `%LOCALAPPDATA%\Relay` and never uses
  port 4791.
- Creates a client key with `<RELAY_CMD> key add test`.
- Starts `<RELAY_CMD> serve` and waits for `GET /health`.
- Connects an MCP client (`@modelcontextprotocol/sdk`, streamable HTTP,
  `Authorization: Bearer <key>`). `call(tool, args)` returns `{ok, value}`: `ok` is
  "not `isError`", `value` is the text content parsed as JSON (else the text).
- On close: cancels active tasks, kills the service, kills agent processes left
  behind (via the pid files under `tasks\`), deletes the temp dirs.

Providers run `fake-cli.js` (a port of `src/bin/fake-cli.rs`) as
`run = ['<node.exe>', '<abs path>\fake-cli.js', ...]`.

## Environment Relay gets

| Variable | Value | Why |
|---|---|---|
| `RELAY_HOME` | the temp data dir | data dir instead of `%LOCALAPPDATA%\Relay` |
| `RELAY_SECRETS_FILE` | `<home>\test-secrets.json` = `{"test/foo": "s3cret-value"}` | replaces Credential Manager for `cred:` env values |
| `RELAY_NO_TOAST` | `1` | no Windows toasts |
| `RELAY_EXE` | the exe, only when `RELAY_CMD` is a single `.exe` | what runs `agent-host` |
| `PATH` | the test's PATH minus folders holding `claude`, `opencode`, `ori`, `deepcode`, `codex`, `agy`, `qwen` | `serve` turns a starter (and Claude profiles) live when its CLI is on PATH; tests must never run a real agent |

## What a Relay must do for this suite

- `relay key add <name>` prints the new key as the first line of stdout and exits 0.
- `relay serve` reads `port` from `relay.toml`, answers `GET /health` with 200 and
  `{"name": "relay", ...}`, fills an empty data dir with the starters
  (`routes.toml` with `[route.quick]`, `stdio.key`, starter providers as templates
  when their CLIs are missing), exits with code 75 after a forced
  `POST /admin/restart?force=1`.
- `relay stdio` reads `stdio.key` and `relay.toml` from `RELAY_HOME`.
- Task runs are hosted by a detached agent host that writes
  `tasks\<id>\turn-<n>\host\{host.pid, child.pid, exit.json}`; the suite reads the
  pid files (to kill a host in one test and to check that cancel stopped the agent)
  and checks that `exit.json` is missing after a hard kill.
- `relay.db` has a `schedules` table with an RFC 3339 `next_run` column: the cron
  catch-up test back-dates it with `node:sqlite` while the service is stopped (the
  only place the suite depends on the database layout).
- `[cancel]` commands run in the OS temp dir (`{task}.cancelled` appears in `%TEMP%`).

## Skipped

- `skill_ships_and_documents_the_flow`: the skill text is only reachable through
  `relay install`, which this suite must never run.

## Not in the Rust suite

- `respond_returns_after_the_task_left_needs_input`: `respond` returns only once
  the task has left needs_input (Relay 0.1.0 returned before, a race).
- `version_names_the_runtime`: `relay --version` prints `relay X.Y.Z (rust)` or
  `relay X.Y.Z (node)`.
- `shim_exits_cleanly_when_the_client_closes`: `relay stdio` exits with 0 and an
  empty stderr once its client closes stdin.

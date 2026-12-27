# Relay

One always-on local MCP server that lets any MCP client (Claude Code, IDE
plugins, Mochi, Lumen, scripts) use any LLM agent CLI on this PC through one
interface: ask, run agent tasks that read and modify files, resume, steer,
hand off between providers, schedule, and see usage. Providers are TOML files,
not code. Design: [`docs/superpowers/specs/2026-11-30-relay-design.md`](docs/superpowers/specs/2026-11-30-relay-design.md).

**Two runtimes, one Relay.** Relay runs as a **Rust** program (lightest) or on **Node.js** (runs where Windows
Smart App Control blocks unsigned programs). Both behave the same, share the same data, keys and providers, and are
checked by the same conformance suite; the installer picks one, and you can switch any time (see [Install](#install)).

## Requirements

| What | Why | Install |
|---|---|---|
| Windows 10/11 x64 | Relay runs as a per-user Windows service-like process | — |
| Node.js 22.5 or newer | The `node` runtime runs on it; most provider CLIs are npm packages | `winget install OpenJS.NodeJS.LTS` (`install.ps1` does it when the `node` runtime needs it) |

Only to build from source: Git (`winget install Git.Git`), Rust 1.85 or newer (`winget install Rustlang.Rustup`, then
`rustup default stable`) and the MSVC C++ build tools, which the Rust MSVC toolchain links with
(`winget install Microsoft.VisualStudio.2022.BuildTools --override "--quiet --wait --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"`;
skip if Visual Studio with C++ is installed).

**Provider CLIs** (install only the ones you want; `relay install` turns on a provider only when its CLI is on PATH, and keeps the others in `providers\templates\` with the command to install them. Install a CLI later and run `relay install` again, or restart Relay, to turn it on):

| Provider | CLI it runs | Install |
|---|---|---|
| `claude` | Claude Code (`claude`) | `npm install -g @anthropic-ai/claude-code`, then run `claude` once to sign in |
| `opencode` | OpenCode (`opencode`) | `npm install -g opencode-ai`, then `opencode auth login` for any paid providers (free models work without) |
| `ori` | Ori (`ori`): Claude Code on OpenRouter | see Ori's own documentation; needs an OpenRouter key |
| `deepcode` | DeepCode CLI (`deepcode`) | see DeepCode's own documentation; model and key in `~/.deepcode/settings.json` |
| `codex` | OpenAI Codex CLI (`codex`) | `npm install -g @openai/codex`, then `codex login` (ChatGPT sign-in or API key) |
| `antigravity` | Google Antigravity CLI (`agy`) | PowerShell: `irm https://antigravity.google/cli/install.ps1 \| iex`; macOS/Linux: `curl -fsSL https://antigravity.google/cli/install.sh \| bash`. Then run `agy` once to sign in with Google. Written from its docs, not yet tested against the real CLI |
| `qwen` | Qwen Code (`qwen`) | `npm install -g @qwen-code/qwen-code` (Node 22+), then run `qwen` and `/auth` to sign in (subscription, ModelStudio plan or API key; the free tier has ended). Written from its docs, not yet tested against the real CLI |
| `ollama`, `claude-ollama`, `opencode-ollama` | an Ollama server (local or tunnelled) | templates in `providers\templates\`: copy one and set its `endpoint` |

## Install

In PowerShell (no admin rights, nothing to build):

```powershell
irm https://raw.githubusercontent.com/arafeh94/relay/main/install.ps1 | iex
```

[`install.ps1`](install.ps1) picks a runtime (below), downloads it from the latest
[release](https://github.com/arafeh94/relay/releases), checks its SHA-256 and runs its `relay install`. It prints
which runtime it chose and why.

**Two runtimes, one Relay.** Same tools, CLI, config, providers and data; the [conformance suite](conformance/)
checks that they behave the same.

| Runtime | What runs | Choose it when |
|---|---|---|
| `rust` | `relay.exe`, a native program | the default: the lightest |
| `node` | Relay's JavaScript on Node.js 22.5+ (installed with winget if missing) | Windows Smart App Control is on: it blocks `relay.exe` until releases are signed, while Node.js is signed. About 50 MB of RAM |

**Choosing.** By default (`auto`) it takes `node` when Smart App Control is on, else `rust`; asking for `rust` while
Smart App Control is on stops with an explanation. To choose yourself:

```powershell
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/arafeh94/relay/main/install.ps1))) -Runtime node
$env:RELAY_RUNTIME = 'node'; irm https://raw.githubusercontent.com/arafeh94/relay/main/install.ps1 | iex   # the same
```

Other options: `-Version v0.2.0` (a given release), `-NoAutostart`, `-NoClaude` (skip those parts of the install),
`-From <folder>` (install an unpacked build instead of downloading).

**Switching.** Run `install.ps1` again with the other runtime. It stops Relay, removes the other runtime's program
files and login entry, and installs the new one; config, keys, providers and the database are kept. Secrets set with
`relay secret set` are kept per runtime (`rust`: Windows Credential Manager; `node`: `%LOCALAPPDATA%\Relay\secrets.json`,
readable only by you): store them again after switching (the installer lists the ones your providers use).

**What `install` does:** creates `%LOCALAPPDATA%\Relay\` (config, starter providers, `relay.db`), copies the runtime
into it (`bin\relay.exe` and `relayw.exe`, or `node\` for the `node` runtime), writes `bin\relay.cmd`, starts Relay
at login (no window, restarted if it crashes), adds `relay` to Claude Code (user scope, in the default config and
every `~/.claude-<name>` profile), installs the `relay-provider` skill, and starts the service on
`http://127.0.0.1:4791/mcp`.

**The command** is `%LOCALAPPDATA%\Relay\bin\relay.cmd` with either runtime: use it in scripts, docs and client
configs.

**Check it works:**

```powershell
$relay = "$env:LOCALAPPDATA\Relay\bin\relay.cmd"
& $relay --version                 # "relay 0.2.0 (rust)" or "relay 0.2.0 (node)" (or newer)
& $relay key list                  # lists client keys (the service is reachable)
& $relay test claude               # step-by-step check of one provider; repeat per provider you installed
```

A provider that fails `relay test` can be fixed with the `relay-provider` skill ("fix the Relay provider for X") or by editing its TOML in `%LOCALAPPDATA%\Relay\providers\`.

**By hand:** take `relay-<version>-windows-x64.zip` (`rust`) or `relay-<version>-windows-node.zip` (`node`) and its
`.sha256` from [Releases](https://github.com/arafeh94/relay/releases), unzip it anywhere and run `.\relay.exe install`
or `node dist\relay.js install` (`--no-autostart`, `--no-claude` to skip parts).

**From source:**

```powershell
git clone https://github.com/arafeh94/relay.git
cd relay
cargo build --release                                            # rust
.\install.ps1 -Runtime rust -From .\target\release
cd node; npm ci; npm run build; cd ..                            # node
.\install.ps1 -Runtime node -From .\node
```

**Update:** run `install.ps1` again (or, from source, pull, build and run it with `-From` again). It replaces the
program, keeps your config, keys and database, and restarts Relay. `relay restart --wait` is enough if only config
changed.

**Smart App Control:** Windows 11's Smart App Control blocks programs nobody signed: `relay.exe` until releases are
signed, and the many files a Rust build makes (*"Part of this app has been blocked ... can't confirm who published
...dll"*). `install.ps1` sees it is on and installs the `node` runtime instead: Node.js is signed and Relay's
JavaScript has no native code. There is no need to turn Smart App Control off (on many Windows versions it can't be
turned back on without resetting Windows). In evaluation mode it doesn't block; if Windows turns it on later, run
`install.ps1` again and it moves Relay to `node`. A coding agent installing Relay should stop and tell the user if
Windows still blocks something, instead of retrying.

**Uninstall:** `relay.cmd uninstall` (keeps `%LOCALAPPDATA%\Relay`), or `relay.cmd uninstall --purge` to delete it too.

## Installing with a coding agent

If you are an AI coding agent (Claude Code or similar) asked to install Relay, follow this order and verify each step before the next:

1. **Install** with the installer, passing no runtime (it picks the right one for this PC):

   ```powershell
   irm https://raw.githubusercontent.com/arafeh94/relay/main/install.ps1 | iex
   ```

   It downloads the latest release, checks its SHA-256, installs Node.js with winget if the `node` runtime needs
   it, and ends with `Installed relay <version> (<runtime>).` and the command to use,
   `%LOCALAPPDATA%\Relay\bin\relay.cmd`. If it stops, report its message. If Windows blocks a file anyway (*"can't
   confirm who published"*, an App Control or Smart App Control notice), even with the `node` runtime: stop and tell
   the user; do not retry, switch runtime or try to get around it.
2. **Only if the user asks for a build from source:** check `git --version` and `cargo --version` (must be 1.85+)
   for `rust`, or `node --version` (22.5+) for `node`; install anything missing with the `winget` commands above
   (the MSVC build tools install is large: tell the user and ask first; a `link.exe` not found error means it is
   missing), then clone and build as in "From source" and install with `install.ps1 -From`. Do not continue on a
   build error; Smart App Control as in step 1.
3. **Check it works:** run the three checks in "Check it works". The service must answer before you go on.
4. **Providers:** ask the user which ones they want (or use the CLIs already on PATH: check `Get-Command claude, opencode, ori, deepcode`). Install missing CLIs with the table above, let the user sign in interactively (`claude`, `opencode auth login`), then `relay.cmd test <name>` each one. Use the `relay-provider` skill for new or broken providers; do not hand-edit secrets into TOML files (use `relay.cmd secret set`).
5. **Client keys:** a project that calls Relay over HTTP needs its own key: `relay.cmd key add <project>`. The key is printed once: have the user run it in their own terminal, or put it straight into the app's own secret store. Never write keys to files in a repository or to logs.
6. **Report** which runtime was installed, which providers passed `relay test` and which are offline, and why.

## Connect a project or client

Relay only listens on this PC, and only while it runs (it starts at login;
`relay restart` restarts it). A client connects one of two ways:

| Way | How | Key |
|---|---|---|
| stdio | starts `%LOCALAPPDATA%\Relay\bin\relay.cmd stdio` | none needed: it reads `stdio.key`. All stdio clients show as `stdio` (`whoami`) |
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
      "command": "${LOCALAPPDATA}\\Relay\\bin\\relay.cmd",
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

Without a key, start `relay.cmd stdio` with the library's stdio client
instead. To hear when a task ends without polling, read `GET /events` (below).

## Carrying on an ask

An `ask` result has the `session` it ran in. Pass it back as `session`, with the same `provider` and `cwd`, and the
next `ask` carries on from there: the model still knows what it read, so the prompt holds only what's new. It needs a
provider with a `[resume]` section. The result also says how many times the model was called (`calls`), how much of
`tokens_in` came from the prompt cache (`tokens_cached`) and how full the session is (`context`); each is null when
the CLI doesn't tell.

## Streaming

Optional: clients that don't ask get exactly what they got before. Text is
sent in chunks gathered over about 100 ms.

**`ask`:** pass `stream: true` and the answer's text arrives as MCP progress
notifications on the call's progress token while it is written (`message` =
the new text, `progress` = bytes so far), then the usual result. Without
`stream: true` no progress is sent, even if the call carries a token (some
client libraries put one on every call). In Python, `progress_callback`
supplies the token:

```python
async def on_text(progress, total, message):
    print(message, end="", flush=True)

r = await s.call_tool("ask", {"prompt": "...", "provider": "claude", "stream": True}, progress_callback=on_text)
```

Pass `events: true` too for what happens around the text: messages marked with a leading U+001D, one JSON object each.
`{"session"}` comes as soon as the session is known (carry it on even after a cancel), `{"said"}` is a sentence the model
writes while it works, and `{"agent": id, ...}` follows each agent: `state` "running" with its `title`, each `step`, then
`state` "done", "failed" or "stopped" with its `report`, `ms` and `tokens` (a
report may follow in a message of its own). A step that says what it's for has that first, then U+001F and what it runs:
`Check the Dockerfile\u001fRunning git log -1`.

`btw: "<session>"` (with its `provider` and `cwd`) asks a side question: it is answered from a copy of that session, even
while it works, and the session stays as it was.

Cancelling the call (MCP `notifications/cancelled`) stops the CLI and everything it started.

If a route falls back to another provider, the text of the failed attempt
was already streamed: the final result is the answer.

**Tasks:** `GET /events?task=<id>` (same bearer key) carries that task's
notices plus its live output as `text` events:

```
event: text
data: {"event":"text","task_id":"...","offset":1200,"next":1234,"text":"..."}
```

`offset`..`next` is where the text sits in the task's output (bytes), the same
positions `task_log` uses. To show a task from the start, read
`task_log since=0` first, then skip `text` events whose `next` is not past
your cursor. If an event's `offset` is past your cursor, or you get a
`lagged` event, read the gap with `task_log since=<cursor>`. The final `task`
notice can arrive just before the last `text`: on it, read
`task_log since=<cursor>` once more. Plain `GET /events` sends task notices
only, as before.

## Installed and removed CLIs

While it runs, Relay looks once a minute, and on `models` with `refresh: true` (so on `/model` in the chat screen), for
the CLIs it has starters for: one installed meanwhile is turned on. A provider whose CLI is gone is left out of `models`
and listed under `not_installed` in `providers`; its file stays, so it is back as it was when the CLI is. (Rust runtime)

## Agents

`ask` with `agents: N` lets the model hand parts of the work to at most N agents at once; `0` lets it start none, and
leaving it out runs the provider as its file has it. The CLI runs the agents: Relay turns them on, caps and reports
them, as the provider's `[agents]` section says. `providers` lists "agents" among the features of those that have one;
for the others the call runs without, and the result's `agents` is null.

Claude Code, Ori and Codex keep to the limit themselves. OpenCode and Antigravity have no setting for it, so say it in
the prompt too. DeepCode and plain Ollama models have no agents.

`stop_agent` stops one agent of a running `ask` by the id in its events (Rust runtime); the other agents and the answer
go on. It works for agents whose start event has `stop`: those of Claude Code and the CLIs that speak as it does.

### Agents working together

A task can start others with `run_task`, on any provider. A task and everything started below it is one **job**, led by
its first task. The agents of a job (Rust runtime) have:

- `message`: to an agent's task id, `"lead"` or `"all"`. The reader sees which agent sent it and that it is not from
  the user, with the text quoted. A running agent reads it at once if its provider can be steered, else in `inbox` or
  when its turn ends; a finished one is woken to read it. `"all"` wakes nobody. A cancelled task is not woken.
- `inbox`: the unread messages, with `wait_s` to wait for one. `task_result` returns early for a message too, so a lead
  waiting for a helper still hears its question.
- `team`: the agents, their states, the to-do list and (with `messages: N`) the last messages. Clients can follow a job
  with it: `job` is any task of it.
- `todo_add`, `todo_claim`, `todo_update`: one shared list. Only one agent can have an item, and an agent that fails or
  is cancelled gives its items back.

Messages are kept in `relay.db`, so a restart loses none. In one job they start at most `wakes_per_hour` turns an hour
(`relay.toml`, default 30), so two agents can't keep each other going forever.

Claude Code, Ori, Codex and OpenCode get these as MCP tools. DeepCode, which takes no MCP server for one run, uses the
`relay team` command in its shell. Antigravity can do neither (its sandbox keeps the shell from reaching Relay). For it,
any other provider, and a read-only agent with only the shell way, Relay sends the agent's answer to a message back:
it can be asked and can answer, but not write to others by itself.

## Providers

`%LOCALAPPDATA%\Relay\providers\*.toml`. Shipped: `claude`, `opencode`, `ori`,
`deepcode`, `codex`, `antigravity`, `qwen`, and templates (`providers\templates\`) for `ollama`,
`claude-ollama`, `opencode-ollama` that load once you copy them with an
`endpoint`. Ask your agent to "add a Relay provider" (the `relay-provider`
skill), or write the file by hand and run `relay test <name>`.

**Profiles** (a second account of the same CLI): a provider file can build on
another with `extends`, setting only what differs. `relay install` finds
Claude Code profiles by itself: every `~/.claude-<name>` folder that holds a
Claude config becomes a `claude-<name>` provider. The file it writes for
`~/.claude-work`:

```toml
# providers\claude-work.toml
name    = "claude-work"
extends = "claude"
[env]
CLAUDE_CONFIG_DIR = "{home}/.claude-work"
```

It runs with that profile's sign-in and settings, and its sessions and
transcripts are read from that folder. Tables merge with the base key by key;
other values replace the base's. `{home}` is the user's home folder.

Routes (`routes.toml`) are fallback chains: `provider[:model-glob]`.

## Tools

| Area | Tools |
|---|---|
| Providers | `providers`, `models`, `auth_status`, `usage`, `provider_test`, `provider_save`, `cli_extras`, `unbench`, `whoami` |
| One-shot | `ask` |
| Tasks | `run_task`, `task_status`, `task_result`, `task_log`, `task_changes`, `tasks`, `cancel`, `continue_task`, `steer`, `btw`, `slash`, `respond`, `handoff`, `task_merge`, `task_discard`, `task_decisions` |
| Agents | `team`, `message`, `inbox`, `todo_add`, `todo_claim`, `todo_update` |
| Sessions | `sessions`, `resume_session`, `transcript` |
| Scheduling | `schedule`, `schedules`, `unschedule` |

`GET /events` (SSE, same bearer key) streams task notices; `?task=<id>` adds that task's live text (see [Streaming](#streaming)).

## CLI

`%LOCALAPPDATA%\Relay\bin\relay.cmd`, with either runtime:

```
relay serve | stdio | install | uninstall [--purge] | restart [--wait|--force]
relay key add|list|remove <name>      relay secret set <target>
relay test <provider>                 relay mcp-config
relay --version                       # names the runtime: "relay 0.2.0 (rust)"
```

**The chat screen (Rust runtime).** Type `relay` alone in a folder: a chat like Claude Code's, on any provider.
Every conversation is a Relay task (a real provider session) in its own folder, listed in a sidebar: click one
(or `alt+↑/↓`) to switch. Each shows its folder's git branch, ahead/behind and changed files; `/git` (`ctrl+g`)
opens branches, changes with diffs, log and worktrees. `ctrl+n` starts a session in another folder (or in a new git
worktree), or resumes one started in a terminal. `/provider` picks provider and model, `/tasks` lists every task,
`/help` the rest. Answers stream in, tool steps show one line each, permission questions are answered in place,
`esc esc` stops a turn, and leaving (`ctrl+c` twice) keeps sessions running in Relay.

**From the terminal (Rust runtime).** `relay install` puts `%LOCALAPPDATA%\Relay\bin` on your user PATH, so in a
new terminal `relay` works from any folder. These commands talk to the running service (starting it if needed)
with the install's own key; add `--json` to any of them for the tool's raw JSON.

```
relay providers                       relay models [provider] [--refresh]
relay ask "question" [-p provider] [-m model] [-r route] [--here | --cwd dir]   # answer streams in
relay run "task" [-p ..] [--cwd dir] [--isolate] [-f]                          # background task (this folder)
relay tasks [--state running]         relay status|result|log|cancel <task>    # result --wait 600, log -f
relay continue <task> "next message"  # one more turn in the task's session; the reply streams in
relay sessions [-p claude] [--here]   # past sessions, including ones started in a terminal
relay resume <session> "message" [-p claude]   relay transcript <task> | <session> -p claude
```

A prompt can come from stdin too: `git diff | relay ask -p claude "review this"`.

## Tests

```
cargo test                              # fake-cli integration tests, no network
cargo test -- --ignored live_           # one real prompt per provider
$env:RELAY_LIVE_OLLAMA="http://127.0.0.1:11435"; cargo test -- --ignored live_ollama
cd node; npm ci; npm test               # the Node runtime's tests
cd conformance; npm ci; npm test        # black-box suite against target\debug\relay.exe
$env:RELAY_CMD="node $PWD\..\node\dist\relay.js"; npm test   # ... and against the Node runtime
```

CI ([`ci.yml`](.github/workflows/ci.yml)) runs all of them (but `live_`) on every push and pull request.

## Development

Relay has two runtimes: Rust in `src/` and TypeScript in `node/`. A change to behaviour goes into both, with a
test in the [conformance suite](conformance/) that shows it, in the same commit; the suite must pass against
both. Differences that are only about the platform (job objects vs `taskkill`, Credential Manager vs
`secrets.json`, how autostart starts the service) are listed at the top of the Node files that hold them.

## Code signing policy

Free code signing provided by [SignPath.io](https://about.signpath.io), certificate by
[SignPath Foundation](https://signpath.org).

Releases are built from this repository by GitHub Actions ([`release.yml`](.github/workflows/release.yml)) and
signed only after an approver approves each release.

- Committers and reviewers: [arafeh94](https://github.com/arafeh94)
- Approvers: [arafeh94](https://github.com/arafeh94)

## Privacy

This program will not transfer any information to other networked systems unless specifically requested by the
user or the person installing or operating it.

Relay listens only on this PC (`127.0.0.1`). It runs the agent CLIs and model servers you set up as providers,
and those send your prompts to the services they belong to (Anthropic, OpenAI, Google, Ollama and so on) under
those services' own terms. Relay itself sends nothing anywhere else.

## License

[MIT](LICENSE)

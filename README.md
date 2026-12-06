# Relay

One always-on local MCP server that lets any MCP client (Claude Code, IDE
plugins, Mochi, Lumen, scripts) use any LLM agent CLI on this PC through one
interface: ask, run agent tasks that read and modify files, resume, steer,
hand off between providers, schedule, and see usage. Providers are TOML files,
not code. Design: [`docs/superpowers/specs/2026-11-30-relay-design.md`](docs/superpowers/specs/2026-11-30-relay-design.md).

## Requirements

| What | Why | Install |
|---|---|---|
| Windows 10/11 x64 | Relay runs as a per-user Windows service-like process | — |
| Git | Clone this repository (private: needs GitHub read access, e.g. `gh auth login`) | `winget install Git.Git` |
| Rust 1.85 or newer (edition 2024) | Build Relay | `winget install Rustlang.Rustup`, then `rustup default stable` |
| MSVC C++ build tools | The Rust MSVC toolchain links with them | `winget install Microsoft.VisualStudio.2022.BuildTools --override "--quiet --wait --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"` (skip if Visual Studio with C++ is installed) |
| Node.js LTS | Most provider CLIs are npm packages | `winget install OpenJS.NodeJS.LTS` |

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

**Download:** take `relay-<version>-windows-x64.zip` from
[Releases](https://github.com/arafeh94/relay/releases), unzip it anywhere and run `.\relay.exe install`. Nothing
to build. Releases will be signed (see [Code signing policy](#code-signing-policy)); until they are, Windows Smart
App Control blocks them just like a build, see below.

**From source:**

```powershell
git clone https://github.com/arafeh94/relay.git
cd relay
cargo build --release
.\target\release\relay.exe install        # --no-autostart, --no-claude to skip parts
```

`install` creates `%LOCALAPPDATA%\Relay\` (config, starter providers,
`relay.db`), copies `relay.exe`/`relayw.exe` to `%LOCALAPPDATA%\Relay\bin`,
starts Relay at login (no window, restarted if it crashes), adds `relay` to
Claude Code (user scope) with its own key, installs the `relay-provider`
skill, and starts the service on `http://127.0.0.1:4791/mcp`. No admin rights needed.

**Check it works:**

```powershell
$relay = "$env:LOCALAPPDATA\Relay\bin\relay.exe"
& $relay --version                 # prints "relay 0.1.0" (or newer)
& $relay key list                  # lists client keys (the service is reachable)
& $relay test claude               # step-by-step check of one provider; repeat per provider you installed
```

A provider that fails `relay test` can be fixed with the `relay-provider` skill ("fix the Relay provider for X") or by editing its TOML in `%LOCALAPPDATA%\Relay\providers\`.

**Update:** download the newer release and run its `relay.exe install` (or, from source, pull, `cargo build --release`, then `relay.exe install`) again (it replaces the binaries and keeps your config, keys and database), or `relay restart --wait` if only config changed.

**Smart App Control:** if Windows says *"Part of this app has been blocked ... can't confirm who published
...dll"* while building, Windows 11's Smart App Control is on: it blocks files nobody signed, and building Rust
makes many. Turn it off in Windows Security > App & browser control > Smart App Control (on many Windows versions
it can't be turned back on without resetting Windows), or wait for signed releases. A coding agent installing
Relay should stop and tell the user instead of retrying.

**Uninstall:** `relay uninstall` (keeps `%LOCALAPPDATA%\Relay`), or `relay uninstall --purge` to delete it too.

## Installing with a coding agent

If you are an AI coding agent (Claude Code or similar) asked to install Relay, follow this order and verify each step before the next:

1. **Download the latest release** (no git, Rust or build tools needed), check it, unzip it and install:

   ```powershell
   $dir = Join-Path $env:TEMP "relay-install"; New-Item -ItemType Directory -Force $dir | Out-Null
   $rel = Invoke-RestMethod https://api.github.com/repos/arafeh94/relay/releases/latest
   foreach ($a in $rel.assets) { Invoke-WebRequest $a.browser_download_url -OutFile (Join-Path $dir $a.name) }
   $zip = Get-ChildItem $dir -Filter *.zip | Select-Object -First 1
   $want = ((Get-Content "$($zip.FullName).sha256") -split '\s+')[0]
   if ((Get-FileHash $zip.FullName -Algorithm SHA256).Hash -ne $want) { throw "checksum mismatch: stop" }
   Expand-Archive $zip.FullName (Join-Path $dir "relay") -Force
   & (Join-Path $dir "relay\relay.exe") install
   ```

   `install` copies Relay into `%LOCALAPPDATA%\Relay\bin`, so the download folder can be deleted afterwards. If
   Windows blocks `relay.exe` ("can't confirm who published"), that is Smart App Control: stop and tell the user (see
   "Smart App Control" above); do not retry or try to get around it.
2. **Only if the user asks for a build from source, or there is no release:** check `git --version` and
   `cargo --version` (must be 1.85+), install anything missing with the `winget` commands above (the MSVC build
   tools install is large: tell the user and ask first; a `link.exe` not found error means it is missing), then
   `git clone https://github.com/arafeh94/relay.git`, `cargo build --release` in the clone and
   `.\target\release\relay.exe install`. Do not continue on a build error; Smart App Control as in step 1.
3. **Check it works:** run the three checks in "Check it works". The service must answer before you go on. Node.js
   (`node --version`) is only needed for the provider CLIs that install through npm.
4. **Providers:** ask the user which ones they want (or use the CLIs already on PATH: check `Get-Command claude, opencode, ori, deepcode`). Install missing CLIs with the table above, let the user sign in interactively (`claude`, `opencode auth login`), then `relay test <name>` each one. Use the `relay-provider` skill for new or broken providers; do not hand-edit secrets into TOML files (use `relay secret set`).
5. **Client keys:** a project that calls Relay over HTTP needs its own key: `relay key add <project>`. The key is printed once: have the user run it in their own terminal, or put it straight into the app's own secret store. Never write keys to files in a repository or to logs.
6. **Report** which providers passed `relay test` and which are offline, and why.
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
| Sessions | `sessions`, `resume_session`, `transcript` |
| Scheduling | `schedule`, `schedules`, `unschedule` |

`GET /events` (SSE, same bearer key) streams task notices; `?task=<id>` adds that task's live text (see [Streaming](#streaming)).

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

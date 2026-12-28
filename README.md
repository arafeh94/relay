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
| Node.js | Optional: most provider CLIs are npm packages | `winget install OpenJS.NodeJS.LTS` |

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

[`install.ps1`](install.ps1) downloads the latest [release](https://github.com/arafeh94/relay/releases), checks its
SHA-256 and runs its `relay install`.

Options: `-Version v0.2.0` (a given release), `-NoAutostart`, `-NoClaude` (skip those parts of the install),
`-From <folder>` (install an unpacked build instead of downloading).

**What `install` does:** creates `%LOCALAPPDATA%\Relay\` (config, starter providers, `relay.db`), copies the program
into it (`bin\relay.exe` and `relayw.exe`), writes `bin\relay.cmd`, starts Relay
at login (no window, restarted if it crashes), adds `relay` to Claude Code (user scope, in the default config and
every `~/.claude-<name>` profile), installs the `relay-provider` skill, and starts the service on
`http://127.0.0.1:4791/mcp`.

**The command** is `%LOCALAPPDATA%\Relay\bin\relay.cmd`: use it in scripts, docs and client configs.

**Check it works:**

```powershell
$relay = "$env:LOCALAPPDATA\Relay\bin\relay.cmd"
& $relay --version                 # "relay 0.2.0 (rust)" (or newer)
& $relay key list                  # lists client keys (the service is reachable)
& $relay test claude               # step-by-step check of one provider; repeat per provider you installed
```

A provider that fails `relay test` can be fixed with the `relay-provider` skill ("fix the Relay provider for X") or by editing its TOML in `%LOCALAPPDATA%\Relay\providers\`.

**By hand:** take `relay-<version>-windows-x64.zip` and its `.sha256` from
[Releases](https://github.com/arafeh94/relay/releases), unzip it anywhere and run `.\relay.exe install`
(`--no-autostart`, `--no-claude` to skip parts).

**From source:**

```powershell
git clone https://github.com/arafeh94/relay.git
cd relay
cargo build --release
.\install.ps1 -From .\target\release
```

**Update:** run `install.ps1` again (or, from source, pull, build and run it with `-From` again). It replaces the
program, keeps your config, keys and database, and restarts Relay. `relay restart --wait` is enough if only config
changed.

**Smart App Control:** Windows 11's Smart App Control blocks programs nobody signed: `relay.exe` until releases are
signed, and the many files a Rust build makes (*"Part of this app has been blocked ... can't confirm who published
...dll"*). `install.ps1` stops when it is on, and warns when it is in evaluation mode (it doesn't block then, but
Windows may turn it on later). A coding agent installing Relay should stop and tell the user if Windows blocks
something, instead of retrying.

**Coming from the Node.js runtime** (removed after 0.3.0): run `install.ps1`. It replaces it and keeps config, keys,
providers and the database. Secrets move to Windows Credential Manager: store them again with `relay secret set` (the
installer lists the ones your providers use).

**As a Windows app:** `setup\build.ps1` builds `setup\out\RelaySetup.exe`, one file with `relay.exe` and `relayw.exe` in it
(`-From <folder>` takes the ones of a release). It runs `relay install` and adds a Start menu entry and an entry in the
list of installed apps, in `%LOCALAPPDATA%\Relay\app\`. Opened by a person it shows a window (install, update, remove). An update puts the new files in place at once and changes the
service over when no task or question runs. `/silent` shows no window; `logs\setup.log` says what it did. It and
`install.ps1` can be used on the same PC. Tests: `setup\test.py`.

**From another app:** `RelaySetup.exe /headless` (also with `/uninstall`) never shows a window or a question. It writes a line for each
step to stdout, `step <percent> <what>`, and ends with `done <version>` or `failed <why>`. Exit code: 0 done, 1 failed, 2 not
removed because a task runs. It needs no admin rights.

**Uninstall:** `relay.cmd uninstall` (keeps `%LOCALAPPDATA%\Relay`), or `relay.cmd uninstall --purge` to delete it too.

## Installing with a coding agent

If you are an AI coding agent (Claude Code or similar) asked to install Relay, follow this order and verify each step before the next:

1. **Install** with the installer:

   ```powershell
   irm https://raw.githubusercontent.com/arafeh94/relay/main/install.ps1 | iex
   ```

   It downloads the latest release, checks its SHA-256, and ends with
   `Installed relay <version> (rust).` and the command to use,
   `%LOCALAPPDATA%\Relay\bin\relay.cmd`. If it stops, report its message. If Windows blocks a file anyway (*"can't
   confirm who published"*, an App Control or Smart App Control notice): stop and tell the user; do not
   retry or try to get around it.
2. **Only if the user asks for a build from source:** check `git --version` and `cargo --version` (must be 1.85+);
   install anything missing with the `winget` commands above
   (the MSVC build tools install is large: tell the user and ask first; a `link.exe` not found error means it is
   missing), then clone and build as in "From source" and install with `install.ps1 -From`. Do not continue on a
   build error; Smart App Control as in step 1.
3. **Check it works:** run the three checks in "Check it works". The service must answer before you go on.
4. **Providers:** ask the user which ones they want (or use the CLIs already on PATH: check `Get-Command claude, opencode, ori, deepcode`). Install missing CLIs with the table above, let the user sign in interactively (`claude`, `opencode auth login`), then `relay.cmd test <name>` each one. Use the `relay-provider` skill for new or broken providers; do not hand-edit secrets into TOML files (use `relay.cmd secret set`).
5. **Client keys:** a project that calls Relay over HTTP needs its own key: `relay.cmd key add <project>`. The key is printed once: have the user run it in their own terminal, or put it straight into the app's own secret store. Never write keys to files in a repository or to logs.
6. **Report** which version was installed, which providers passed `relay test` and which are offline, and why.

## Connect a project or client

Relay only listens on this PC, and only while it runs (it starts at login;
`relay restart` restarts it). A client connects one of two ways:

| Way | How | Key |
|---|---|---|
| stdio | starts `%LOCALAPPDATA%\Relay\bin\relay.cmd stdio` | none needed: it reads `stdio.key`. All stdio clients show as `stdio` (`whoami`) |
| HTTP | `http://127.0.0.1:4791/mcp` with `Authorization: Bearer <key>` | its own: `relay mcp-config --name <n>` (prints the config) or `relay key add <n>` (`--answer-only`: see [Answer only](#answer-only)); `relay key list`, `relay key remove <n>` |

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

## Answer only

`ask` with `mode: "answer"` is for a prompt that holds text you don't trust, like a message somebody sent. The model gets
the prompt and writes text back; it has no tools, files, MCP servers, connectors, web, agents or skills, and doesn't see
your CLAUDE.md, memory, hooks or settings.

It runs only where the provider's file has an `[answer]` section: a whole command of its own, used in place of `run`, so
nothing added to `run` comes along. `providers` lists "answer" among the features of those that have it: `claude`,
`claude-ollama`, `codex` and plain Ollama models. Any other provider refuses with `no_answer_mode` before its CLI is
started, a route skips it, and nothing falls back to another mode. The CLI has to report, when it starts, that it has no
tool and no MCP server, as Claude Code does; if it doesn't, Relay stops it and gives no answer (`not_answer_only`). Codex
never says what it has: there the check below vouches for it, for each model, and Relay stops it as soon as it does
anything but answer.

Relay reads `attachments` itself and hands over text and pictures, so they work too. `cwd`, `session`, `btw`, `agents`,
`team`, `questions`, `isolate` and `job` are refused with this mode. The model can still be talked into a wrong or odd
answer: treat what it writes as text, never as a command.

Relay can't see in a run what the CLI itself adds to a prompt (a file named as `@path`, a CLAUDE.md), and an update could
change that. So Relay checks it: before the mode is first used, and again after the CLI, Relay or the provider's file
changed, it runs the `[answer]` command once in a folder of traps, against a stand-in for the Anthropic or OpenAI API on
this PC. That takes under a second and costs nothing. If tools or more than the prompt are sent, the mode is refused with
`answer_check_failed` and what was wrong; the other modes go on. `check` (variables) or `check_args` in `[answer]` says how
the CLI is pointed to that stand-in; a section of your own without them isn't checked.

Two things about Codex. It puts an `AGENTS.md` of its own folder (`~/.codex`) into every prompt, and a skill of yours into
one that names it, and no option stops that: while you have such a file or skill, or an administrator's Codex settings are
on this PC, the mode is refused and says which. And the check signs in with a made-up API key, not with your ChatGPT
account.

An answer has 120 seconds in all (`timeout_s` in `[answer]`), and it stops at once, with its CLI, when the caller cancels
or its connection is gone. When the CLI isn't signed in the error is of the kind `auth` ("not signed in (sign in with: ...)"), and
`providers` says so too from then on.

What a failed question says is told only to its caller: Relay keeps "error" or "limit", never the text. Only a usage limit
benches the provider, no other failure does. An answer that doesn't fit the `schema` is asked for once more, not twice.

**A key for it:** `relay key add <name> --answer-only`. It may call `ask` in this mode (its default) and nothing else: no
other tool or mode, no `/events` or `/admin`, and no attachment by `path`, which could name any file on this PC. It
attaches a picture as data: `{"data": "<base64>", "media_type": "image/png"}` (png, jpeg, gif or webp; at most 5, 5 MB
each and 10 MB together). Any key can send pictures so, in every mode of a plain `ask`.

## What a caller brings

Relay's own provider files know no app. An app that needs its own tools in a request sends them with it, in `ask`,
`run_task`, `resume_session` or `continue_task`:

```json
{
  "prompt": "...",
  "mcp_servers": {
    "mine":      {"url": "http://127.0.0.1:5000/mcp", "headers": {"Authorization": "Bearer <key>"},
                  "modes": ["ask", "auto", "allow"], "allow": true},
    "mine_read": {"url": "http://127.0.0.1:5000/mcp/read", "headers": {"Authorization": "Bearer <key>"},
                  "modes": ["readonly"], "allow": ["find", "get"]}
  },
  "tools": ["Read", "Grep"],
  "clean": true,
  "optional": ["mcp_servers"]
}
```

- `mcp_servers`: MCP servers for this run. When you send this, also an empty `{}`, there are no others: those that the
  provider's file brings in its `run`, and the user's own, stay out. Leave the field out and the file's own are there, by
  name in the result; so may be the user's, if the CLI loads them (Relay doesn't know those). `modes`: only when
  the run really has one of these modes (a provider's `max` can lower the one you asked for); left out: always. `allow`:
  its tools that run without asking, `true` for all of them; the others go by the mode, so in `readonly` they are refused.
  `deny`: its tools the model doesn't get. The model sees all of a server's tools in every request: bring small servers.
- `tools`: only these of the CLI's built-in tools, `[]` for none. It can only take tools away from what the mode has.
- `clean`: without the user's CLAUDE.md, memory, skills, hooks, plugins and settings. Default false. A sign-in that is in
  the user's `settings.json` is one of those settings.
- `optional`: which of the three you can do without. A provider that can't do one that isn't here is passed over in a
  route, and refuses when you name it: `no_mcp_servers`, `no_tools_limit` or `no_clean_run`. So is one whose file has MCP
  servers in `run` that it can't leave out.

The result says what the run had: `mcp_servers` (names), `tools` and `clean`. A Relay from before this ignores the fields
and has none of these keys in its result. `providers` lists "mcp_servers", "tools" and "clean" among the features of those
that can: `claude`, and the other two that run Claude Code, as the `[caller]` section of their files says. `codex` has
`mcp_servers` and `clean`, but not `tools`: it has no list of its tools to shorten. With `mcp_servers` it runs without your
`config.toml`, because only so your own servers stay out. It can't run `clean` while there is an `AGENTS.md` or a skill of
yours in its folder. In mode `allow` it asks for nothing, so there `allow` changes nothing.

Servers are reached over `https://`, or `http://` on this PC. One that is started by a command isn't taken: the command
would run as you in every mode, also in `readonly`. The headers go to the CLI in a file of the run, which is deleted when
the run ends, or in its environment, not on its command line. They are never written to relay.db, a log or a transcript. A task's next
turn has them again as long as Relay runs; after a restart, `continue_task` needs `mcp_servers` once more (a turn that was
running goes on with them). A schedule can't bring servers, nor can an agent; the tasks an agent starts keep its `tools`
and `clean`. Named agents (`team`) get the ask's servers, each for its own mode.

## The model for apps

Apps ask with the route `apps`. You choose who answers them, with any provider here:

```
relay apps                            # shows the model and a numbered list, and takes a number
relay apps claude:claude-haiku-5-5    # sets it, also without a terminal
```

`/apps` in the chat screen does the same. The list marks a model with `full key` when its provider has no mode `answer`
(see "Answer only"): an app can use it with a full key, in `readonly` or `auto`, while an ask in mode `answer`, and so
every ask with an answer-only key, gets `no_answer_mode`. What you choose is the chain of `[route.apps]` in `routes.toml`:
nothing else in that file changes, and the next question goes to the new model. `relay install` adds the route when it is
missing.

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
report may follow in a message of its own). `{"command": id, ...}` follows a shell command of the model's own once it
runs for a few seconds: `state` "running" with its `step` (the words of the step it is), `stop` and `log` (the file its
output goes to meanwhile, or null), then "done", "failed" or "stopped". A step that says what it's for has that first, then U+001F and what it runs:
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

`stop_agent` stops one agent, or one shell command, of a running `ask` by the id in its events (Rust runtime); the rest
and the answer go on, and the model hears that its command was stopped. It works for those whose start event has `stop`:
those of Claude Code and the CLIs that speak as it does.

### Named agents

`ask` with `team: [{name, role, about, provider?, model?, mode?}]` gives the asked model agents of its own choosing by
name: it leads them, and hands out parts with the `assign` tool, which waits for their reports. Each is a task on its own
provider and model (none given: the ask's), never with more rights than the ask's `mode`, and all of them end with the
ask. The provider of the ask needs `[agents] team` ("named_agents" in its features; the Claude starter has it); the
agents can run on any provider. Each can be stopped with `stop_agent`.

### Asks that outlive a restart

`ask` with `job: "<id of your own>"` runs as a task (`ask-<id>`, in the first event): a Relay restart, or losing the call,
doesn't end it. `follow` with that id goes on with it from its start, asking again with the same id does the same, and
`cancel` ends it. An agent's CLI reaches Relay through `relay stdio`, which waits while the service is away (up to 10
minutes); Codex and OpenCode connect by themselves and may give up sooner. (Rust runtime)

With `isolate: true` the named agents that edit each work in a copy of the folder, uncommitted work included, and Relay
merges what they changed, one at a time. What can't be merged stays in the agent's copy, and its report says so. With
`questions: true` an agent's permission questions come as events, to answer with `respond`; else they are refused.

Finished tasks go after `keep_days` (relay.toml, default 30; 0 keeps them), never one with changes not merged yet.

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
transcripts are read from that folder. The `login_hint` that `auth_status` shows signs in to that folder too. Tables merge with the base key by key;
other values replace the base's. `{home}` is the user's home folder.

Routes (`routes.toml`) are fallback chains: `provider[:model-glob]`.

### After an update

`relay install` also brings provider files up to date:

- One that is still as some earlier Relay shipped it becomes today's.
- In one you edited, only what is still Relay's changes. Your values, additions to `run` and comments stay, and the report
  names what you have differently from today's.
- One that starts its CLI in another way, or can't be read, is left alone, and the report says so. A file with `extends`
  isn't touched: it follows the file it builds on. Nor are `relay.toml` and `routes.toml`.

The file as it was stays next to it (`claude.toml.bak-<date>`).

Since this version `claude` runs with `--strict-mcp-config`: your own MCP servers and claude.ai connectors are no longer in
every request, where they cost tokens and could be used by whoever asks. To have one in all of them, add it to `run`:
`"--mcp-config", "C:/path/to/mine.json"`. In `readonly` it can run git commands that only read, and it no longer reads your
settings or gets CLAUDE.md by itself.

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

`%LOCALAPPDATA%\Relay\bin\relay.cmd`:

```
relay serve | stdio | install | uninstall [--purge] | restart [--wait|--force]
relay key add|list|remove <name>      relay key add <name> --answer-only
relay secret set <target>
relay test <provider>                 relay mcp-config
relay --version                       # "relay 0.2.0 (rust)"
```

**The chat screen.** Type `relay` alone in a folder: a chat like Claude Code's, on any provider.
Every chat is a Relay task (a real provider session) in its own folder. The open one is large; up to three others run
live beside it, those with a question first. `tab` goes through them: `enter` opens one large, `y` and `n` answer it.
`alt+y` and `alt+n` answer the question on screen without leaving the prompt. `←` on an empty prompt opens the history:
type to search, `↑/↓` to read, `→` to open, `tab` for the chats apps started, `ctrl+d` to delete. `ctrl+b` hides the
side; a narrow window hides it too and counts what waits on the last line.

`ctrl+n` starts a chat in another folder (or in a new git worktree), or continues one started in a terminal.
`/provider` picks AI and model; a chat that has started goes on with the new AI from a summary. `/git` (`ctrl+g`) opens
branches, changes with diffs, log and worktrees, `/apps` the model that answers apps, `/tasks` every task, `/help` the
shortcuts. Answers stream in, `esc esc` stops a turn, and leaving (`ctrl+c` twice) keeps chats running in Relay.

**From the terminal.** `relay install` puts `%LOCALAPPDATA%\Relay\bin` on your user PATH, so in a
new terminal `relay` works from any folder. These commands talk to the running service (starting it if needed)
with the install's own key; add `--json` to any of them for the tool's raw JSON.

```
relay providers                       relay models [provider] [--refresh]
relay apps [provider:model]           # the model that answers apps
relay ask "question" [-p provider] [-m model] [-r route] [--here | --cwd dir]   # answer streams in
relay run "task" [-p ..] [--cwd dir] [--isolate] [-f]                          # background task (this folder)
relay tasks [--state running]         relay status|result|log|cancel <task>    # result --wait 600, log -f
relay continue <task> "next message"  # one more turn in the task's session; the reply streams in
relay sessions [-p claude] [--here]   # past sessions, including ones started in a terminal
relay resume <session> "message" [-p claude]   relay transcript <task> | <session> -p claude
```

A prompt can come from stdin too: `git diff | relay ask -p claude "review this"`. Relay waits for that input to end. A script
that starts `relay` with an open input it never closes should pass `< /dev/null` (in PowerShell `$null | relay ...`): next to a
prompt in the arguments, input that is silent for 120 seconds is an error (`RELAY_INPUT_WAIT_S` changes the time).

## Tests

```
cargo test                              # fake-cli integration tests, no network
cargo test -- --ignored live_           # one real prompt per provider
$env:RELAY_LIVE_OLLAMA="http://127.0.0.1:11435"; cargo test -- --ignored live_ollama
cd conformance; npm ci; npm test        # black-box suite against target\debug\relay.exe
```

CI ([`ci.yml`](.github/workflows/ci.yml)) runs all of them (but `live_`) on every push and pull request.

## Development

A change to behaviour comes with a test: in `tests/`, and in the [conformance suite](conformance/) when it shows from
the outside.

Before changing a file in `starters/` that a release has shipped, copy it to `starters/shipped/<that release>/` and name it in
`src/refresh.rs`: `relay install` knows an unedited file of that release by it.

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

# Relay: a provider-agnostic LLM agent MCP server

Status: built (R1-R4), 2026-11-30

## 1. Intent

One always-on local service that lets any MCP client (Claude Code, IDE plugins,
Mochi, Lumen, scripts) use any LLM agent CLI on this PC (with cloud models, or models on any
Ollama-style server, local or remote) through one interface: ask questions, run agent tasks that
read and modify files, resume, steer, hand off between providers, and see usage.

Why: model lists and provider logic are hardcoded today (Mochi's `brain.json`,
Lumen's drivers). Free models rotate, quotas run out, and every app re-solves
the same problem. Relay solves it once.

### Goals
- Providers are **config, not code**: any CLI that runs headless can be added
  with one TOML file. No provider is supported natively. The only built-in
  code is generic: the `ollama-api` HTTP runner (for servers with no CLI on
  this PC; any Ollama-compatible endpoint) and a few named output parsers for
  formats TOML can't map. Both are referenced from config, never hardwired.
- Everything a CLI only exposes in a terminal (usage, resume, btw, sessions,
  auth status, slash commands) is reachable through MCP tools.
- Agent tasks can query and modify the PC, permission-controlled, with an
  auto mode.
- Fallback between providers when one fails or hits its limit.

### Non-goals (v1)
- Native API clients (HTTP to Anthropic/OpenAI/OpenRouter directly).
- Relay enforcing permissions itself by replacing CLI tools with its own `pc`
  tools ("option 2"). Planned later; v1 uses each CLI's own permission system.
- `compare` (fan-out to many providers), `update` (CLI self-update).
- Logging in to CLIs (interactive; Relay only reports status and the command).
- Mochi/Lumen integration (separate work in those repos).

### Anti-goals
- Throttling or capping the user's calls (the user rejected host-level caps).
- Storing secrets in provider files or logs.
- Silently escalating permissions beyond a provider's configured maximum.

## 2. Shape

- **Separate repo and service**: `C:\Users\Arafeh\relay`, Rust, one `relay.exe`.
- Runs as the user at login (Startup shortcut / scheduled task, no window), not
  a Windows SCM service: it needs the user's CLI sign-ins and files.
- **MCP over streamable HTTP** on `127.0.0.1:4791` (tasks outlive client
  connections). `relay stdio` = thin shim for clients that only spawn stdio
  servers; it forwards to the service (and starts it if not running).
- Library: `rmcp` (official Rust MCP SDK), `tokio`, `axum`, `rusqlite`, `toml`,
  `serde`, `windows` (Credential Manager, toasts).
- Auth: every client has a bearer key (`relay key add <name>`); Host header
  checked; listens on loopback, plus any `relay_url` address a provider sets
  (bound to that interface only, never `0.0.0.0`; Host check accepts it). The stdio shim reads its key from the
  data dir.

### Data dir `%LOCALAPPDATA%\Relay\`
```
relay.toml          port, defaults, notification settings
providers\*.toml    one file per provider
routes.toml         named fallback chains
relay.db            SQLite: tasks, sessions, usage, schedules, bench state
logs\relay.log      service log
tasks\<id>\         per-task stdout/stderr logs, attachments, schema files
worktrees\<id>\     isolated git worktrees
```

## 3. Provider files

Every section except the top block is optional; a tool whose section is
missing answers `not supported by <provider>`.

```toml
name    = "claude"
run     = ["claude", "-p", "--input-format", "stream-json", "--output-format", "stream-json",
           "--verbose", "--include-partial-messages"]
prompt  = "stdin-jsonl"         # arg | stdin | file ({prompt_file}) | stdin-jsonl
                                # stdin-jsonl: prompt sent as one JSON user message on stdin;
                                # stdin stays open (steer, images) and Relay closes it when
                                # the [output] `done` event arrives, so the process exits
cwd     = "{cwd}"
timeout_s   = 1800             # stops a run quiet this long; 4x it in all, however busy
concurrency = 4                 # per-provider queue; 1 = one at a time
path_map  = { "C:\\" = "/mnt/c/" }   # optional prefix rewrite for every path placeholder
relay_url = "http://172.x.x.1:4791"   # optional: address the CLI uses to call back into Relay
                                # (Relay also listens there when set)
env = { SOME_KEY = "cred:relay/some-key" }   # cred: = Windows Credential Manager

[model]       args = ["--model", "{model}"]
              default = "claude-sonnet-5-5"
[models]      run = []          # discovery command, or
              static = ["claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5"]
              parse = "lines"   # lines | json:<path> | regex:<re>
              free = ":free$|-free$"   # optional: marks free models
              refresh_h = 6

[output]      format = "jsonl"  # text | json | jsonl
              done   = "type=result"        # event that ends a turn
              text   = "result"             # field holding the final answer
              stream = "event.delta.text"   # field(s) for live log text
              session = "session_id"        # session id for resume
              tokens_in = ["usage.input_tokens", "usage.cache_read_input_tokens",
                           "usage.cache_creation_input_tokens"]   # list = summed
              tokens_out = "usage.output_tokens"
              context = ["message.usage.input_tokens", "message.usage.cache_read_input_tokens",
                         "message.usage.cache_creation_input_tokens"]
                                            # current context size: summed, latest event wins
                                            # (turn totals in tokens_in overcount it)
              error = "is_error"
              tool = "message.content[].type=tool_use"   # marks a tool action (fallback cut-off);
                                            # if undeclared: no fallback once any output arrived

[permissions] max = "auto"      # ceiling for this provider: ask|auto|allow
              ask   = ["--permission-mode", "default"]
              auto  = ["--permission-mode", "auto"]
              allow = ["--permission-mode", "bypassPermissions"]
              readonly = ["--tools", "Read,Grep,Glob"]   # write tools removed, not plan mode
                                                         # (plan mode makes it plan, not answer)
[needs_input] mode = "permission-prompt-tool"   # Relay answers via its own MCP tool
              args = ["--permission-prompt-tool", "mcp__relay__approve", "--mcp-config", "{relay_mcp_config}"]

[resume]      args = ["--resume", "{session}"]
[continue]    args = ["--continue"]
[btw]         args = ["--resume", "{session}", "--fork-session"]
[steer]       mode = "stdin-jsonl"  # stdin-jsonl (needs prompt = "stdin-jsonl") | queue
[slash]       mode = "prompt"   # send "/compact" as the prompt of a resumed run
[attach]      images = "stdin-jsonl"      # or args = ["-f", "{path}"]
              files  = "inline"           # inline text | args
[schema]      args = ["--json-schema", "{schema_file}"]   # else validate + retry
              result = "structured_output"
[usage]       run = []          # e.g. ["opencode","stats","--json"]
              parse = "json"
[auth]        run = ["claude", "auth", "status"]
              ok  = "json:loggedIn=true"   # a matcher, see below
              login_hint = "claude auth login"
[limits]      patterns = ["usage limit", "rate.?limit", "\\b402\\b", "free-limit"]
              reset = "resets? (?:at|in) (.+)"   # optional, parsed into a time
[sessions]    source = "files"  # files | command
              glob = "~/.claude/projects/*/*.jsonl"
              id = "filename"   # or a json field
              cwd = "cwd"       # json field in the first line
[transcript]  source = "files"  # same file, parsed as messages
[extras]      run = ["claude", "mcp", "list"]
[context]     window = 200000   # per model override: window_<model> = ...
              compact = "/compact"
```

Placeholders: `{prompt} {prompt_file} {model} {cwd} {session} {path}
{schema_file} {relay_mcp_config} {task}`.

**Field paths** (all `[output]` fields, `json:` parsers): `a.b` is a nested
field, `[]` means any element of an array (`message.content[].type`), and
`path=value` matches an event where that field equals the value. Matching is
done on every JSONL event, at any nesting the path names.

**Auth check, same for every provider.** `[auth] ok` is one of:
- `exit0`: exit code 0 means signed in (the default when `ok` is omitted);
- `regex:<re>`: case-insensitive regex on stdout + stderr;
- `json:<path>=<value>`: output parsed as JSON, field path compared;
- `env:<NAME>`: no command needed; signed in when the provider's `env` value
  for `NAME` resolves (e.g. its `cred:` secret exists). For API-key providers.

`run` may be omitted only with `env:`. A provider with no `[auth]` section
(e.g. `ollama-api`) reports `auth: not applicable`. Each starter's `[auth]`
is checked against its CLI during the build (phase gate, section 10).

### Starter files shipped
| Provider | Run | Notes |
|---|---|---|
| `claude` | `claude -p --output-format stream-json` | full feature set (resume, btw, steer, schema, needs_input, sessions from files) |
| `opencode` | `opencode run -m {model} --format json` | models via `opencode models`, usage via `opencode stats --json`, `concurrency = 1`, `[cancel]` interrupts its background server |
| `ori` | `ori claude --model {model} -- -p …` (Windows `ori.exe`) | Claude Code harness on OpenRouter; models from OpenRouter catalog (`:free` first); usage via `ori operations usage --json` |
| `deepcode` | `deepcode -x -p {prompt}` | continue via `deepcode -l`; models from `~/.deepcode/settings.json` |
| `ollama` (template) | built-in runner `ollama-api` (HTTP, no CLI) against `{endpoint}` | plain answers for `ask`; models from `{endpoint}/api/tags` |
| `claude-ollama` (template) | `claude -p …` with `ANTHROPIC_BASE_URL={endpoint}` | Claude Code agent on this PC, model from Ollama (needs an Ollama version with the Anthropic API) |
| `opencode-ollama` (template) | `opencode run` with an Ollama provider pointed at `{endpoint}` | OpenCode agent on this PC, model from Ollama |

Exact flags for each starter are verified against the installed CLI during the
build (each CLI's `--help`); see the phase gate in section 10.

**Endpoints are per provider, never fixed.** Any provider file may set
`endpoint = "http://127.0.0.1:11435"` (used as `{endpoint}` in `run`,
`env`, `[models]` and `[check]`), so several providers can each use their
own server: local Ollama on this PC, or remote ones behind tunnels, e.g. `ollama-laptop` on 11434 and `ollama-gpu` on
11435, `claude-ollama-gpu` on 11435. The Ollama entries ship as **templates**
with no endpoint: they don't load as providers until one is set, and the
`relay-provider` skill asks for the address (and a name) each time one is
added. The same works for any HTTP-backed provider, not only Ollama.
### Running commands
- **Windows npm shims** (`claude.ps1`, `opencode.ps1`, `deepcode.ps1`): never go
  through `cmd.exe`/PowerShell (they mangle quoting). Relay resolves the shim to
  `node <package entry js>` (learned in Lumen's Codex driver) or the real
  `.exe`, and spawns directly with an argument vector.
- **No special transports** (user's decision): `run` is whatever command the
  user gives. Running a CLI inside WSL, a container or anything else is just
  part of that command (e.g. `["wsl", "-e", "bash", "-lc", "cd "$(wslpath '{cwd}')" && ori …"]`);
  Relay treats it like any other command. The `relay-provider` skill asks for the full
  command.
- `[cancel] run = [...]` (optional) runs after the process-tree kill, for
  CLIs whose work outlives the client (OpenCode's server, processes inside
  WSL). Placeholders: `{session} {task} {pid}`.
- **Remote models, local agents** (user's decision): there is no SSH
  transport for CLIs. Agents always run on this PC so their tools act here;
  only the model may be remote. Relay does **not** start or manage tunnels or
  model servers: the user runs them (Ollama on this PC, or elsewhere behind a
  tunnel they open). To Relay an endpoint is just a URL; how it's reached is
  not its concern.
- **Unreachable providers fail loudly** (user's decision). A provider may
  declare `[check]` (`url = "{endpoint}/api/version"` or
  `run = [...]`), run before every call with a short timeout; spawn failures
  (binary missing) and connection refused count too.
  - Direct call to that provider: immediate error
    `provider_unreachable: <name>: <reason>` (e.g. "nothing listening on
    127.0.0.1:11435 - is the server running?"), no retries, no waiting.
  - In a route: skipped, the reason listed in `skipped`; if every hop fails,
    the error lists each provider's reason.
  - `providers` shows it as unreachable with the last reason.
  - Unreachable is not benched (it's checked fresh each call), unlike model
    failures and limits.
- Process tree is in a Windows Job Object so cancel kills everything.
- `PWD` is forced to the real cwd (OpenCode trusts an inherited `PWD`).

## 4. Routes and fallback

```toml
# routes.toml
[route.quick]   chain = ["opencode:opencode/*-free", "ori:*:free", "claude:claude-haiku-5-5"]
[route.code]    chain = ["claude:claude-opus-5-5", "claude:claude-sonnet-5-5", "deepcode"]
[route.cheap]   chain = ["opencode-ollama", "opencode", "deepcode"]
```
- A chain entry is `provider[:model-glob]`; globs expand against the
  discovered model list (so new free models join automatically; models that
  vanish drop out).
- Any call takes `provider` + `model`, or `route`.
- **Fallback** happens on: spawn failure, auth failure, limit hit, timeout, or
  error output, **before the first tool action** of a task. After that the
  task fails with a reason and offers `handoff`.
- **Bench**: a failing provider/model is skipped for 10 min, doubling to 6 h;
  a limit hit with a parsed reset time benches until that time. Bench state
  persists in `relay.db`. `providers` shows it; `unbench` clears it.
  A direct call that names a benched provider/model runs anyway (the caller
  chose it); the result notes it was benched.

## 5. Permissions (v1: the CLI's own system)

- Each call has `mode`: `readonly | ask | auto | allow`.
- **Default (no `mode` given)**: the provider's `auto` flag if it has one,
  else its `allow` flag (up to its `max`). A provider with no permission
  system at all (no `[permissions]` section, e.g. `ollama-api`) just runs.
  This applies to `ask` too.
- An explicitly requested mode: effective mode = min(requested, provider
  `permissions.max`). If the provider has no flag for it, Relay picks the next
  **stricter** one it has; never a looser one.
- `readonly` (only when explicitly requested) with no readonly flag (nothing stricter exists): a direct call
  errors `no_readonly_mode: <provider>`; in a route the provider is skipped
  with that reason. Never run looser. (OpenCode's read-only agent is checked
  during the build and mapped if it exists.)
- **needs_input**: when a provider declares a hook (Claude
  `--permission-prompt-tool`), the CLI asks Relay; Relay puts the task in
  state `needs_input` with the question, sends a completion-style notice, and
  waits for `respond`. Unanswered after `needs_input_timeout_s` (default 600)
  → deny. Providers without a hook can't ask; their mode flags decide.
- **OpenCode and DeepCode** (user's decision): `max = "allow"`, and their
  `auto` maps to their full-access flags (they have no real auto mode, and a
  stricter fallback would leave headless runs unable to edit files). Their
  `readonly` and `ask` still map to stricter flags where the CLI has them.
- Every task records the effective mode and every `needs_input` decision in
  `relay.db` (audit).

## 6. MCP tools

### Providers and models
| Tool | Args | Returns |
|---|---|---|
| `providers` | — | each provider: reachable, auth status, version, bench state, queue length, supported features |
| `models` | `provider?`, `refresh?` | discovered models with `free` flag and source |
| `auth_status` | `provider?` | signed in or not; the login command to run if not |
| `usage` | `provider?`, `days?` | provider's own usage report (normalized `{plan, bars, rows, note}`) + Relay's per-call log (calls, duration, tokens) |
| `provider_test` | `provider` | step-by-step check: binary found, auth, one tiny prompt, output parsed (text, session, tokens) |
| `provider_save` | `name`, `toml` | validates the file's format and saves it (does not run anything) |
| `cli_extras` | `provider` | the CLI's own skills / MCP servers / agents (its `[extras]` command) |
| `unbench` | `provider`, `model?` | clears the bench |

### One-shot
| Tool | Args | Returns |
|---|---|---|
| `ask` | `prompt`, `provider?/model?/route?`, `cwd?`, `mode?` (+ `attachments?`, `schema?` from R3) | answer text (or validated JSON), model used, providers skipped and why. Runs in the default mode (section 5) unless `mode` is given. |

### Tasks
| Tool | Args | Returns |
|---|---|---|
| `run_task` | `prompt`, `cwd`, `provider?/model?/route?`, `mode?`, `isolate?`, `attachments?`, `schema?`, `auto_compact?`, `notify?` | `task_id` immediately |
| `task_status` | `task_id` | state (`queued/running/needs_input/done/failed/cancelled`), provider, model, elapsed, context meter, pending question |
| `task_result` | `task_id`, `wait_s?` | final answer / JSON, tokens, files changed summary (waits up to `wait_s`) |
| `task_log` | `task_id`, `since?` | live output lines since a cursor |
| `task_changes` | `task_id`, `diff?` | files added/modified/deleted (git snapshot before vs after), optional diff |
| `tasks` | `state?`, `limit?` | recent tasks |
| `cancel` | `task_id` | kills the whole process tree then runs the provider's `[cancel]` command if declared |
| `continue_task` | `task_id`, `prompt` | new turn in the same session (`[resume]`) → same `task_id`, new turn |
| `steer` | `task_id`, `message` | injects into the running turn (`stdin-jsonl`) or queues for the next turn |
| `btw` | `task_id`, `question` | side answer from a forked session; without `[btw]`, a fresh `ask` given the task's output |
| `slash` | `task_id`, `command` | runs a slash command (`/compact`, `/clear`…) in the task's session where supported |
| `respond` | `task_id`, `answer` (`allow/deny/allow_session/text`) | answers a `needs_input` question |
| `approve` | what the CLI sends (tool name, tool input) | called **by a task's CLI**, not by clients: it is the `[needs_input]` hook (`mcp__relay__approve`). Puts the task in `needs_input`, waits for `respond` (or the timeout → deny), and returns allow/deny in the shape the CLI expects. `allow_session` answers are remembered for the rest of the task. |
| `handoff` | `task_id`, `to: provider/model/route`, `prompt?` | new task on another provider: Relay writes a summary of the old transcript (via route `quick`) + `task_changes`, same cwd/worktree |
| `task_merge` | `task_id` | merges an isolated task's worktree branch into the original branch (fails on conflict, never forces) |
| `task_discard` | `task_id` | removes an isolated task's worktree and branch |

### Sessions
| Tool | Args | Returns |
|---|---|---|
| `sessions` | `provider`, `cwd?`, `limit?` | past sessions incl. ones started in a terminal: id, cwd, first prompt, last activity |
| `resume_session` | `provider`, `session`, `prompt`, `cwd?`, `mode?` | adopts an external session as a Relay task → `task_id` |
| `transcript` | `task_id` or `provider`+`session`, `format?` (`text/md/json`) | the conversation |

### Scheduling
| Tool | Args | Returns |
|---|---|---|
| `schedule` | everything `run_task` takes + `at` (time) or `cron` | `schedule_id` |
| `schedules` | — | schedules with next/last run and last task id |
| `unschedule` | `schedule_id` | — |

Schedules persist in `relay.db`; a run missed while the PC was off runs once at
startup (not once per missed slot).

## 7. Feature mechanics

- **Worktree isolation** (`isolate: true`): `cwd` must be in a git repo.
  `git worktree add %LOCALAPPDATA%\Relay\worktrees\<id> -b relay/<id>` off the
  current HEAD; the task runs there. Result lists the branch; `task_merge` /
  `task_discard` finish it. Non-git cwd → error, not a silent fallback.
- **task_changes**: before the task, Relay records `git stash create`-style
  snapshot (or, outside git, a file list with mtimes/sizes under cwd, capped);
  after, it compares. Works for every provider.
- **Queues**: per-provider FIFO with `concurrency`; `task_status` shows the
  position. No global cap.
- **Completion notice**: on `done/failed/needs_input`: Windows toast (click
  opens the task log), an MCP notification to connected clients, and an
  event on `GET /events` (SSE) for apps like Mochi. `notify: false` silences
  the toast for that task.
- **Context meter**: current context / model window, from the provider's
  `[output] context` fields (latest value; falls back to `tokens_in`). `auto_compact: true` sends the provider's `compact` slash command
  between turns above 80 %.
- **Attachments**: images and files by path. Per provider: CLI args, stdin
  JSON blocks, or inlined text for text files. Images with no support → error
  naming the provider, or skip that provider in a route.
- **Structured output**: `schema` (JSON Schema). Native flag if declared;
  otherwise the schema is appended to the prompt, the answer is validated, and
  Relay retries up to 2 times with the validation error, then fails.
- **Steering**: `stdin-jsonl` providers keep stdin open and receive user
  messages mid-turn (stdin is closed when the `done` event arrives); `queue` providers get them as the next `continue_task`.
- **Secrets**: `cred:<target>` values resolved from Windows Credential Manager
  at spawn time (`relay secret set <target>` stores one). Never written to
  logs; env values are redacted in `task_log` and errors.

## 8. CLI of relay.exe
```
relay serve            run the service (what autostart runs)
relay stdio            stdio MCP shim
relay install          autostart at login + default data dir + starter providers
relay uninstall        remove autostart (keeps data unless --purge)
relay key add <name>   create a client key (printed once)
relay secret set <t>   store a secret in Credential Manager
relay test <provider>  same as the provider_test tool
relay mcp-config       print the JSON snippet to add Relay to Claude Code etc.
```

## 9. Build phases (one PR each, branch `claude/<phase>`)

1. **R1 Core**: service + HTTP MCP + stdio shim, keys, config loading,
   provider files, spawning (npm-shim resolution, Job Objects, `[check]`,
   `path_map`), `providers`, `models`, `auth_status`, `ask`, routes,
   fallback, bench + `unbench`, limit detection, secrets, `provider_test`,
   `provider_save`, starter providers, `install`.
2. **R2 Tasks**: `run_task`, status/result/log/tasks/cancel, queues,
   permission modes, `task_changes`, worktree isolation + merge/discard,
   completion notices + `/events`, `continue_task`, `respond`/needs_input,
   `approve`, per-task keys + `{relay_mcp_config}`, the `relay_url`
   listener, child tasks (lineage, cancel cascade, slot sharing,
   `would_deadlock`).
3. **R3 Sessions & control**: `sessions`, `resume_session`, `transcript`,
   `btw`, `steer`, `slash`, `handoff`, context meter + auto-compact,
   attachments, structured output, `usage`.
4. **R4 Extras**: scheduling, `cli_extras`, the `relay-provider` skill.

### The `relay-provider` skill
Shipped in the repo (`skills/relay-provider/SKILL.md`) and installed for
Claude Code by `relay install`. The calling agent, not Relay, does the work:
ask the user for the full command (WSL, containers, env included), read the
CLI's `--help`, draft the TOML (model flag, output parsing, resume, sessions,
`path_map`, `relay_url`, `[cancel]`, `[check]` as needed), show it, apply
the user's changes, `provider_save`, then `provider_test`. It reports success
only when `provider_test` passes. Relay never calls a model to add a provider.

### Testing
- A `fake-cli` test binary in the repo, scripted by env/args to emit text,
  JSONL, sessions, limit errors, permission questions, slow output, and file
  edits: every tool is integration-tested against it (no network, no quota).
- Live smoke tests per real provider are `#[ignore]` and run manually
  (`cargo test -- --ignored live_`), each one prompt.
- Each phase ends with the phase gate in section 10.

## 10. Calls made by Claude (user may override)
- Rust, `rmcp`, port 4791, data dir `%LOCALAPPDATA%\Relay`, name "Relay".
- Default `mode` is the provider's `auto`, else `allow` (section 5); providers' `max` defaults to `auto` (not `allow`).
- Fallback only before a task's first tool action.
- Handoff summaries use route `quick`.
- Auto-compact threshold 80 %; needs_input timeout 600 s → deny.
- Missed schedule runs execute once at startup.
- Outside git, `task_changes` uses a file-list snapshot; isolation requires git.
- Repo starts local; GitHub remote created only when the user asks.

### Settled after the builder check (Claude's calls)
- **Child-agent access** (user's decision): `{relay_mcp_config}` gives the
  task's CLI a per-task key with full tool access: it can `ask`, start its own
  tasks on any provider and mode (up to each provider's `max`), and answer its
  own prompts. Relay records lineage (`parent_task`), shows it in `tasks`,
  and `cancel` on a parent cancels its children. No depth or count cap.
  A child's mode is **not** capped at its parent's (only by its provider's
  `max`), and a task may answer `needs_input` for itself and its subtree.
  This is deliberate; the audit log records which task answered what.
- **Child tasks and queues**: a child on the same provider as an ancestor that
  holds a slot runs in that ancestor's slot instead of queuing (no
  parent-waits-on-queued-child deadlock). If a CLI can't run two processes at
  once (checked for OpenCode during the build), the child is refused at once
  with `would_deadlock`, not queued.
- **Scopes**: client keys get every tool. Per-task keys also get every tool
  (see above) and are the only keys accepted on a `relay_url` address.
- **Parsers**: simple outputs use the TOML field mappings; complex formats use
  small built-in named parsers referenced from config
  (`transcript = "claude-jsonl"`, `sessions = "opencode-cli"`,
  `usage = "opencode-stats"` ...). Adding a provider still needs no code when
  its formats are simple or match an existing parser.
- **Tasks and turns**: `tasks` rows + `turns` rows. `task_result`,
  `task_changes` and tokens default to the latest turn, with `all: true` for
  the whole task. `continue_task` works on `done`, `failed` and `cancelled`
  tasks that have a session id; it queues again; it stays pinned to the
  provider/model that actually ran (after fallback), since sessions don't
  move between providers (that's `handoff`).
- **Phase gate** (this replaces any other wording): `fake-cli` tests must pass; `provider_test` must pass for
  `claude`. Any other provider that can't run (no quota, Ollama server off, not
  signed in) is recorded as skipped with the reason, not a blocker.

### Settled during the build (Claude's calls)
- **Failures**: spawn failures and auth failures are treated like unreachable
  (checked fresh, never benched); limit, timeout and error output are benched.
  Limit, auth, unreachable and config failures may fall back even for a
  provider without a `tool` marker (the model never ran).
- **Processes**: children start with no console window; the Job Object is
  terminated on cancel/timeout only, so background services a CLI starts
  (OpenCode's) survive a normal exit. Placeholders inside shell strings use
  `{name:sh}` quoting. `prompt = "arg"` over 24,000 chars fails with a clear
  error (Windows command-line limit).
- **Service**: autostart is `relayw.exe` (no window) from the HKCU Run key; it
  restarts a crashed `relay serve`. Tasks active when the service stopped are
  marked failed at startup (continue_task resumes them). `install` copies the
  binaries to `%LOCALAPPDATA%\Relay\bin`.
- **Caches**: `[check]` results 5 s, auth status 60 s, models per `refresh_h`.
- **`ask`** without `cwd` runs in an empty `scratch` folder.
- **Provider file additions**: `[output] done / model / error_text / context /
  text_last`, `{schema_json}`, `parallel` (false = can't run twice),
  `description`, `version`. Built-in parsers: `claude-jsonl` (reads
  `CLAUDE_CONFIG_DIR`, finds `cwd` on any early line), `opencode-cli`,
  `deepcode-jsonl`, `opencode-stats`.
- **Starters as verified**: `claude` readonly = `--tools Read,Grep,Glob`;
  `opencode` readonly = `--agent plan` (and `ask` falls to it);
  `opencode-ollama` runs `--standalone` (the shared service ignores per-run
  config); Ori 0.17.5 has no usage command, so `ori` has no `[usage]`.
- **Structured output for tasks**: invalid answers are retried as turns in the
  same session (kind `schema_retry`), then the task fails `schema_invalid`.
- **Notices**: toasts use PowerShell's registered app id (no shortcut needed);
  clicking opens the task log. MCP clients get results by `task_result wait_s`;
  push is SSE `/events` + toast.
- **Extra tools**: `task_decisions` (the audit log), `whoami`.
- **Session ids printed as text or only on disk**: `[output] session_regex`
  (stdout/stderr) and `session_file` (newest session file the run wrote;
  `{cwd_name}` placeholder). `continue_task` uses `[continue]` when no session
  id is known. DeepCode resumes with `-r <id>` and forks for btw with `-f`.
- **Tasks survive a Relay restart**: each task turn runs under a detached
  `relay agent-host <dir>` process that owns the CLI and its pipes and talks
  to Relay through files (stdout/stderr logs, steer.jsonl, cancel and
  close-stdin flags, exit.json). At startup Relay reattaches to hosts still
  running (or finished meanwhile), parses their output again without logging
  it twice, and finishes the turn; turns still waiting in a queue start again.
  The session id is saved the moment the CLI reports it. `relay restart`
  refuses while tasks run (`--wait`, `--force`). One-shot calls (`ask`, `btw`)
  and the built-in `ollama-api` runner still run inside the service.
- **Lowered modes are visible**: when `max` lowers a requested mode, the task
  log says so and `task_status` shows `mode_requested` next to `mode`.
  `claude-ollama` allows `allow` (max = allow) and asks through Relay in
  `auto` (acceptEdits + needs_input), since Claude Code's own auto mode needs
  an Anthropic model.
- **`ori` on this PC** is Ori Code inside WSL Ubuntu (`ori code ... prompt`):
  WSL's `ori claude` can't run because WSL only sees the Windows `claude`,
  which can't run ori's Linux key helper. Ori Code runs its tools on its own
  (no permission flags); commands it backgrounds live in its exec-server and
  outlive a cancel.

## 11. Left to the builder
- Exact flags per starter CLI (verify against `--help`; Lumen's drivers in
  `C:\Users\Arafeh\Lumen\helper\backends\` are the reference).
- SQLite schema, log rotation, toast library choice.

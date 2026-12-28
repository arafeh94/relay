---
name: relay-provider
description: Add, fix or copy a Relay provider (a TOML file that lets Relay run an LLM agent CLI or an Ollama-style server). Use when the user wants Relay to use a new CLI, model server, tunnel or WSL command, or when provider_test fails.
---

# Adding a Relay provider

Relay runs any headless agent CLI (or an Ollama-compatible HTTP server) from a
TOML file in `%LOCALAPPDATA%\Relay\providers\<name>.toml`. **You** do the work;
Relay never calls a model to write a provider. Finish only when
`provider_test` passes.

## Steps

1. **Ask the user for the full command** exactly as they'd run it headless,
   including any wrapper: WSL (`wsl -e bash -lc "..."`), a container, env vars,
   a tunnel they run themselves. For a model server, ask for its **address**
   (e.g. `http://127.0.0.1:11435` behind an SSH tunnel) and a **name** for the
   provider (e.g. `ollama-gpu`). Relay never starts tunnels or servers.
2. **Read the CLI's help** (`<cli> --help`, `<cli> run --help` ...) and, if
   possible, run one tiny prompt yourself to see the output format.
3. **Draft the TOML** (reference below). Start from a shipped one when it fits:
   - Claude-Code-like stream-json CLIs → copy `claude.toml` (or `qwen.toml` when the prompt goes in as an argument)
   - Codex-like JSONL events (`codex exec --json`) → copy `codex.toml`
   - Antigravity-like NDJSON with an answer event plus text deltas → copy `antigravity.toml`
   - OpenCode-like JSON events → copy `opencode.toml`
   - plain text output → copy `deepcode.toml`
   - Ollama server → copy `providers\templates\ollama.toml` (chat only),
     `claude-ollama.toml` (Claude Code agent with an Ollama model) or
     `opencode-ollama.toml`, set `name` and `endpoint`.
4. **Show the draft to the user**, apply their changes.
5. `provider_save` with the name and the TOML (it validates; fix and retry on errors).
6. `provider_test` with the name. Read each step; fix the file and repeat until
   `pass` is true. Then say it works, and how to use it (`ask` with
   `provider = "<name>"`, or add it to a route in `routes.toml`).

## TOML reference (only `name` and `run` are required)

```toml
name    = "my-cli"
run     = ["my-cli", "--print", "{args}", "{prompt}"]   # {args} = where mode/resume/model args go (else appended)
prompt  = "arg"            # arg | stdin | file ({prompt_file}) | stdin-jsonl (Claude stream-json)
timeout_s   = 1800
concurrency = 1            # per-provider queue
parallel    = true         # false: two processes can't run at once (child tasks get would_deadlock)
endpoint    = "http://127.0.0.1:11434"   # usable as {endpoint} in run/env/[models]/[check]
path_map    = { "C:\\" = "/mnt/c/" }    # rewrites {cwd} {prompt_file} {path} ... for WSL
relay_url   = "http://172.x.x.1:4791"   # address the CLI uses to call Relay back (WSL)
env = { API_KEY = "cred:relay/my-key" } # cred: = Windows Credential Manager (relay secret set relay/my-key)
version = ["my-cli", "--version"]

[model]       args = ["--model", "{model}"]
              default = "some-model"
[models]      run = ["my-cli", "models"]      # or static = [...], or url = "{endpoint}/api/tags"
              parse = "lines"                 # lines | json:<path> | regex:<re>
              where = "supported_parameters[]=tools"   # filter items for json:
              free = ":free$"                 # marks free models (routes list them first)
              exclude = "embed"
[output]      format = "jsonl"                # text | json | jsonl
              text = "type=result:result"     # answer field(s); text_last = true keeps only the last
              stream = "event.delta.text"     # live log text
              session = "session_id"
              session_regex = "session (ses_\w+)"   # for CLIs that only print it as text (stdout or stderr)
              session_file = "~/.my-cli/sessions/*{cwd_name}*/*.jsonl"   # or: newest session file the run wrote (stem = id)
              tokens_in = ["usage.input_tokens", "usage.cache_read_input_tokens"]   # list = summed
              tokens_out = "usage.output_tokens"
              context = ["type=assistant:message.usage.input_tokens"]   # current context (latest wins)
              error = "is_error"
              error_text = "type=result:result"
              tool = "message.content[].type=tool_use"   # marks a tool action: no fallback after it
              done = "type=result"            # stdin-jsonl: Relay closes stdin on this event
[permissions] max = "auto"                    # ceiling: ask | auto | allow
              readonly = [...]  ask = [...]  auto = [...]  allow = [...]
[answer]      run = [...]                     # whole command for ask's mode "answer": no tools, MCP servers, files or
              env = { ... }                   # user instructions. Leave out unless the CLI can really do that (check it)
              check = { MY_API = "{check_url}" }   # or check_args = [...]: points it to Relay's stand-in for its API
              # Only for a CLI that doesn't report its tools (see codex.toml): events, catalog, adds, images
[needs_input] mode = "permission-prompt-tool"
              args = ["--permission-prompt-tool", "mcp__relay__approve", "--mcp-config", "{relay_mcp_config}"]
[resume]      args = ["--resume", "{session}"]
[continue]    args = ["--continue"]           # used by continue_task when no session id is known
[btw]         args = ["--resume", "{session}", "--fork-session"]
[steer]       mode = "stdin-jsonl"            # or "queue"
[slash]       mode = "prompt"
[attach]      images = "stdin-jsonl"          # or "args" with image_args = ["-f", "{path}"]
              files = "inline"                # or "args" with file_args
[schema]      args = ["--json-schema", "{schema_json}"]
              result = "type=result:structured_output"
[agents]      args = ["--max-agents", "{agents}"]   # an `ask` with agents = N: the CLI's own agents on, N at once
              readonly = [...]                # added too in readonly mode
              env = { MY_CLI_MAX_AGENTS = "{agents}" }
              off = ["--no-agents"]           # agents = 0
              team = ["--mcp", "{relay_mcp_config}"]   # an `ask` with a named team: lets the CLI call Relay's `assign`
[team]        args = ["--mcp", "{relay_mcp_config}"]   # Relay's tools for a task's agent, to message the others of its
              env = { MY_KEY = "{relay_key}" }         # job; not needed when [needs_input] has {relay_mcp_config}
              shell = true                    # instead: the CLI takes no MCP server for one run, so its agent runs
                                              # `relay team ...` in its shell (needs a mode that lets it)
[caller]      mcp = ["--mcp-config", "{path}"]   # MCP servers a caller sends with a request (a file)
              allow = "--allowedTools"        # flags that take mcp__<server>__<tool>, with commas
              deny = "--disallowedTools"
              tools = "--tools"               # the flag that lists the built-in tools
              own_mcp = ["--strict-mcp-config"]   # leaves the user's own servers out
              server = ["-c", 'mcp.{name}.url="{url}"']   # instead of mcp: one by one (header, allow_all, allow_tool,
                                              # deny_tools, server_readonly: see codex.toml)
              clean_unless = ["~/.my-cli/AGENTS.md"]   # files it reads all the same: with one there, no clean run
              clean = ["--no-user-config"]    # a run without the user's instructions, skills, hooks and settings
              clean_env = { ... }             # leave out what the CLI can't do: Relay then says so to who asks for it
[auth]        run = ["my-cli", "auth", "status"]
              ok = "json:loggedIn=true"       # exit0 | regex:<re> | json:<path>=<value> | env:<NAME>
              login_hint = "my-cli login"
[limits]      patterns = ["rate.?limit", "\\b429\\b"]
              reset = "resets? (?:at|in) ([^.\\n]+)"
[check]       url = "{endpoint}/api/version"  # or run = [...]; checked before every call
[cancel]      run = ["my-cli", "stop", "{session}"]   # after the process-tree kill
[sessions]    source = "files"                # or parser = "claude-jsonl" | "opencode-cli" | "deepcode-jsonl"
              glob = "~/.my-cli/sessions/*.jsonl"
[transcript]  source = "files"
[usage]       run = ["my-cli", "stats", "--json"]
[extras]      run = ["my-cli", "mcp", "list"]
[context]     window = 200000
              compact = "/compact"
```

**Field paths**: `a.b` nested field, `list[]` any array element,
`path=value` match, `filter=value:path` take `path` from matching events.
**Placeholders**: `{prompt} {prompt_file} {model} {cwd} {session} {path}
{schema_file} {schema_json} {relay_mcp_config} {relay_mcp_url} {relay_key} {task} {endpoint} {pid} {args} {cwd_name} {home}`
(`{home}` = the user's home folder, so a file never holds a user name);
add `:sh` (e.g. `{cwd:sh}`) to shell-quote a value placed inside a
`bash -lc "..."` string.

## Tips
- Windows npm CLIs: write the bare name (`"opencode"`); Relay resolves the
  `.cmd` shim to the real `.exe` or `node <entry.js>` itself.
- WSL: `run = ["wsl", "-e", "bash", "-lc", "cd {cwd:sh} && my-cli -p {prompt:sh}"]`
  with `path_map = { "C:\\" = "/mnt/c/" }`; prefer `prompt = "stdin"` for long prompts.
- A CLI inside WSL that is a Windows program under the hood (WSL interop finds
  `/mnt/c/.../npm/claude`) gets Windows paths and reaches Relay on 127.0.0.1;
  a Linux program needs `path_map` and `relay_url`. `wsl --cd {cwd}` accepts
  the Windows folder directly. Passing values as `bash -lc '... "$0" "$@"' {model} {args} {prompt}`
  avoids quoting altogether.
- A provider that uses `{endpoint}` but sets none is a template and doesn't load.
- **A second account or profile** of a CLI (e.g. Claude Code with
  `CLAUDE_CONFIG_DIR`): don't copy the whole file. Write only what differs and
  name the base with `extends`; its tables merge key by key, other values
  replace the base's. Claude's sessions and transcripts then come from that
  profile's folder.
  ```toml
  name    = "claude-work"
  extends = "claude"
  description = "Claude Code, work account"
  [env]
  CLAUDE_CONFIG_DIR = "{home}/.claude-work"
  ```
- If `provider_test` says `provider_unreachable`, the server/tunnel isn't up:
  tell the user what to start; don't retry in a loop.

// MCP tool definitions: names, descriptions and input schemas exactly as the
// Rust runtime (rmcp + schemars) lists them, in its order.

export interface ToolDef {
  name: string;
  description: string;
  inputSchema: any;
}

export const TOOL_DEFS: ToolDef[] = [
  {
    "name": "approve",
    "description": "Permission hook for a task's own CLI (called by the agent, not by you): asks the user via needs_input and returns allow/deny.",
    "inputSchema": {
      "$schema": "https://json-schema.org/draft/2020-12/schema",
      "properties": {
        "input": {
          "description": "Its input."
        },
        "tool_name": {
          "description": "Tool the agent wants to use.",
          "type": "string"
        },
        "tool_use_id": {
          "type": [
            "string",
            "null"
          ]
        }
      },
      "required": [
        "tool_name"
      ],
      "type": "object"
    }
  },
  {
    "name": "ask",
    "description": "One-shot question to a provider or route, with fallback. Runs in the default mode (provider's auto, else allow) unless `mode` is given. Returns the answer, the model used, and which providers were skipped and why.",
    "inputSchema": {
      "$defs": {
        "Attachment": {
          "properties": {
            "path": {
              "description": "Path of an image or file on this PC.",
              "type": "string"
            }
          },
          "required": [
            "path"
          ],
          "type": "object"
        }
      },
      "$schema": "https://json-schema.org/draft/2020-12/schema",
      "properties": {
        "attachments": {
          "description": "Images or files to include.",
          "items": {
            "$ref": "#/$defs/Attachment"
          },
          "type": [
            "array",
            "null"
          ]
        },
        "cwd": {
          "description": "Working directory (default: an empty scratch folder).",
          "type": [
            "string",
            "null"
          ]
        },
        "mode": {
          "description": "readonly | ask | auto | allow. Default: the provider's auto, else allow.",
          "type": [
            "string",
            "null"
          ]
        },
        "model": {
          "description": "Model for `provider`.",
          "type": [
            "string",
            "null"
          ]
        },
        "prompt": {
          "description": "The question or instruction.",
          "type": "string"
        },
        "provider": {
          "description": "Provider to use (with optional model). Give this or `route`.",
          "type": [
            "string",
            "null"
          ]
        },
        "route": {
          "description": "Named fallback chain from routes.toml (default: relay.toml default_route).",
          "type": [
            "string",
            "null"
          ]
        },
        "schema": {
          "description": "JSON Schema the answer must match; the result is validated JSON."
        },
        "session": {
          "description": "Carry on this session (the `session` of an earlier ask's result)\ninstead of starting a new one. Needs its `provider`, and the same `cwd`.",
          "type": [
            "string",
            "null"
          ]
        },
        "stream": {
          "description": "Send the answer's text while it is written, as MCP progress\nnotifications on this call's progress token. Default false.",
          "type": [
            "boolean",
            "null"
          ]
        }
      },
      "required": [
        "prompt"
      ],
      "type": "object"
    }
  },
  {
    "name": "auth_status",
    "description": "Whether each provider's CLI is signed in, and the login command to run if not.",
    "inputSchema": {
      "$schema": "https://json-schema.org/draft/2020-12/schema",
      "properties": {
        "provider": {
          "description": "Provider name; omit for all providers.",
          "type": [
            "string",
            "null"
          ]
        }
      },
      "type": "object"
    }
  },
  {
    "name": "btw",
    "description": "Side question about a task without disturbing it: answered from a forked session (or from the task's output when the provider can't fork).",
    "inputSchema": {
      "$schema": "https://json-schema.org/draft/2020-12/schema",
      "properties": {
        "question": {
          "type": "string"
        },
        "task_id": {
          "type": "string"
        }
      },
      "required": [
        "task_id",
        "question"
      ],
      "type": "object"
    }
  },
  {
    "name": "cancel",
    "description": "Cancel a task: kills its whole process tree (and its child tasks), then runs the provider's [cancel] command if declared.",
    "inputSchema": {
      "$schema": "https://json-schema.org/draft/2020-12/schema",
      "properties": {
        "task_id": {
          "type": "string"
        }
      },
      "required": [
        "task_id"
      ],
      "type": "object"
    }
  },
  {
    "name": "cli_extras",
    "description": "The CLI's own skills / MCP servers / agents (the provider's [extras] command output).",
    "inputSchema": {
      "$schema": "https://json-schema.org/draft/2020-12/schema",
      "properties": {
        "provider": {
          "type": "string"
        }
      },
      "required": [
        "provider"
      ],
      "type": "object"
    }
  },
  {
    "name": "continue_task",
    "description": "New turn in the same session (done/failed/cancelled tasks with a session id). Stays on the provider/model that actually ran.",
    "inputSchema": {
      "$schema": "https://json-schema.org/draft/2020-12/schema",
      "properties": {
        "prompt": {
          "type": "string"
        },
        "task_id": {
          "type": "string"
        }
      },
      "required": [
        "task_id",
        "prompt"
      ],
      "type": "object"
    }
  },
  {
    "name": "handoff",
    "description": "Continue a task on another provider/model/route: Relay summarizes the old transcript and changes, then starts a new task in the same folder.",
    "inputSchema": {
      "$schema": "https://json-schema.org/draft/2020-12/schema",
      "properties": {
        "mode": {
          "type": [
            "string",
            "null"
          ]
        },
        "model": {
          "type": [
            "string",
            "null"
          ]
        },
        "prompt": {
          "description": "What the new agent should do next (default: finish the task).",
          "type": [
            "string",
            "null"
          ]
        },
        "provider": {
          "description": "Target provider (with optional model), or `route`.",
          "type": [
            "string",
            "null"
          ]
        },
        "route": {
          "type": [
            "string",
            "null"
          ]
        },
        "task_id": {
          "type": "string"
        }
      },
      "required": [
        "task_id"
      ],
      "type": "object"
    }
  },
  {
    "name": "models",
    "description": "Discovered models per provider, with a `free` flag and where each came from (static, command, url). Cached; refresh=true re-discovers.",
    "inputSchema": {
      "$schema": "https://json-schema.org/draft/2020-12/schema",
      "properties": {
        "provider": {
          "description": "Provider name; omit for all providers.",
          "type": [
            "string",
            "null"
          ]
        },
        "refresh": {
          "description": "Re-discover now instead of using the cached list.",
          "type": [
            "boolean",
            "null"
          ]
        }
      },
      "type": "object"
    }
  },
  {
    "name": "provider_save",
    "description": "Validate a provider file and save it as providers\\<name>.toml (nothing is run; use provider_test next).",
    "inputSchema": {
      "$schema": "https://json-schema.org/draft/2020-12/schema",
      "properties": {
        "name": {
          "description": "Provider name (the file is saved as providers\\<name>.toml).",
          "type": "string"
        },
        "toml": {
          "description": "The provider file's TOML text.",
          "type": "string"
        }
      },
      "required": [
        "name",
        "toml"
      ],
      "type": "object"
    }
  },
  {
    "name": "provider_test",
    "description": "Check a provider step by step: binary found, reachable, auth, one tiny prompt, output parsed (text, session, tokens).",
    "inputSchema": {
      "$schema": "https://json-schema.org/draft/2020-12/schema",
      "properties": {
        "provider": {
          "description": "Provider name.",
          "type": "string"
        }
      },
      "required": [
        "provider"
      ],
      "type": "object"
    }
  },
  {
    "name": "providers",
    "description": "List providers: reachable, auth status, version, bench state, queue, supported features. Templates (no endpoint yet) and broken files are listed too.",
    "inputSchema": {
      "properties": {},
      "type": "object"
    }
  },
  {
    "name": "respond",
    "description": "Answer a task's needs_input question: allow, deny, allow_session, or text (deny with a message).",
    "inputSchema": {
      "$schema": "https://json-schema.org/draft/2020-12/schema",
      "properties": {
        "answer": {
          "description": "allow | deny | allow_session (allow this tool for the rest of the task) | any other text (deny, with your message passed to the agent)",
          "type": "string"
        },
        "task_id": {
          "type": "string"
        }
      },
      "required": [
        "task_id",
        "answer"
      ],
      "type": "object"
    }
  },
  {
    "name": "resume_session",
    "description": "Adopt an existing session (e.g. one started in a terminal) as a Relay task and send it a prompt. Returns task_id.",
    "inputSchema": {
      "$schema": "https://json-schema.org/draft/2020-12/schema",
      "properties": {
        "cwd": {
          "description": "Folder to run in (default: the session's own folder).",
          "type": [
            "string",
            "null"
          ]
        },
        "mode": {
          "type": [
            "string",
            "null"
          ]
        },
        "notify": {
          "description": "false = no Windows toast for this task.",
          "type": [
            "boolean",
            "null"
          ]
        },
        "prompt": {
          "type": "string"
        },
        "provider": {
          "type": "string"
        },
        "session": {
          "type": "string"
        }
      },
      "required": [
        "provider",
        "session",
        "prompt"
      ],
      "type": "object"
    }
  },
  {
    "name": "run_task",
    "description": "Start an agent task that can read and modify files in `cwd`. Returns task_id at once; follow with task_status / task_result (wait_s) / task_log.",
    "inputSchema": {
      "$defs": {
        "Attachment": {
          "properties": {
            "path": {
              "description": "Path of an image or file on this PC.",
              "type": "string"
            }
          },
          "required": [
            "path"
          ],
          "type": "object"
        }
      },
      "$schema": "https://json-schema.org/draft/2020-12/schema",
      "properties": {
        "attachments": {
          "items": {
            "$ref": "#/$defs/Attachment"
          },
          "type": [
            "array",
            "null"
          ]
        },
        "auto_compact": {
          "description": "Compact the session between turns when the context is above the threshold.",
          "type": [
            "boolean",
            "null"
          ]
        },
        "cwd": {
          "description": "Working directory on this PC (required).",
          "type": "string"
        },
        "isolate": {
          "description": "Run in a new git worktree on branch relay/<id> (finish with task_merge / task_discard).",
          "type": [
            "boolean",
            "null"
          ]
        },
        "mode": {
          "description": "readonly | ask | auto | allow. Default: the provider's auto, else allow.",
          "type": [
            "string",
            "null"
          ]
        },
        "model": {
          "type": [
            "string",
            "null"
          ]
        },
        "notify": {
          "description": "false = no Windows toast for this task.",
          "type": [
            "boolean",
            "null"
          ]
        },
        "prompt": {
          "description": "What the agent should do.",
          "type": "string"
        },
        "provider": {
          "description": "Provider (with optional model). Give this or `route`.",
          "type": [
            "string",
            "null"
          ]
        },
        "route": {
          "description": "Named fallback chain (default: relay.toml default_route).",
          "type": [
            "string",
            "null"
          ]
        },
        "schema": {
          "description": "JSON Schema for the final answer."
        }
      },
      "required": [
        "prompt",
        "cwd"
      ],
      "type": "object"
    }
  },
  {
    "name": "schedule",
    "description": "Schedule a run_task: `at` (one time) or `cron` (5 fields, local time). Takes everything run_task takes. Returns schedule_id.",
    "inputSchema": {
      "$defs": {
        "Attachment": {
          "properties": {
            "path": {
              "description": "Path of an image or file on this PC.",
              "type": "string"
            }
          },
          "required": [
            "path"
          ],
          "type": "object"
        }
      },
      "$schema": "https://json-schema.org/draft/2020-12/schema",
      "properties": {
        "at": {
          "description": "One-shot time: \"2026-12-01 09:00\" (local), RFC 3339, \"9am\", \"in 30m\".",
          "type": [
            "string",
            "null"
          ]
        },
        "attachments": {
          "items": {
            "$ref": "#/$defs/Attachment"
          },
          "type": [
            "array",
            "null"
          ]
        },
        "auto_compact": {
          "description": "Compact the session between turns when the context is above the threshold.",
          "type": [
            "boolean",
            "null"
          ]
        },
        "cron": {
          "description": "5-field cron in local time, e.g. \"0 9 * * MON-FRI\".",
          "type": [
            "string",
            "null"
          ]
        },
        "cwd": {
          "description": "Working directory on this PC (required).",
          "type": "string"
        },
        "isolate": {
          "description": "Run in a new git worktree on branch relay/<id> (finish with task_merge / task_discard).",
          "type": [
            "boolean",
            "null"
          ]
        },
        "mode": {
          "description": "readonly | ask | auto | allow. Default: the provider's auto, else allow.",
          "type": [
            "string",
            "null"
          ]
        },
        "model": {
          "type": [
            "string",
            "null"
          ]
        },
        "notify": {
          "description": "false = no Windows toast for this task.",
          "type": [
            "boolean",
            "null"
          ]
        },
        "prompt": {
          "description": "What the agent should do.",
          "type": "string"
        },
        "provider": {
          "description": "Provider (with optional model). Give this or `route`.",
          "type": [
            "string",
            "null"
          ]
        },
        "route": {
          "description": "Named fallback chain (default: relay.toml default_route).",
          "type": [
            "string",
            "null"
          ]
        },
        "schema": {
          "description": "JSON Schema for the final answer."
        }
      },
      "required": [
        "prompt",
        "cwd"
      ],
      "type": "object"
    }
  },
  {
    "name": "schedules",
    "description": "Schedules with their next and last run and last task id.",
    "inputSchema": {
      "properties": {},
      "type": "object"
    }
  },
  {
    "name": "sessions",
    "description": "Past sessions of a provider, including ones started in a terminal: id, cwd, first prompt, last activity.",
    "inputSchema": {
      "$schema": "https://json-schema.org/draft/2020-12/schema",
      "properties": {
        "cwd": {
          "description": "Only sessions started in this folder.",
          "type": [
            "string",
            "null"
          ]
        },
        "limit": {
          "format": "uint",
          "minimum": 0,
          "type": [
            "integer",
            "null"
          ]
        },
        "provider": {
          "type": "string"
        }
      },
      "required": [
        "provider"
      ],
      "type": "object"
    }
  },
  {
    "name": "slash",
    "description": "Run a slash command (/compact, /clear ...) in a task's session, where the provider supports it.",
    "inputSchema": {
      "$schema": "https://json-schema.org/draft/2020-12/schema",
      "properties": {
        "command": {
          "description": "e.g. /compact",
          "type": "string"
        },
        "task_id": {
          "type": "string"
        }
      },
      "required": [
        "task_id",
        "command"
      ],
      "type": "object"
    }
  },
  {
    "name": "steer",
    "description": "Send a message into a running task (delivered mid-turn when the provider supports it, otherwise queued for the next continue_task).",
    "inputSchema": {
      "$schema": "https://json-schema.org/draft/2020-12/schema",
      "properties": {
        "message": {
          "type": "string"
        },
        "task_id": {
          "type": "string"
        }
      },
      "required": [
        "task_id",
        "message"
      ],
      "type": "object"
    }
  },
  {
    "name": "task_changes",
    "description": "Files a task added, modified or deleted (snapshot before vs after), optionally with the diff.",
    "inputSchema": {
      "$schema": "https://json-schema.org/draft/2020-12/schema",
      "properties": {
        "all": {
          "description": "Since the task started instead of the latest turn.",
          "type": [
            "boolean",
            "null"
          ]
        },
        "diff": {
          "description": "Include the unified diff (git only).",
          "type": [
            "boolean",
            "null"
          ]
        },
        "task_id": {
          "type": "string"
        }
      },
      "required": [
        "task_id"
      ],
      "type": "object"
    }
  },
  {
    "name": "task_decisions",
    "description": "Every permission decision of a task (audit): tool, input, answer, who answered.",
    "inputSchema": {
      "$schema": "https://json-schema.org/draft/2020-12/schema",
      "properties": {
        "task_id": {
          "type": "string"
        }
      },
      "required": [
        "task_id"
      ],
      "type": "object"
    }
  },
  {
    "name": "task_delete",
    "description": "Delete a task for good, with its continuations: turns, logs, permission decisions and worktree (its changes are dropped). Refused while any of them runs.",
    "inputSchema": {
      "$schema": "https://json-schema.org/draft/2020-12/schema",
      "properties": {
        "task_id": {
          "type": "string"
        }
      },
      "required": [
        "task_id"
      ],
      "type": "object"
    }
  },
  {
    "name": "task_discard",
    "description": "Remove an isolated task's worktree and branch (its changes are dropped).",
    "inputSchema": {
      "$schema": "https://json-schema.org/draft/2020-12/schema",
      "properties": {
        "task_id": {
          "type": "string"
        }
      },
      "required": [
        "task_id"
      ],
      "type": "object"
    }
  },
  {
    "name": "task_log",
    "description": "Live output of a task since a cursor. Returns text and the next cursor.",
    "inputSchema": {
      "$schema": "https://json-schema.org/draft/2020-12/schema",
      "properties": {
        "since": {
          "description": "Cursor from the previous call (byte offset); 0 or omitted = from the start.",
          "format": "uint64",
          "minimum": 0,
          "type": [
            "integer",
            "null"
          ]
        },
        "stream": {
          "description": "\"text\" (default: the live output) or \"events\" (raw JSON lines from the CLI).",
          "type": [
            "string",
            "null"
          ]
        },
        "task_id": {
          "type": "string"
        }
      },
      "required": [
        "task_id"
      ],
      "type": "object"
    }
  },
  {
    "name": "task_merge",
    "description": "Merge an isolated task's branch into the branch it started from (commits the worktree first). Fails on conflicts or a dirty repo; never forces.",
    "inputSchema": {
      "$schema": "https://json-schema.org/draft/2020-12/schema",
      "properties": {
        "task_id": {
          "type": "string"
        }
      },
      "required": [
        "task_id"
      ],
      "type": "object"
    }
  },
  {
    "name": "task_result",
    "description": "Final answer of a task (or its JSON), tokens and a summary of files changed. wait_s waits for it to finish; returns early if it needs input.",
    "inputSchema": {
      "$schema": "https://json-schema.org/draft/2020-12/schema",
      "properties": {
        "all": {
          "description": "Totals over every turn instead of the latest one.",
          "type": [
            "boolean",
            "null"
          ]
        },
        "task_id": {
          "type": "string"
        },
        "wait_s": {
          "description": "Wait up to this many seconds for the task to finish (or ask something).",
          "format": "uint64",
          "minimum": 0,
          "type": [
            "integer",
            "null"
          ]
        }
      },
      "required": [
        "task_id"
      ],
      "type": "object"
    }
  },
  {
    "name": "task_status",
    "description": "State of a task (queued/running/needs_input/done/failed/cancelled), provider, model, elapsed, context meter, queue position, pending question, children.",
    "inputSchema": {
      "$schema": "https://json-schema.org/draft/2020-12/schema",
      "properties": {
        "task_id": {
          "type": "string"
        }
      },
      "required": [
        "task_id"
      ],
      "type": "object"
    }
  },
  {
    "name": "tasks",
    "description": "Recent tasks, newest first, with parent/child lineage.",
    "inputSchema": {
      "$schema": "https://json-schema.org/draft/2020-12/schema",
      "properties": {
        "limit": {
          "format": "int64",
          "type": [
            "integer",
            "null"
          ]
        },
        "state": {
          "description": "queued | running | needs_input | done | failed | cancelled",
          "type": [
            "string",
            "null"
          ]
        }
      },
      "type": "object"
    }
  },
  {
    "name": "transcript",
    "description": "The conversation of a task, or of a provider session. format: text (default), md or json.",
    "inputSchema": {
      "$schema": "https://json-schema.org/draft/2020-12/schema",
      "properties": {
        "format": {
          "description": "text (default) | md | json",
          "type": [
            "string",
            "null"
          ]
        },
        "provider": {
          "type": [
            "string",
            "null"
          ]
        },
        "session": {
          "type": [
            "string",
            "null"
          ]
        },
        "task_id": {
          "type": [
            "string",
            "null"
          ]
        }
      },
      "type": "object"
    }
  },
  {
    "name": "unbench",
    "description": "Clear the bench for a provider (or one of its models) so routes use it again.",
    "inputSchema": {
      "$schema": "https://json-schema.org/draft/2020-12/schema",
      "properties": {
        "model": {
          "description": "Only this model (default: every bench entry of the provider).",
          "type": [
            "string",
            "null"
          ]
        },
        "provider": {
          "description": "Provider name.",
          "type": "string"
        }
      },
      "required": [
        "provider"
      ],
      "type": "object"
    }
  },
  {
    "name": "unschedule",
    "description": "Delete a schedule.",
    "inputSchema": {
      "$schema": "https://json-schema.org/draft/2020-12/schema",
      "properties": {
        "schedule_id": {
          "type": "string"
        }
      },
      "required": [
        "schedule_id"
      ],
      "type": "object"
    }
  },
  {
    "name": "usage",
    "description": "Usage: each provider's own report (normalized {plan, bars, rows, note}) plus Relay's per-call log (calls, duration, tokens).",
    "inputSchema": {
      "$schema": "https://json-schema.org/draft/2020-12/schema",
      "properties": {
        "days": {
          "description": "Days of Relay's own call log (default 7).",
          "format": "int64",
          "type": [
            "integer",
            "null"
          ]
        },
        "provider": {
          "type": [
            "string",
            "null"
          ]
        }
      },
      "type": "object"
    }
  },
  {
    "name": "whoami",
    "description": "Who you are to Relay: key name and kind (client or per-task key).",
    "inputSchema": {
      "properties": {},
      "type": "object"
    }
  }
];

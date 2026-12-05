# /// script
# requires-python = ">=3.13"
# dependencies = ["jeff-sdk>=1.4,<2"]
# ///
"""Relay bridge for Jeff (jeff-sdk): one Jeff decision per call, as one JSON line on stdout.
`relay install` writes this file next to Relay's data; providers/jeff.toml runs it with `uv run --script`.

  jeff_bridge.py --list                 the function ids the Jeff server serves, one per line
  jeff_bridge.py --function <id>        the prompt on stdin: plain text (the function's input) or JSON
                                        {"input": ..., "context": {...}, "labels": ...}
  jeff_bridge.py --auth                 exit 0 when the token is accepted
  jeff_bridge.py --version              the jeff-sdk version
  jeff_bridge.py --describe --function <id>   its input, context fields and labels, and a prompt to fill in

Server: JEFF_URL (default https://api.jeffhub.ai). Token: JEFF_API_KEY (read from the Windows user
environment too, so a Relay started before it was set still sees it)."""

import argparse
import json
import os
import sys


def token() -> str | None:
    value = os.environ.get("JEFF_API_KEY")
    if not value and sys.platform == "win32":
        import winreg
        try:
            with winreg.OpenKey(winreg.HKEY_CURRENT_USER, "Environment") as key:
                value = winreg.QueryValueEx(key, "JEFF_API_KEY")[0]
        except OSError:
            value = None
    return value or None


# Context used when the caller sends plain text (or leaves these fields out), so the guard works as a bare prompt
# check; any field the caller passes wins.
DEFAULT_CONTEXT = {
    "jeff.safety.guard.attempt": {"application": "An AI coding agent run through Relay on the user's PC.",
                                  "source": "prompt sent to the agent"},
    "jeff.safety.guard.kind": {"application": "An AI coding agent run through Relay on the user's PC.",
                               "source": "prompt sent to the agent"},
}


def emit(data: dict) -> None:
    sys.stdout.write(json.dumps(data, ensure_ascii=False) + "\n")
    sys.stdout.flush()


def summary(decision: dict) -> str:
    value = decision.get("value")
    shown = value if isinstance(value, str) else json.dumps(value, ensure_ascii=False)
    confidence = decision.get("confidence")
    text = f"{shown} (confidence {confidence:.2f})" if isinstance(confidence, (int, float)) else str(shown)
    if decision.get("abstained"):
        text += " [abstained: low confidence]"
    # Every option's probability on a second line, so callers can show the whole ranking, not just the pick.
    scores = decision.get("probabilities")
    if isinstance(scores, dict) and scores:
        ranked = dict(sorted(((str(k), round(float(v), 4)) for k, v in scores.items()), key=lambda kv: -kv[1]))
        text += "\nscores: " + json.dumps(ranked, ensure_ascii=False)
    return text


def describe(function: dict) -> dict:
    """What a caller sends for `function`: its input, context fields and labels, and a prompt to fill in."""
    defaults = DEFAULT_CONTEXT.get(function["id"], {})
    context = [{"name": field["code_name"], "required": field["required"] and field["code_name"] not in defaults,
                "description": field["description"],
                **({"default": defaults[field["code_name"]]} if field["code_name"] in defaults else {})}
               for field in function["context"]]
    spec = function["labels"]
    source = spec.get("source")
    example = {"input": f"<{function['input']['key']}: {function['input']['description']}>"}
    needed = [field for field in context if field["required"]]
    if needed:
        example["context"] = {field["name"]: f"<{field['description']}>" for field in needed}
    if source == "fixed":
        labels = {"from": "fixed", "pass": "nothing: the options are built in",
                  "options": spec.get("fixed") or "true / false (a yes-or-no decision)"}
    elif source == "caller":
        reserved = list(spec.get("fixed_first") or {})
        labels = {"from": "caller", "pass": "an object of option key (a word) -> description",
                  "max": spec.get("max"), "reserved_keys": reserved}
        example["labels"] = {"option_a": "<when to choose option_a>", "option_b": "<when to choose option_b>"}
    else:
        labels = {"from": source, "pass": "a list of option keys", "options": spec.get("fixed")}
        example["labels"] = ["<option key>", "<option key>"]
    return {"function": function["id"], "aliases": function["aliases"], "interface": function["interface"],
            "input": {"name": function["input"]["key"], "description": function["input"]["description"]},
            "context": context, "labels": labels,
            "prompt": example if len(example) > 1 else "plain text (the input)",
            "note": "send `prompt` as the ask prompt (JSON) with model = this function"}


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--function")
    parser.add_argument("--list", action="store_true")
    parser.add_argument("--auth", action="store_true")
    parser.add_argument("--version", action="store_true")
    parser.add_argument("--describe", action="store_true")
    parser.add_argument("--timeout-s", type=float, default=60)
    args = parser.parse_args()

    sys.stdout.reconfigure(encoding="utf-8")
    if args.version:
        from importlib.metadata import version
        print("jeff-sdk", version("jeff-sdk"))
        return 0
    import jeff
    from jeff.listing import function_listing

    url = os.environ.get("JEFF_URL", "https://api.jeffhub.ai")
    try:
        with jeff.Jeff.remote(url, token(), timeout_s=args.timeout_s) as client:
            if args.list or args.auth or args.describe:
                listing = function_listing(client)
                if args.describe:
                    found = [f for f in listing["functions"] if args.function in (f["id"], *f["aliases"])]
                    if not found:
                        emit({"error": f"unknown function {args.function!r}; `models` lists them"})
                        return 1
                    emit(describe(found[0]))
                elif args.list:
                    for item in listing["functions"]:
                        print(item["id"])
                else:
                    emit({"ok": True, "functions": len(listing["functions"])})
                return 0
            if not args.function:
                raise SystemExit("--function <id> is required (Relay's model)")
            raw = sys.stdin.buffer.read().decode("utf-8").strip()
            context = labels = None
            payload = raw
            if raw.startswith("{"):
                try:
                    parsed = json.loads(raw)
                except json.JSONDecodeError:
                    parsed = None
                if isinstance(parsed, dict) and "input" in parsed:
                    payload, context, labels = parsed["input"], parsed.get("context"), parsed.get("labels")
            context = {**DEFAULT_CONTEXT.get(args.function, {}), **(context or {})} or None
            decision = client.function(args.function, context=context, labels=labels)(payload).to_json()
            emit({"type": "result", "result": summary(decision), "decision": decision, "is_error": False})
            return 0
    except jeff.JeffError as error:
        emit({"type": "result", "result": f"{type(error).__name__}: {error}", "is_error": True})
        return 1


if __name__ == "__main__":
    sys.exit(main())

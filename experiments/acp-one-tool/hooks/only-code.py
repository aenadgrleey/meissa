#!/usr/bin/env python3
"""PreToolUse hook for Claude Code and Codex: allow only the `code` tool of the `meissa` MCP server.

Reads the hook event JSON on stdin, logs it to $HOOK_LOG, and denies every other tool with a
reason the agent sees. Any error inside this script also denies (exit 2), so a broken hook
fails closed.
"""
import json
import os
import sys
import time

ALLOWED_SUFFIXES = ("meissa__code", "meissa/code", "meissa.code")


def main() -> None:
    raw = sys.stdin.read()
    event = json.loads(raw or "{}")
    tool = str(event.get("tool_name") or event.get("toolName") or "")
    allowed = tool.endswith(ALLOWED_SUFFIXES) or tool == "code"
    entry = {
        "ts_ms": int(time.time() * 1000),
        "event": event.get("hook_event_name"),
        "session_id": event.get("session_id"),
        "tool": tool,
        "decision": "allow" if allowed else "deny",
        "input": event.get("tool_input"),
    }
    with open(os.environ.get("HOOK_LOG", "/dev/null"), "a") as f:
        f.write(json.dumps(entry) + "\n")
    if allowed:
        sys.exit(0)
    print(json.dumps({"hookSpecificOutput": {
        "hookEventName": "PreToolUse",
        "permissionDecision": "deny",
        "permissionDecisionReason": f"Tool {tool} is disabled. The only tool is `code` (meissa): "
                                    "write JavaScript and pass it to `code`.",
    }}))
    sys.exit(0)


if __name__ == "__main__":
    try:
        main()
    except SystemExit:
        raise
    except Exception as e:  # fail closed
        sys.stderr.write(f"only-code hook failed: {e}\n")
        sys.exit(2)

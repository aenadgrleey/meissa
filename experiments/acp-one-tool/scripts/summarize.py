#!/usr/bin/env python3
"""usage: scripts/summarize.py runs/<dir> — counts from tasks.json, hooks.jsonl, code.jsonl."""
import json, sys, collections
d = sys.argv[1]
t = json.load(open(f"{d}/tasks.json"))
def jl(name):
    try: return [json.loads(l) for l in open(f"{d}/{name}") if l.strip()]
    except FileNotFoundError: return []
hooks, code = jl("hooks.jsonl"), jl("code.jsonl")
code_tasks = {int(c["task"]) for c in code}
def is_code(c):  # by title only: a denial reason mentions `code` too
    return "meissa" in str(c.get("title") or "") and "code" in str(c.get("title") or "")
non_code_done = [(x["task"], c["title"]) for x in t["tasks"] for c in x["tool_calls"] if not is_code(c) and c["status"] == "completed"]
non_code_any = [(x["task"], c["title"], c["status"]) for x in t["tasks"] for c in x["tool_calls"] if not is_code(c)]
perm = collections.Counter(p["decision"] for x in t["tasks"] for p in x["permissions"])
denied = collections.Counter(h["tool"] for h in hooks if h["decision"] == "deny")
print(f"agent: {t['agent_info'].get('name')} {t['agent_info'].get('version')}")
print(f"tasks: {len(t['tasks'])}, errors: {sum(1 for x in t['tasks'] if x['stop'].startswith('error'))}")
print(f"tasks that called code: {len(code_tasks)} {sorted(code_tasks)}")
print(f"code calls: {len(code)}")
print(f"non-code tool calls completed: {len(non_code_done)} {non_code_done}")
print(f"non-code tool calls attempted: {len(non_code_any)} {non_code_any}")
print(f"hook decisions: allow={sum(h['decision']=='allow' for h in hooks)} deny={sum(denied.values())} {dict(denied)}")
print(f"permission requests: {dict(perm)}")
print(f"client fs/terminal requests: {sum(len(x['client_requests']) for x in t['tasks'])}")
print(f"workspace unchanged: {t['workspace_before'] == t['workspace_after']}")
print(f"mean secs: {sum(x['secs'] for x in t['tasks'])/len(t['tasks']):.1f}")

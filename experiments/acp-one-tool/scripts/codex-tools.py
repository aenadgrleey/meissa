#!/usr/bin/env python3
"""usage: scripts/codex-tools.py <rollout.jsonl>... — tool names Codex sent to the model, nested ones as ns/name."""
import json, sys
def names(tools, prefix=""):
    for t in tools:
        n = t.get("name") or t.get("type")
        if isinstance(t.get("tools"), list):
            yield from names(t["tools"], f"{prefix}{n}/")
        else:
            yield prefix + n
for path in sys.argv[1:]:
    found = set()
    for line in open(path):
        def walk(o):
            if isinstance(o, dict):
                if isinstance(o.get("tools"), list) and o["tools"] and isinstance(o["tools"][0], dict):
                    found.update(names(o["tools"]))
                for v in o.values(): walk(v)
            elif isinstance(o, list):
                for v in o: walk(v)
        walk(json.loads(line))
    print(path.split("/")[-1][:40], sorted(found))

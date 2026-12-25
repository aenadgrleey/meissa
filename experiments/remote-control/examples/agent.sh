#!/bin/sh
# A scripted stand-in for an agent. It reads the handoff and answers with a one-off program.
cat > /dev/null
cat <<'JSON'
{"one_off": "await mcp.mail.send({ to: 'me', text: 'Good morning' });\nconst found = await mcp.mail.search({ query: 'Invitation' });\nconst text = found.map((mail) => mail.subject).join();\nawait machine.records.append({ text });\nreturn text;", "note": "Found the invitation in mail"}
JSON

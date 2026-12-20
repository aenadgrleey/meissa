# Meissa glossary

One word per thing. If a doc, a chat or the code needs a new word, add it here first.

## Parts of the system

- **Server**: our server. An ordinary backend with Postgres. Clients sync through it.
- **Machine**: the agent runtime, the process that runs the agent. Agent loop, tools, the LLM key. Today it runs on the user's own computer. A user can have several Machines.
- **Remote**: the remote control. Everything the user sees and uses to control the agent and their data. Phone, tablet, desktop or terminal client. A Remote keeps a local copy of all dialogs and all user and agent tables. It never changes that copy in place. It only adds new records (a message, a tap in a tracker), shows them at once and uploads them when online. This is what keeps it local first.

## Conversations

- **Dialog**: a conversation with the agent. Each dialog belongs to exactly one Machine, and only that Machine answers in it. If that Machine is off, new messages wait. Moving a dialog to another Machine is not designed yet.

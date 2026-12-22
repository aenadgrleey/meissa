# Meissa glossary

One word per thing. If a doc, a chat or the code needs a new word, add it here first.

## Parts of the system

- **Server**: our server. An ordinary backend with Postgres. Clients sync through it.
- **Machine**: the agent runtime, the process that runs the agent. Agent loop, tools, the LLM key. Today it runs on the user's own computer. A user can have several Machines.
- **Remote**: the remote control. Everything the user sees and uses to control the agent and their data. Phone, tablet, desktop or terminal client. A Remote keeps a local copy of all dialogs and all user and agent tables. It never changes that copy in place. It only adds new records (a message, a tap in a tracker), shows them at once and uploads them when online. This is what keeps it local first.

## Conversations

- **Dialog**: one conversation that can involve several agents. Each dialog belongs to exactly one Machine, and only that Machine answers in it. If that Machine is off, new messages wait. Moving a dialog to another Machine is not designed yet.
- **DialogSegment**: a continuous part of a dialog handled by one agent. Every agent switch starts a new segment, even when returning to a previous agent. Switching twice without sending a message still creates two new segments.
- **DialogOrchestrator**: the Machine component that observes the local event log, builds dialog projections, owns each dialog's queue and manages active segments.
- **DialogStore**: the local interface for appending, reading and observing dialog events.

## Event delivery

- **Owner Machine** is the Machine responsible for the dialog or the source of a Machine-wide notification. Only the owner executes dialog commands.
- **Scope** lists the allowed recipient groups for an event type. `owner_machine`, `other_machines` and `remotes` can be combined. An individual envelope can narrow delivery to specific recipients. Scope never grants access on its own.
- **Retention** distinguishes `durable` records in the journal from `ephemeral` updates delivered to current subscribers only. A durable projection can be rebuilt without ephemeral updates.

## Voice and views

Terms used by the [voice proposal](voice.md).

- **Visual state** is the text projection of what the Remote currently shows, keyed by stable item IDs.
- **UI state** is the data the view was rendered from. The SDK can expose permitted fields on request.
- **Intent** is an available application action with a name, arguments and constraints. A button is one way to invoke it.
- **Attention** is the current interaction target inferred from explicit selection, focus, pointing or touch in a particular view revision.
- **Virtual view** is an explicitly exposed set of state and actions that the agent can use without visible controls.

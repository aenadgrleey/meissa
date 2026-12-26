# Meissa glossary

One word per thing. If a doc, a chat or the code needs a new word, add it here first.

## Parts of the system

- **Relay**: a service that helps two devices find each other and forwards encrypted traffic when they cannot connect directly. It stores nothing.
- **Node**: one running client. Two terminal windows running Meissa are two nodes. Each owns its state and subscriptions. Closing a node ends that instance.
- **Machine**: a node that executes commands for the dialogs it owns. Its stable `MachineId` survives restarts. A user can have several Machines.
- **Remote**: a node that lets a user or program interact with Meissa. Terminal, desktop, phone and headless clients are Remotes. Local clients build projections from [authorized events](../contracts/remote/README.md). A phone will receive rows from its [subscriptions](architecture.md#rows-down-commands-up). Both may submit commands.
- **InteractiveApp**: optional Rust code shared by desktop and terminal clients. It manages selection, drafts and user actions.
- **TUI**: the terminal user interface. It is the [terminal Remote](cli.md) and owns the current selection, input and display.
- **[Shared Core](../core/README.md)**: the local data and event delivery layer shared by nodes on one device. It manages access to the journal and subscriptions.
- **[MeissaClient](../remote/client/README.md)**: what a Remote's screen works with. It hides loading, holes and the connection.
- **Storage** and **Actor**: the two halves of MeissaClient. Storage shows data and keeps it current. Actor asks Machine to change it.
- **MachineClient**: one raw connection to Machine for programs that follow events.
- **Default endpoint**: the per-user Unix domain socket at `~/.meissa/default.sock` for local clients in separate processes.

## Providers and sign-in

- **Provider** is an integration such as OpenAI or Claude Code.
- **Account** is an identity at the external service, such as a personal or work ChatGPT account.
- **AuthProfile** is a named sign-in on a Machine for one provider. For example, OpenAI can have `personal` and `work` profiles. Refreshing a token leaves the profile unchanged. An agent selects a stable profile ID. Several agents can share one profile, its limits and its connection pool.
- **Provider instance** was the old name for a registered configuration. Machine imports registrations for the same sign-in as aliases of one AuthProfile.

## Conversations

- **Dialog**: one conversation that can involve several agents. Each dialog belongs to exactly one Machine, and only that Machine answers in it. If that Machine is off, new messages wait. Moving a dialog to another Machine is not designed yet.
- **DialogSegment**: a continuous part of a dialog handled by one agent. Every agent switch starts a new segment, even when returning to a previous agent. Switching twice without sending a message still creates two new segments.
- **MachineOrchestrator**: the single scheduling loop for a Machine. It observes committed changes and clock ticks, selects effects and keeps at most one active task per dialog.
- **MachineStore**: the local entry point for writes and subscriptions. It commits journal records and their projections together, then notifies subscribers.
- **EventStore**: the journal inside MachineStore. It stores durable records and private data such as checkpoints. Readers can request records by sequence or dialog.
- **Projection**: a view of the current state derived from durable records. A SQL query can compute it on demand or read rows maintained as records arrive.
- **ProjectionStore**: the component that maintains and reads the projections of a client. On Machine it provides [scheduling snapshots](dialog-scheduling.md) and directory queries.
- **Effect**: an action selected by a client for the current state. Its executor may record the outcome as a new event.

## Event delivery

- **Owner Machine** is the Machine responsible for the dialog or the source of a Machine-wide notification. Only the owner executes dialog commands.
- **Scope** lists the allowed recipient groups for an event type. `owner_machine`, `other_machines` and `remotes` can be combined. An individual envelope can narrow delivery to specific recipients. Scope never grants access on its own.
- **Retention** distinguishes `durable` records in the journal from `ephemeral` updates delivered to current subscribers only. A durable projection can be rebuilt without ephemeral updates.

## Rows and commands

Terms of the planned [protocol between Machine and a Remote](architecture.md#rows-down-commands-up).

- **Query subscription**: a query whose result Machine keeps up to date on a Remote.
- **Command**: a named request with an ID that a Remote saves and sends. Machine runs each ID once and accepts or refuses it.
- **Stretch**: a continuous part of a long list that a Remote has loaded.
- **Hole**: the unknown part between two stretches. The screen shows it and can load it.

## Voice and views

Terms used by the [voice proposal](voice.md).

- **Visual state** is the text projection of what the Remote currently shows, keyed by stable item IDs.
- **UI state** is the data the view was rendered from. The SDK can expose permitted fields on request.
- **Intent** is an available application action with a name, arguments and constraints. A button is one way to invoke it.
- **Attention** is the current interaction target inferred from explicit selection, focus, pointing or touch in a particular view revision.
- **Virtual view** is an explicitly exposed set of state and actions that the agent can use without visible controls.

# Meissa client

A screen works with two things. `storage` shows data and keeps it current. `actor` asks Machine to change it. [Loading, versions, holes and reconnecting](src/worker.rs) stay inside, so every Remote can share them.

```rust
let client = MeissaClient::open(Channel::Socket(path)).await?;

let mut chat = client.storage.messages(dialog, 50); // the newest 50
client.actor.send(dialog, "hello").await?;
let now = chat.next().await?;                       // the message is already there
chat = client.storage.messages(dialog, 100);        // scrolled up
```

## Storage

`dialogs()`, `messages(dialog, last)`, `dialog_settings()`, `agents()` and `profiles()` return a [Live](src/live.rs) value.

- **`next`** gives the current answer and then every new one. A slow screen skips the answers in between.
- **`get`** asks Machine for everything it has by now and answers once. Without a connection it returns what is here.

Every answer is `Rows { rows, is_complete }`. `is_complete` tells whether everything you asked for is here. For a chat that decides what to draw at the top:

| Asked | Got | `is_complete` | At the top |
| --- | --- | --- | --- |
| 100 | 50 | `false`, online | a spinner |
| 100 | 50 | `false`, offline | an error |
| 100 | 100 | `true` | nothing, ask for 150 when the user scrolls |
| 100 | 70 | `true` | the start of the dialog |

Messages are always neighbours. If there is a hole, the storage returns only the rows after it, says `false` and loads the rest by itself. Asking for more loads only what is missing. An answer that is being written is an ordinary row with the status `Working` and a growing text. It keeps its ID when it is done.

`client.connection()` is a value of the same kind and says whether Machine is reachable.

## Actor

Actions are plain methods such as `create_dialog`, `send`, `cancel`, `retry`, `set_model` and `sign_in`. [The schema](../../schema/meissa.yaml) lists all of them and all tables, and the methods are generated from it. `actor.run(request)` takes any request. Only Machine changes data, so an action goes there and returns after its rows have arrived in the storage. Without a connection it fails and nothing is sent. If the connection breaks before the reply, the action may have run, and the client never repeats it by itself.

## How it works

One task owns the connection and the [rows](../store/src/lib.rs), which live in memory. Each open value of `messages` tells it how many rows it needs, and the task loads pages until the newest loaded part is long enough. After a break it connects again, first after 200 ms and then up to every 5 seconds. It names its version, gets the difference and fills the holes that are still shown.

`Channel::Embedded` talks to a Machine in the same process. A connection through Iroh will be one more channel. Programs that follow single events use the raw [MachineClient](../../core/src/socket.rs) instead. The JSON Lines modes do.

## Not done

- **Mini-apps.** They will need raw access, because nobody can write methods for their tables in advance. Raw queries can return the same `Rows`, and `is_complete` is `false` if a table they read is not loaded as a whole.
- **Opening dialogs offline after a restart.** Rows are not saved on the device. A phone will need that, and unsent commands as well.
- **A silent connection.** One that stays open but goes silent is not detected. That matters for a network, not for a local socket.
- **Kotlin bindings.** Whether Android uses this code through UniFFI is decided after a trial.

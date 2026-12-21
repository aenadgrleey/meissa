# Mini-app SDK and CLI

**Design proposal, 2026-12-21.** Nash wants external agents with shell access to be able to operate user-built mini-apps. The commands below illustrate the contract. Meissa does not implement them yet.

An agent builds a meal tracker. A different agent can discover it tomorrow, learn how to log a meal and do so while the tracker is closed. The author writes one action handler. The host supplies the CLI, so neither agent needs a tracker-specific plugin.

## What the mini-app declares

The SDK registers a stable app ID, a version, a projection of app state and a catalog of intents. Each intent declares a stable name, description, argument and result schemas, availability rule, required access, whether it needs a live view, and a handler. Keep these definitions outside the render function. The host derives CLI help and validation from the same descriptions the agent sees.

A button, an approved automation, a voice script and an external CLI request can all invoke `nutrition.addMeal`. They use the same handler and argument rules. Each caller has its own permissions. A user can hide the button, keep the automation, then revoke the external agent's access independently.

| Mode | Target | Example |
| --- | --- | --- |
| Headless | The app and its data on a running Machine | Append a meal, compute the daily total or watch entries change with every view closed. |
| Interactive | One live view on a specific Remote | Highlight a selected meal, open its editor or follow the user's focus while they speak. |

Headless handlers take explicit IDs and values. They can run without rendering a view or starting a voice session. They read permitted projections of the record log and append records for durable changes. A later view reflects the same records. Interactive handlers use the target Remote's layout, selection and view revision. They fail if that view closes. Never redirect a request to whichever device is active next.

## What an external agent sees

Proposed commands for a tracker whose `addMeal` action takes a calorie count:

```sh
meissa apps list --json
meissa apps inspect nutrition --json
meissa apps state nutrition --json
meissa apps invoke nutrition addMeal --calories 450 --request-id meal-42 --json
meissa apps watch nutrition --jsonl
```

`list` returns apps visible to the caller. `inspect` returns the current catalog, schemas, app version and permitted live view references. `state` reads the permitted app state. `invoke` reports the observed effect, an approval request, a queued task ID or a structured error. Reusing a request ID with the same caller, app and arguments must not append a second meal. Reject reuse for a different operation.

To work alongside the user, take a view reference from `inspect` and an item ID and revision from its snapshot. For example:

```sh
meissa apps watch nutrition --view phone-7/view-3 --jsonl
meissa apps invoke nutrition highlightMeal --view phone-7/view-3 --rev 12 --meal-id m42 --json
```

Each watch starts with a snapshot and streams changes as JSON Lines. An interactive snapshot includes visible items, attention when available and current intents. The SDK can expose additional filtered UI state on request. Follow the [revision protocol](voice.md#revision-protocol) for missed updates. Validate the live view, revision and availability at execution. On a conflict, return a fresh snapshot or instructions to read it again. A view revision is local to that view and distinct from the log's ordering.

## Where to enforce the rules

Start with a local CLI client talking to the Machine. Authenticate the caller and scope read, watch and invoke separately. Filter state before it reaches the client, recheck permissions on every effect and end subscriptions on revocation. An agent's ability to launch a shell grants no Meissa permissions by itself.

The CLI accepts named intents and typed arguments. The built-in chat and voice agents continue to use their one `code` tool and call the SDK directly. Both paths obey the same [approval and access rules](priorities.md#first-slice-threads-and-a-home-built-from-blocks). Installing an app or discovering an intent cannot approve new code. Record the caller, operation ID and outcome so a retry or partial failure can be explained.

## First experiment

1. Implement one headless action and one view-only action. Use a generic CLI with no app-specific command handlers. Add a second mini-app without modifying the CLI.
2. With the UI closed, log one meal, retry the request and verify that reopening the tracker shows one entry. Check that the same action from the UI and voice produces equivalent records with different attribution.
3. Open two views. Select an entry on one, reorder the list and verify that a stale command cannot affect either view. Revoke access during a watch and check that updates stop.

The [Blitz socket experiment](../experiments/voice/blitz-agent/README.md) already demonstrates a view snapshot, changes and dispatch. The [voice experiment](../experiments/voice/README.md) demonstrates short SDK programs. Neither provides this CLI or grants external access to Meissa.

[SLOP](https://github.com/devteapot/slop) is a candidate for an optional adapter. Its semantic nodes, subscriptions and actions overlap with this design. Keep the Meissa catalog independent of the tree so a closed app can still run actions. Decide whether to publish a standalone SDK after a second client can use the same contract.

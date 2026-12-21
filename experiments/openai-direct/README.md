# Direct ChatGPT plan probe

Can the Machine send one tool declaration and complete a round trip without Pi, Codex CLI, ACP or MCP?

On 2026-12-21 two live runs passed on macOS with `gpt-6.3-astra`. The first used ChatGPT sign-in in Zen. A separate process reused the saved grant without opening a browser. Both declared just the function `code`. The model sent the expected source, then echoed a fresh random challenge from the tool result exactly. The challenge was generated after the call arrived. The probe compares strings and never executes the submitted JavaScript.

This tests the public request and returned calls. It cannot inspect provider-internal tools. It does not test arbitrary programs, approval, model quality, token rotation after expiry or migration to another executable. This is an experiment, not a change to the Machine architecture.

## Run on macOS

Use `cargo test --locked` offline or `cargo run --locked` for a live probe. Live runs consume ChatGPT plan usage. On first use, approve Meissa in Zen. The probe selects the first visible model in the account catalog and sends two streamed requests with storage disabled. It includes the first output and function result in the second input.

## Reuse on this Mac

The login Keychain holds generic passwords under service `meissa.openai.direct`. Account `host` contains a stable JSON host URN. Account `account` contains one JSON token response plus the issued client ID, verified subject and Unix expiry in seconds. Read both via the macOS Security framework. A different binary may need Keychain approval. Keep these values local to the Machine and out of sync, logs and source control.

The shared auth helper caches the access token in process memory and refreshes within 90 seconds of expiry. Run one process at a time to avoid conflicting token rotations. Before using this in the Machine, serialize refreshes, handle revocation and implement returning sign-in for the saved registration. The probe has no account switcher or sign-out UI.

[Registration](https://developers.openai.com/siwc/token-sharing-open-source/sign-in) · [Models and inference](https://developers.openai.com/siwc/token-sharing-open-source/models-and-inference) · [Account lifecycle](https://developers.openai.com/siwc/token-sharing-open-source/profiles-and-sessions)

# Voice experiments

Two separate macOS prototypes, captured on 2026-12-21. [Design](../../docs/voice.md) · [Research and pricing](../../docs/voice-research.md) · [Replay](code/example/meisa.mp4) · [Audio](code/example/dialog.wav)

The first experiment gives a voice model the current view. The second asks whether a voice model can compose SDK calls. We have yet to combine them in a Meissa Remote. The source, diagrams and fixtures keep the original spelling "Meisa" and Russian utterances to preserve the inputs.

## 1. A shared screen for the user and the agent

[Blitz Agent](blitz-agent/README.md) renders a thermostat from one Dioxus component and one Blitz layout. The GUI and the agent projection see the same revision. The [patched renderer](blitz-agent/dioxus-tui.patch) reads the in-memory surface without opening a terminal. The repository includes the modified [upstream snapshot](https://github.com/JakkuSakura/dioxus-tui/tree/35c9ea58507f3ef75b4cd93f77b8fc28e332fc76) and its [MIT](blitz-agent/vendor/dioxus-tui/LICENSE-MIT) and [Apache](blitz-agent/vendor/dioxus-tui/LICENSE-APACHE) licenses.

[Before](blitz-agent/demo/before.png) · [After](blitz-agent/demo/after.png) · [Frames](blitz-agent/demo/frames.jsonl) · [Snapshots](blitz-agent/demo/tools.jsonl) · [Intents](blitz-agent/src/intents.rs)

- The 70 by 31 grid is grouped into text items with IDs and positions. The independent intent catalog reflects current availability. Stable IDs distinguish two equal temperatures. Anonymous node IDs expire with the node. Color, complex overlap, scrolling and non-text imagery are outside the experiment.
- The first protocol exposes `get_screen`, `get_ui_state` and `dispatch` as distinct tools. The proposed Meissa design puts these capabilities behind the SDK. The thermostat has no script executor.
- A user reported hearing a change to 25 °C without seeing the expected value change. That exchange had no trace to prove which operation occurred. The simulator distinguishes a target from current temperature. Setting the target alone in manual mode leaves the reading unchanged. Ask which value if ambiguous, and verify the intended field before reporting success.
- Speaker output could re-enter the microphone. The macOS experiment uses a single AVAudioEngine with Voice Processing, audio input at 16 kHz and model output at 24 kHz. It stops on failure to enable processing. Test interruption and echo on the actual phone, speaker and headset routes.
- On the development Mac the isolated projection benchmark measured a median of 231 µs and p95 of 270 µs for 1,000 projections of an already resolved layout. This excludes layout, rasterization, transport, inference and playback.

In `blitz-agent/`, run `cargo test --locked` for offline tests and `cargo test --locked projection_cost -- --ignored --nocapture` for the benchmark. `cargo run --locked -- --demo` regenerates the local frames. `cargo run --locked -- --live-check` sends a synthetic utterance to Google. `cargo run --locked -- --live` opens a window and captures the microphone. See the [local instructions](blitz-agent/README.md) for the socket and echo checks.

## 2. One tool for a voice model

[Client and prompt](code/demo.js) · [Interpreter and mock](code/sdk.js) · [Simple diagram](code/meisa.html) · [C4 exploration](code/c4.html) · [Run instructions](code/README.md)

Gemini 4 Live received synthetic Russian speech, a home view with two similar names, an instruction to delegate analysis, and SDK signatures. There was no sample program in its prompt. Each test generated fresh chat IDs. The model could choose only `code`. The executor parsed the source with Acorn and interpreted an allowlisted subset of JavaScript. It did not run arbitrary JavaScript. The chat UI was state in memory.

| Recorded request | Observed first program | Outcome |
| --- | --- | --- |
| [Open settings](code/evidence/1797813270159-simple.jsonl) | `openSettings` | Settings opened. No task. |
| [Ask another agent](code/evidence/1797813250532-spawn.jsonl) | `find`, `spawn` | Correct chat ID. Home stayed open. |
| [Analyze the conversation](code/evidence/1797813232676-auto.jsonl) | `find`, `spawn` | Followed the delegation instruction without the user naming an agent. |
| [Open the chat and delegate](code/evidence/1797813212237-combo.jsonl) | `find`, `openChat`, `spawn` | Opened Dima's chat and passed that ID to the mock. |

Each of the four final runs used one tool call and passed on the first try. For the last three, the mock selected a canned result by ID and waited 5.5 seconds. The details "Friday" and "Omsk" arrived only with the result. The second spoken reply included both. Each scenario ran once. This tests orchestration and transport. It says nothing about the quality of a worker's analysis or spontaneous use of delegation without instructions.

In the [combined trace](code/example/events.jsonl), times start before the socket is ready. At 9.568 s the script arrived, at 9.577 s the host returned a task ID, at 14.082 s the first reply ended, at 15.079 s the result was injected and at 19.439 s the second turn ended. The first interval includes the spoken request. It is not model latency. The video reconstructs these events with original audio. The UI is a visualization of the log.

### Earlier runs with a real worker

The first worker timed out after [20 seconds](code/evidence/1797813076449-combo.jsonl). Two calls returned HTTP 503 for [explicit](code/evidence/1797813118201-spawn.jsonl) and [implicit](code/evidence/1797813139982-auto.jsonl) delegation. The model retried, and a one-task cap prevented a second launch. A [Flash Lite run](code/evidence/1797813144228-combo.jsonl) tried to print the messages with an unsupported console call. The [control](code/evidence/1797813111220-simple.jsonl) did not require a worker.

These are historical traces. The supplied client uses the mock only. Real child completion remains unverified. In a product, return structured errors and enforce idempotency for each operation. A one-task cap cannot handle normal concurrent work.

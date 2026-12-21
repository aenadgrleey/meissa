# Voice to SDK

[Experiment results](../README.md) · [Russian instructions](README.ru.md) · [Recorded example](example/events.jsonl)

Run commands from this directory. Node.js 22 or newer is required. Use `npm ci --ignore-scripts && npm test` for the local interpreter tests and the offline replay of the recorded scripts. Tests do not call a model.

For a fresh model run on macOS, install ffmpeg and the Milena speech voice. `node demo.js combo` sends synthetic audio and test context to Gemini 4 Live. `npm start` runs all four cases. Each session consumes API quota. No microphone or real child agent is involved. The client reads GEMINI_API_KEY or GOOGLE_API_KEY, then the existing macOS Keychain item for blitz-agent.gemini-live. Never put credentials in this directory.

The original [audio edit](example/dialog.wav) shortens pauses. The [video](example/meisa.mp4) keeps the delay. `bash replay.sh` uses Swift, AppKit and ffmpeg on macOS to rebuild it in `runs/replay/meissa.mp4` from the bundled request, replies and log. The renderer is specific to this recording. It uses the known reply durations to approximate playback start from turn completion. It is not a generic live UI.

New traces and generated replay files stay in the ignored `runs/` folder. The curated [evidence](evidence/) contains only synthetic cases. The SDK uses a deliberately limited interpreter. It validates syntax before executing, but a runtime error after an effect does not roll the effect back.

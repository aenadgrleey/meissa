# Voice research and cost assumptions

Research snapshot, 2026-12-21. See [the proposed interaction](voice.md) and [the experiments](../experiments/voice/README.md). Model names, rates and provider limits can change. Only Gemini 4 Live handled speech in our tests.

## What to borrow

- [Google's explanation of the shift away from Conversational Actions](https://developers.googleblog.com/en/helping-developers-create-meaningful-voice-interactions-with-android/) reports demand for voice inside familiar apps and for reuse of Android work. [Apple App Intents](https://developer.apple.com/documentation/appintents) and [Alan's SDK](https://alan.app/docs/_static/pdf/alan-cheatsheet.pdf) show how to name actions independently of the visible UI. Meissa can reuse the same SDK for chat, mini-apps and voice.
- The small formative study in [Geno](https://toby.li/files/Sarmah_Geno_UIST2020.pdf) found all five participants struggled to add voice to an existing app in an hour. [Research on speech in public](https://www.asarif.com/pub/Pandey_CHI2021_Silent_Speech_Acceptability.pdf) highlights privacy and social constraints. Neither study measures demand for Meissa. Test whether discoverable commands, easy switching and multi-step requests justify voice. A tap is a strong baseline.
- [AG-UI](https://www.copilotkit.ai/blog/ag-ui-1.0) models state changes, tool events and interruptions. [Cloudflare Code Mode](https://developers.cloudflare.com/agents/tools/codemode/) combines tools behind one program. The former addresses how state reaches an agent, the latter how the agent composes effects. We can test both ideas on one block without adopting either framework.
- [OpenAI's chess demo](https://github.com/openai/realtime-voice-component/blob/332285bf41f321353b63ad6d79ac2cab0059a13a/demo/src/demos/chess/controller.ts#L142-L189) updates a board separately from requesting speech. [Interactive Website Navigator](https://github.com/myned-ai/interactive-website-navigator/blob/19c734f108e5a8dce11096a80eb30e405342edd0/server/src/agents/gemini/sample_agent.py#L821-L878) separates context updates from user turns. This matters when the user taps while the model is talking.
- A text projection omits images and can miss occlusion and scrolling. Prefer shared app state plus the actual rendered range for our own views. Keep the option to ask for a selected visual region when it carries information absent from text. Do not assume a second terminal rendering is required.

## Provider choices

| Candidate | How it fits | What to check |
| --- | --- | --- |
| [Gemini 4 Live](https://aistudio.google.com/docs/models/gemini-4-live) | Real audio and a direct `code` call in the prototype | Default minimal thinking with a blocking tool. [Higher thinking settings](https://aistudio.google.com/docs/live-api/tools#async-function-calling) require non-blocking declarations. Retest ordering and latency before switching. |
| [Gemini Live 1 and Duplex 1](https://blog.google/innovation-and-ai/models-and-research/gemini-models/gemini-live-duplex-1/) | Google now recommends Live 1 for production. Duplex 1 targets simultaneous listening and speaking. | [Duplex input constraints](https://aistudio.google.com/docs/models/gemini-live-duplex-1) matter for injecting silent text mid-session. Verify Russian speech and state delivery first. |
| [GPT-Realtime 2.1](https://developers.openai.com/api/docs/models/gpt-realtime-2.1) | Direct tool calls. [Conversation events](https://developers.openai.com/api/docs/guides/realtime-conversations) separate adding context from asking for output. | Adapt event formats, audio, cancellation and tool results. A model-name substitution is insufficient. |
| [GPT-Live 1.2](https://developers.openai.com/api/docs/guides/live-delegation) | Full duplex. With client delegation the Machine runs its choice of agent. It assembles the request from transcripts and state. | The backend writes the script. The live model delegates. This split would test a different question from the direct Gemini test. [Session charges](https://developers.openai.com/api/docs/models/gpt-live-1.2) were $0.05/min audio or $0.07/min with video, plus backend usage. |
| [Soniox Omnio](https://docs.soniox.com/omnio/state) | A named state update need not trigger speech. | Test replacing state, signaling a task result, and generating a valid script. |
| [Eleven Realtime Max](https://elevenlabs.io/docs/overview/capabilities/eleven-realtime) | OpenAI-compatible Realtime interface. [ElevenAgents contextual updates](https://elevenlabs.io/docs/eleven-agents/customization/events/client-to-server-events) are a related design. | Verify which events work on the specific API. Do not assume feature parity with the hosted agent product. |

A speech recognition pipeline feeding the existing text harness and streaming speech synthesis is another baseline. It keeps the text model in charge but requires the host to coordinate interruptions, recognition errors and speech timing. A self-hosted version needs measurements on the target hardware. We did not test one.

### What the benchmarks measure

In the [Artificial Analysis comparison](https://artificialanalysis.ai/speech-to-speech/), Gemini 4 Live High scored 75.0% on τ-Voice 2.0, GPT-Live-1 with Astra medium 74.5%, Eleven Realtime v1 Max 47.6% and GPT-Realtime-2.1 High 45.7%. The GPT-Live result uses the older 1 model with a separate backend, not 1.2. The English support tasks check final state across three domains. The configurations differ, including delegation instructions. [Google's own evaluation](https://blog.google/innovation-and-ai/models-and-research/gemini-models/gemini-4-live-gemini-4-live-translate/) reported 79.6% with high thinking. Keep the two evaluations separate.

These numbers do not establish equivalence with any text model. The relevant local test asks whether the model generates an allowed program in Russian, passes the right ID, recovers from stale context and reports the actual effect. Neither the four examples nor an English leaderboard predicts production reliability.

## Gemini 4 Live economics

Google [released the API model on December 2, 2026](https://aistudio.google.com/docs/changelog#12-02-2026). [Model pricing](https://aistudio.google.com/docs/models/gemini-4-live#pricing) lists free input and output on the Free Tier. [Rate limits](https://aistudio.google.com/docs/rate-limits#gemini-4-live) list 65,000 tokens per minute for the standard free tier. Check [the actual project](https://aistudio.google.com/rate-limit) before planning capacity. No end date for the free offer was listed. This is neither a guarantee about future terms nor a statement about the billing status of the test key.

Use synthetic data for experiments. Google's [unpaid service terms](https://aistudio.google.com/docs/terms#unpaid-services) describe product improvement and possible human review, with different data-use terms for the EEA, Switzerland and the UK. Check the applicable project, territory and service before sending personal data. Meissa's own encryption does not hide input from the chosen inference provider.

Paid rates per million tokens in USD at the time of this note are $0.75 for text input, $3 for audio input, $1 for visual input, $4.50 for text output and $12 for audio output. Google gives rounded audio equivalents of $0.005 per input minute and $0.018 per output minute.

**History is the expensive part.** [Google's billing guide](https://aistudio.google.com/docs/live-api/best-practices#pricing-billing) describes charging the retained context again on each turn, including prior native audio. Listening time includes silence. Optional transcription adds text output charges. A small diff avoids sending the full screen again but the old context can still be billed. A verbose text representation can cost more than a compact visual input.

### Worked example, not a measured bill

Take a fresh five-minute connection with ten exchanges. Each exchange adds 30 seconds of microphone input, ten seconds of model speech and 100 text input tokens. The initial prompt and SDK consume 1,000 text tokens. Assume the whole history fits, 25 audio tokens per second, no extra tool turns and no compression.

| Component | Billed quantity over ten turns | USD |
| --- | --- | ---: |
| Incoming audio and replayed history | 25 × (30 × 55 + 10 × 45) = 52,500 tokens | 0.1575 |
| New spoken replies | 25 × 10 × 10 = 2,500 tokens | 0.0300 |
| Prompt and accumulated text | 1,000 × 10 + 100 × 55 = 15,500 tokens | 0.011625 |
| Total | One short session | 0.199125 |

The factors 55 and 45 are the sums of 1 through 10 and 0 through 9. New audio answers are charged as output once, then as retained input on later turns. One such session per day for 30 days comes to about $6. Excluded are tool output, additional model turns, thinking, transcription, paid tools and workers. The demo enables both transcriptions. Its logs did not retain token usage.

For the next test, record per-turn usage by type, wall time, first audio, first valid effect, interruptions, retries and task outcome. Compare bounded history with fresh sessions rebuilt from records, then compare text diffs with screen video under the same workload. Test compression against references like "the second one we saw earlier". Report cost per successful task and time to a verified change.

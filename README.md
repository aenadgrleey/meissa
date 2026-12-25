<p align="center">
  <img src="assets/icon.png" width="112" alt="Meissa icon: a golden star">
</p>

<h1 align="center">Meissa</h1>

<p align="center">
  A small, proactive personal agent you shape yourself.<br>
  It sees all your data, does the work, and shows you only as much as you need.
</p>

<p align="center">
  <a href="docs/architecture.md">Architecture</a> ·
  <a href="docs/glossary.md">Glossary</a> ·
  <a href="docs/priorities.md">Priorities</a> ·
  <a href="docs/research.md">Research notes</a> ·
  <a href="docs/voice.md">Voice mode experiments</a> ·
  <a href="LICENSE">Apache-2.0</a>
</p>

---

## Less app, more agent

Meissa is meant to be the one AI app you live in: every conversation with any model, your daily tasks, and an agent that works for you. Today's open personal agents have no real mobile app, and they keep growing settings, panels, plugins and modes until they are hard to use. Meissa goes the other way: a proper phone app, as little product as possible, and the agent does the rest.

- **Works with your subscriptions.** Bring your own key or AI subscription. You pay your provider directly, Meissa adds no markup.
- **Any model.** Ask different models about different things, in one place, with the same data behind them.
- **Mobile first.** The phone is the main way to use it. Everything else follows the phone.
- **Almost always running.** The agent lives on your own computer. Instead of copying your data somewhere else, you give it your own files and tools and work together. When the computer sleeps, the agent waits. How available it is stays your call.
- **Yours to change.** Open source. Rebuild it around how you work, or fork it and live on your fork. No vendor's vision of an assistant, no single model provider.
- **The agent does the work.** It has access to all your data and acts on it. You ask, it does. It also acts before you ask.
- **The interface is built on demand.** There are no fixed screens beyond the chat. When you need to see or control something, the agent builds that view, as small or as detailed as you want: a chart in a reply, a tracker you keep, a button.
- **Your own tools.** You and the agent build the things you use together, on your data. Nobody ships them to you.
- **Proactive instead of crowded.** The agent knows what it can build, so it offers the right tool when it sees a pattern ("you log expenses often, want a tracker?"). That replaces menus full of features you might need one day.
- **All your data in one place.** What you say in chat, what the tools record, and what the agent imports from other services land in one database. Messages are data like any other: the agent searches them the same way it reads a tracker. It keeps no separate memory note about you. The more it sees, the less you have to type.

## Try Meissa locally

Run `cargo run --locked -p meissa -- --machine` in one terminal. In another, run `cargo run --locked -p meissa -- --tui`. See the [CLI guide](cli/README.md) for setup and [JSON Lines](docs/cli.md#programmatic-clients) for scripts.

## How it is built

Two parts that talk to each other directly. Details in [architecture.md](docs/architecture.md).

- **Machine**: the agent. Runs on your own computer and uses your AI provider. It holds all your data. You can have several.
- **Remote**: the app you look at. Phone, tablet, desktop or terminal. The planned phone app keeps recent and opened dialogs on the device, works offline and connects to your Machine. No server of ours stores your data.

## License

Apache-2.0. See [LICENSE](LICENSE).

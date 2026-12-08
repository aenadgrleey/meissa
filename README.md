# Sherlock

<img src="assets/icon.png" width="96" alt="Sherlock icon: a bent briar pipe">

A local-first, proactive personal assistant. You talk to it in chat, it turns what you say into facts, and it nudges you by comparing those facts against a plan.

Built for one user first (the author), open source, English-first. It becomes a product only if it earns it.

## Core idea: a log, not a diary

- Every message becomes an append-only fact with a timestamp and its source text. The log is the source of truth.
- Memory is a derived view: summaries generated at a point in time from many facts, citing the entries they came from. They are disposable and can be rebuilt.
- Corrections are new facts that point at old ones. Nothing is edited in place.
- Summaries are layered (day, week, month) to keep cost bounded, and every layer stays rebuildable from raw facts.
- Better models upgrade old memory for free: re-summarize the same log.

## Status

Idea stage. See [docs/brief.md](docs/brief.md) for the original product brief.

## License

Open source. License to be chosen before the first outside contribution.

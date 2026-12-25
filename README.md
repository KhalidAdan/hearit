# hearit

**The key that speaks.** Select something — anything, anywhere — press
F10, and the words are read aloud. Local synthesis, no cloud, no account,
no window: just a key and a small pill with an off switch.

sayit's sibling, mirrored: sayit is the key that listens (you talk, it
types); hearit is the key that speaks (you point, it reads).

- [docs/north-star.md](docs/north-star.md) — why it exists and what it refuses to be
- [docs/architecture.md](docs/architecture.md) — how it sits in the machine
- [docs/sidecar.md](docs/sidecar.md) — the voice, and how it is kept

## Install

1. **The app** — run `hearit_x.y.z_x64-setup.exe` from
   [Releases](https://github.com/KhalidAdan/hearit/releases). Updates
   after that are automatic and tiny.
2. **The voice** — right-click hearit in the tray and pick **Install the
   voice…**. It fetches about 5 GB, once, and takes 7.5 GB of disk. If the
   download breaks, pick it again and it carries on from where it stopped.

It wants an NVIDIA card (RTX 20 series or newer). Without one the voice
still works, but slower than you'd listen.

Then: select text anywhere, press **F10**. Press again on nothing to
stop; the pill's ✕ also stops; a new selection wins instantly.

## Dev

```
cargo run
cargo test
```

One Rust process, drawn with [RUNE](https://github.com/anomalyco/rune);
no web view, no Node. To install the voice for a repo build:

```
powershell -ExecutionPolicy Bypass -File caramel\setup.ps1 -To sidecar\caramel
```

Dead air per take is logged to the console and to `dead-air-log.csv` in
the app config dir — that file is the project's conscience.

## Credits

The voice is [Caramel-2](https://huggingface.co/naklecha/caramel-2) by
[Cloudy](https://cloudy.so), in
[sparerlemming's Windows port](https://huggingface.co/sparerlemming/caramel-2-windows),
under Apache 2.0 (`caramel/LICENSE`, `caramel/NOTICE`).

# The sidecar — Caramel-2 behind the boundary

hearit talks to its voice model the way sayit talks to its own engine: a
child process on localhost, started at boot, warmed before first use,
killed at exit. Never linked against. The model may stay a black box; the
plumbing may not.

## The pick: Caramel-2

[Caramel-2](https://huggingface.co/naklecha/caramel-2) by
[Cloudy](https://cloudy.so) — a conversational English voice, 48 kHz, one
woman and one man, Apache 2.0. The original runs on Apple Silicon only;
[sparerlemming's port](https://huggingface.co/sparerlemming/caramel-2-windows)
is the same model in PyTorch, for Windows and NVIDIA.

Until v0.2.5 the voice was Kokoro, a Rust exe. Caramel-2 sounds far more
like a person, and costs a private Python to run.

Two folders, on purpose:

```
caramel\                 ships with hearit, a few hundred KB
  server.py              the endpoint, ours
  caramel_torch.py       the port, unmodified
  requirements.txt       every Python package, pinned and hashed
  setup.ps1              fetches everything below
  LICENSE, NOTICE        Apache 2.0, and the credit it asks for

sidecar\caramel\         installed once, 7.5 GB
  python\                a private Python 3.12 with PyTorch (CUDA 12.8)
  weights\               the model, at one exact revision
```

The app updates weekly and silently; the voice is bought once.

## Installing it

**Install the voice…** in the tray runs `setup.ps1` in a window of its
own. Every download is checked against a hash that ships with hearit, a
broken download carries on from where it stopped, and the big file goes
last, so an unfinished install never looks finished.

`paths.rs` looks for a `sidecar` folder next to hearit.exe, then in the
folders above it (a repo build finds the repo's). If it has to make one
and may not write there, it uses `%LOCALAPPDATA%\hearit` instead. The
`HEARIT_VOICE` environment variable overrides all of that.

Uninstalling hearit leaves the voice behind. Delete the folder by hand.

## The endpoint

`POST /v1/audio/speech` with `{"input": "…", "voice": "caramel-2-female"}`
answers with raw 16-bit little-endian mono at 48 kHz, in chunks of 320 ms,
sent while the model is still making the rest. The port opens only once
the model is loaded, so a refused connection means "still waking".

It serves one request at a time: there is one voice, and one card. When
hearit hangs up — stop, or a newer selection — the next chunk fails to
send and the server drops the sentence there.

RTX 20 cards can't run Caramel-2's own number format (bf16) at full
speed, so on those the server uses fp16. Transcripts of both came out
the same.

## What it needs from the text

Learned by transcribing what it said (friction #7–#9):

- **Numbers as words.** `numbers.rs` spells them out.
- **Short pieces.** Long text is where it makes most of its mistakes, so
  `sentences.rs` sends one sentence at a time and carves very long ones.
- **No opening bracket.** It reads "(whispering) …" as an instruction, so
  the server drops leading brackets and keeps the words.

## Warmup

`sidecar.rs` probes with a throwaway sentence, once a second, until the
first answer. A second one follows at full speed and measures the pace:
seconds of voice made per second. `engine.log` has the number:

```
engine warm in 9.8s — makes 2.4s of voice per second
```

If the pace comfortably beats your listening speed, sentences play while
they are still being made. If not, each is finished first.

## The engine has a metabolism (sayit's, ported)

After `idle_minutes` of idle (settings.json, default 5, 0 = never) the
coordinator kills the engine and its VRAM comes home. A press from sleep
still grabs instantly while the engine wakes, and the take waits for it:
that costs around ten seconds, where Kokoro took one or two. If that
grates, raise `idle_minutes`. The tray's "Free VRAM" is the manual
version of the same path. The key always works; the user manages nothing.

## The engine cannot outlive hearit (added 2026-08-02)

Ported from sayit the day idle sidecars starved a nightly Ollama job
into 5-minute timeouts (WDDM paged the VRAM overflow to system RAM;
prompt processing fell ~250×, invisibly). Three layers:

- every engine is assigned to a Windows **job object** with
  `KILL_ON_JOB_CLOSE` — if hearit dies for ANY reason (crash, Task
  Manager, dev-run teardown), the OS kills the engine with it;
- at boot, hearit **reaps stale** engines: processes running exactly our
  own `python.exe`, by full path. Anybody else's Python is left alone;
- a named mutex makes hearit **single-instance**, so two app launches
  (installed autostart + a dev run) can't start two engines.

## When something goes wrong

If the voice can't start, hearit still boots: the tray tooltip says why,
and the next press tries again. Every engine event (boot, start with pid,
warm, sleep, death with exit status, update) is appended to `engine.log`
in the app config dir, next to `dead-air-log.csv`, and the last engine's
own output is kept as `voice.log`. An installer-launched hearit has no
console — the 2026-08-04 wake failure taught us that a tooltip and a
silent pill are not a diagnosis.

# Architecture — how hearit sits in the machine

One diagram, kept honest: if the code and this drawing disagree, one of
them is a bug. See the north star for why the shape is this way.

```mermaid
flowchart TD
    subgraph HW["Hardware"]
        KB[Keyboard]
        GPU["RTX 2070 (CUDA)"]
        SPK[Speakers]
    end

    subgraph OS["Windows"]
        HOTAPI["Global hotkey API"]
        CLIP[Clipboard]
        FOCUS["Whatever app has focus"]
        WASAPI["Audio (WASAPI)"]
    end

    subgraph APP["hearit process (Rust, drawn with RUNE)"]
        HOT[hotkey.rs]
        COORD["coordinator.rs (decides)"]
        MAIN["main.rs (does)"]
        GRB[grab.rs]
        TEXT["normalize · numbers · sentences"]
        SYN["synth.rs · stretch.rs"]
        SPK2[speak.rs]
        PILL["pill.rs (dot-matrix overlay)"]
        SIDE[sidecar.rs]
    end

    subgraph EXT["Sidecar process"]
        CARAMEL["caramel/server.py (Caramel-2)"]
    end

    subgraph DISK["Disk"]
        MODEL["sidecar/caramel (Python, PyTorch, weights)"]
        GAPLOG["dead-air-log.csv"]
    end

    KB --> HOTAPI --> HOT
    HOT -- "Pressed (ms stamp)" --> COORD
    COORD -- "effects: Grab, Speak, Silence, Pill, …" --> MAIN
    MAIN --> GRB
    GRB -- "Ctrl+C, borrowed copy, restored" --> CLIP --> FOCUS
    GRB -- "Grabbed" --> COORD
    COORD --- TEXT
    MAIN --> SYN
    SYN -- "one sentence at a time over localhost HTTP" --> CARAMEL
    CARAMEL -.-> GPU
    MODEL --> CARAMEL
    MAIN --> SIDE
    SIDE -- "start / warm up / kill" --> CARAMEL
    SYN -- "samples" --> SPK2 --> WASAPI --> SPK
    SPK2 -- "band heights ~30Hz (FFT of playing audio)" --> PILL
    SPK2 -- "Started / Finished" --> COORD
    MAIN -- "dead air per take" --> GAPLOG
```

Three sentences that summarize the whole design:

1. **The coordinator decides, main.rs does, the sidecar thinks.**
   coordinator.rs is pure: events and the time go in, effects come out,
   which is why its whole grammar is tested without a keyboard, a speaker
   or a clock.
2. The four pipeline stages (hotkey → grab → synthesize → play) never
   talk to each other — each reports to the coordinator as an event, and
   each can be replaced without the others noticing. The unit is the
   sentence: dead air is measured against the first one only.
3. Everything stays on this machine: the model is a child process on
   localhost, the selection dies with the take, and the only artifacts
   are sound in the air and a row in dead-air-log.csv.

## Cancellation, because a reader you can't stop is an alarm

Every take has a number, and there is one place audio waits to be played:
the queue in `speak.rs`. The queue knows whose audio it holds.

- **Stopping empties the queue.** The audio thread takes ~5ms at a time
  from it, so that is how long a stopped voice can linger.
- **Audio for any other take is refused**, under the same lock. A sentence
  still being made when you press stop has nowhere to go.
- **The request is dropped too**, which closes the connection, which is
  how the sidecar knows to stop working on it. The next take isn't kept
  waiting behind a sentence nobody wants.

## Numbers become words here

Caramel-2 reads digits badly (friction #7), so the text goes through
three small passes first, all pure: `normalize.rs` (the friction list's
rules), `numbers.rs` (every number spelled out), `sentences.rs` (pieces
short enough to be read well). The order matters: dotted abbreviations
and decimal points must be gone before anything looks for sentence ends.

## Playing it while it is still being made

The sidecar sends audio as it makes it, and the warmup measures its pace:
seconds of voice made per second. A machine comfortably faster than you
listen plays at once. A slower one gets a head start, just long enough
that you never catch up with it (`head_start` in main.rs). A voice that
stops to breathe mid-word is worse than one that starts a moment later.

The model has no speed setting. `stretch.rs` changes the tempo afterwards
and leaves the pitch alone.

## The pill is honest

Every sample that leaves for the speaker is also sent to a monitor thread,
which runs a 2048-point FFT over the newest slice ~30×/s, folds the result
into 32 log-spaced speech bands (80Hz–5kHz) and quantizes to 6 rows with
hysteresis. The pill draws those heights and nothing else — what you see
pulsing is what the speaker is playing, at cell resolution. Design
decisions for the grid (rows, bands, colors, max-not-mean, no peak hold)
are locked per the spectrum-grid handoff notes in the pill prototypes.

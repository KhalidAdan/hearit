"""Records the opening every sentence carries on from (see OPENING in server.py).

    python caramel/make_opening.py --weights sidecar/caramel/weights

Writes opening.safetensors: for each voice, the opening as the model's own audio
patches (160 ms each), ending in the silence before the next word. Run it again
only when OPENING changes, and listen to the .wav files it leaves beside it.
"""

import argparse
from pathlib import Path

import numpy as np
import soundfile
import torch
from safetensors.torch import save_file

import caramel_torch as caramel
from server import OPENING, SCHEDULE, STEPS, pick_device

QUIET = 0.01


def record(engine: caramel.CaramelEngine, voice: str) -> tuple[torch.Tensor, np.ndarray]:
    """The first take that begins and ends in silence."""
    for seed in range(1, 100):
        patches = list(engine._patches(OPENING, voice, seed, STEPS, "normal", SCHEDULE))
        sound = engine.vocoder.decode(torch.cat(patches, dim=1))
        patch = caramel.SAMPLE_RATE * 160 // 1000
        if np.abs(sound[:patch]).max() < QUIET and np.abs(sound[-patch:]).max() < QUIET:
            return torch.stack(patches).float().cpu(), sound
    raise SystemExit(f"{voice} never said it cleanly")


def main():
    options = argparse.ArgumentParser()
    options.add_argument("--weights", required=True)
    engine = caramel.CaramelEngine(options.parse_args().weights, pick_device())
    here = Path(__file__).parent
    openings = {}
    for voice in caramel.VOICES:
        openings[voice], sound = record(engine, voice)
        soundfile.write(here / f"opening-{voice}.wav", sound, caramel.SAMPLE_RATE)
    save_file(openings, here / "opening.safetensors")


if __name__ == "__main__":
    main()

"""hearit's voice: Caramel-2 behind one localhost endpoint.

    POST /v1/audio/speech   {"input": "Some text.", "voice": "caramel-2-female"}

The answer is raw 16-bit little-endian mono at 48 kHz, sent while the model is
still making it. hearit starts this at boot, and the port only opens once the
model is loaded, so a refused connection means "still waking".
"""

import argparse
import json
import re
from http.server import BaseHTTPRequestHandler, HTTPServer

import numpy as np
import torch

import caramel_torch as caramel

# The streamed voice comes out about 8 dB quieter than a finished recording.
# This is as much of that as its loudest peaks have room for.
GAIN = 1.7


def pick_device() -> str:
    """The graphics card if there is one, in the number format it runs best."""
    if not torch.cuda.is_available():
        caramel.BF16 = torch.float32
        return "cpu"
    if not torch.cuda.is_bf16_supported(including_emulation=False):
        # Caramel-2 ships as bf16, which cards before the RTX 30 series can only
        # imitate, slowly. Plain half precision sounds the same, at full speed.
        caramel.BF16 = torch.float16
    return "cuda"


def speakable(text: str) -> str:
    # The model reads an opening bracket as stage directions ("(whispering) ...")
    # and swallows everything inside it. An aside is still text to read.
    return re.sub(r"^[\s(\[{]+", "", text)


def pcm(samples: np.ndarray) -> bytes:
    return (np.clip(samples * GAIN, -1.0, 1.0) * 32767).astype("<i2").tobytes()


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    engine: caramel.CaramelEngine

    def do_POST(self):
        request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        text = speakable(request["input"])
        if not text or request["voice"] not in self.engine.voices:
            self.send_error(400)
            return
        self.send_response(200)
        self.send_header("Content-Type", "audio/pcm")
        self.send_header("Transfer-Encoding", "chunked")
        self.send_header("Connection", "close")
        self.end_headers()
        try:
            for samples in self.engine.stream(text, request["voice"]):
                self.send_chunk(pcm(samples))
            self.send_chunk(b"")
        except ConnectionError:
            # A newer selection won. Stop here, so it isn't kept waiting.
            pass

    def send_chunk(self, data: bytes):
        self.wfile.write(b"%x\r\n%b\r\n" % (len(data), data))

    def log_message(self, *_):
        pass


def main():
    options = argparse.ArgumentParser()
    options.add_argument("--weights", required=True)
    options.add_argument("--port", type=int, required=True)
    options = options.parse_args()

    device = pick_device()
    Handler.engine = caramel.CaramelEngine(options.weights, device)
    name = torch.cuda.get_device_name() if device == "cuda" else "no NVIDIA card, so slowly"
    print(f"Caramel-2 on {device} ({name}), {caramel.BF16}", flush=True)
    # One request at a time, on purpose: there is one voice, and one card.
    HTTPServer(("127.0.0.1", options.port), Handler).serve_forever()


if __name__ == "__main__":
    main()

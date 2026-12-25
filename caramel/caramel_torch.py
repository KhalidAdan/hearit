"""Caramel-2: text to speech, ported from Apple MLX to PyTorch (CUDA, or CPU as a slow fallback).

A line-by-line translation of the original caramel.py (naklecha/caramel-2, Apache-2.0, by Cloudy, https://cloudy.so).
Modified file (Apache-2.0 section 4(b)): this is a port of that code to PyTorch, made in December 2026; see below.
Weight names and the load-time q/k/v and gate/up fusion are kept, so the original
safetensors files load strictly (every key used, none missing).

Differences from the MLX original, on purpose:
  * mx.compile is replaced by plain eager PyTorch (optionally CUDA graphs, see --no-graphs).
  * The KV-cache step attends to cache[:pos+1] instead of the whole cache with a -1e9 mask.
    The masked entries get exactly zero weight in both, so the result is the same.
  * Noise comes from torch.Generator (seed, seed+1, ... per candidate as in the original),
    so a given --seed does not give the same audio as the same seed on a Mac.
  * The ffmpeg libopus "voice conditioning" round trip is done with libsndfile's Opus
    encoder through soundfile (ffmpeg is not used). See _opus_roundtrip.
"""

import argparse
import io
import json
import math
import os
import re
import time
from pathlib import Path
from typing import Dict, Iterator, List, Optional, Tuple

import numpy as np
import pyloudnorm as pyln
import soundfile as sf
import torch
import torch.nn as nn
import torch.nn.functional as F
from safetensors.torch import load_file
from scipy import ndimage, signal
from tokenizers import Tokenizer

ROOT = Path(__file__).resolve().parent


def _find_weights() -> Path:
    env = os.environ.get("CARAMEL_WEIGHTS")
    if env:
        return Path(env)
    for cand in (ROOT, ROOT / "weights", ROOT.parent / "weights"):
        if (cand / "model.safetensors").exists():
            return cand
    return ROOT.parent / "weights"


WEIGHTS = _find_weights()
OUT_DIR = ROOT / "generations"
VOICES = ("caramel-2-female", "caramel-2-male")
STYLES = {
    "normal": "",
    "thinking": "thoughtful and warm, speaking clearly with little pauses",
    "happy": "warm, smiling, cheerful tone",
    "excited": "joyful, warm and animated, speaking clearly at an easy pace",
    "serious": "serious, lower pitched, slow and restrained",
    "shout": "shouting loudly, projecting the voice over a long distance",
}
SCHEDULES = {
    "cosine125_180": ("cosine", 1.25, 1.80),
    "cosine130_185": ("cosine", 1.30, 1.85),
    "linear120_185": ("linear", 1.20, 1.85),
    "flat125": ("flat", 1.25, 1.25),
}
SAMPLE_RATE = 48000

BOS_ID = 1
AUDIO_START_ID = 101
PAUSE_TOKENS = {"<p:200>": 73442, "<p:500>": 73443, "<p:900>": 73444}
PAUSE_RE = re.compile("(" + "|".join(map(re.escape, PAUSE_TOKENS)) + ")")

BF16 = torch.bfloat16


# ---------------------------------------------------------------------------
# Tokenizer
# ---------------------------------------------------------------------------

class CaramelTokenizer:
    def __init__(self, path: Path):
        self._tok = Tokenizer.from_file(str(path))

    def encode(self, text: str) -> List[int]:
        text = re.sub(r"\s+", " ", text.strip())
        if not text:
            raise ValueError("Input text cannot be empty.")
        ids = [BOS_ID]
        for chunk in PAUSE_RE.split(text):
            if chunk in PAUSE_TOKENS:
                ids.append(PAUSE_TOKENS[chunk])
            elif chunk.strip():
                ids.extend(self._tok.encode(chunk.strip(), add_special_tokens=False).ids)
        return ids


# ---------------------------------------------------------------------------
# Caramel-2 Transformer Backbone
# ---------------------------------------------------------------------------

def _rotate_half(x: torch.Tensor) -> torch.Tensor:
    half = x.shape[-1] // 2
    return torch.cat([-x[..., half:], x[..., :half]], dim=-1)


def _apply_rope(q, k, cos, sin):
    dtype = q.dtype
    qf, kf = q.float(), k.float()
    return ((qf * cos) + (_rotate_half(qf) * sin)).to(dtype), ((kf * cos) + (_rotate_half(kf) * sin)).to(dtype)


def _silu(x: torch.Tensor) -> torch.Tensor:
    # mlx.nn.silu is x * sigmoid(x), two rounded ops in bf16; kept the same.
    return x * torch.sigmoid(x)


def _rms_norm(x: torch.Tensor, w: torch.Tensor, eps: float) -> torch.Tensor:
    # mx.fast.rms_norm: normalise in float32, cast to the output dtype, then scale by the weight.
    xf = x.float()
    y = xf * torch.rsqrt(xf.pow(2).mean(dim=-1, keepdim=True) + eps)
    return y.to(x.dtype) * w


class RMSNorm(nn.Module):
    def __init__(self, dim: int, eps: float):
        super().__init__()
        self.weight = nn.Parameter(torch.ones(dim))
        self.eps = eps

    def forward(self, x):
        return _rms_norm(x, self.weight, self.eps)


class RotaryTable:
    def __init__(self, head_dim: int, theta: float, max_pos: int, orig_max_pos: int,
                 short_factor: List[float], long_factor: List[float], cache_len: int):
        scale = max_pos / orig_max_pos
        factor = math.sqrt(1.0 + math.log(scale) / math.log(orig_max_pos))
        inv_freq = 1.0 / (theta ** (np.arange(0, head_dim, 2, dtype=np.float32) / head_dim))
        ext = np.array(long_factor if max_pos > orig_max_pos else short_factor, dtype=np.float32)
        freqs = np.outer(np.arange(cache_len, dtype=np.float32), 1.0 / ext) * inv_freq
        angles = np.concatenate([freqs, freqs], axis=-1)
        self._cos_np = (np.cos(angles) * factor).astype(np.float32)
        self._sin_np = (np.sin(angles) * factor).astype(np.float32)
        self.to("cpu")

    def to(self, device):
        self.cos = torch.from_numpy(self._cos_np).to(device)
        self.sin = torch.from_numpy(self._sin_np).to(device)
        return self

    def slice(self, length: int, offset: int = 0):
        return self.cos[offset:offset + length], self.sin[offset:offset + length]

    def at(self, pos: int):
        return self.cos[pos][None, None, None, :], self.sin[pos][None, None, None, :]


_GQA_OK = True


def _sdpa(q, k, v, scale: float, mask=None):
    """scaled_dot_product_attention with MLX's grouped-query layout (query head h uses kv head h // rep)."""
    global _GQA_OK
    if q.shape[1] != k.shape[1]:
        if _GQA_OK:
            try:
                return F.scaled_dot_product_attention(q, k, v, attn_mask=mask, scale=scale, enable_gqa=True)
            except (TypeError, RuntimeError):
                _GQA_OK = False
        rep = q.shape[1] // k.shape[1]
        k = k.repeat_interleave(rep, dim=1)
        v = v.repeat_interleave(rep, dim=1)
    return F.scaled_dot_product_attention(q, k, v, attn_mask=mask, scale=scale)


class Attention(nn.Module):
    def __init__(self, hidden: int, heads: int, kv_heads: int, head_dim: int):
        super().__init__()
        self.heads = heads
        self.kv_heads = kv_heads
        self.head_dim = head_dim
        self.q_dim = heads * head_dim
        self.kv_dim = kv_heads * head_dim
        self.scale = head_dim ** -0.5
        self.qkv_proj = nn.Linear(hidden, self.q_dim + 2 * self.kv_dim, bias=False)
        self.o_proj = nn.Linear(self.q_dim, hidden, bias=False)

    def forward(self, x, rope, causal: bool, past_kv=None):
        B, L, _ = x.shape
        q, k, v = self.qkv_proj(x).split([self.q_dim, self.kv_dim, self.kv_dim], dim=-1)
        q = q.reshape(B, L, self.heads, self.head_dim).transpose(1, 2)
        k = k.reshape(B, L, self.kv_heads, self.head_dim).transpose(1, 2)
        v = v.reshape(B, L, self.kv_heads, self.head_dim).transpose(1, 2)
        if rope is not None:
            q, k = _apply_rope(q, k, *rope)
        if past_kv is not None:
            k = torch.cat([past_kv[0], k], dim=2)
            v = torch.cat([past_kv[1], v], dim=2)
        mask = None
        if causal and (L > 1 or past_kv is not None):
            # MLX's "causal" mask is aligned bottom-right: query i sits at key position (S - L + i).
            S = k.shape[2]
            qi = torch.arange(S - L, S, device=x.device)[:, None]
            ki = torch.arange(S, device=x.device)[None, :]
            mask = qi >= ki
        out = _sdpa(q, k, v, self.scale, mask)
        return self.o_proj(out.transpose(1, 2).reshape(B, L, self.q_dim)), (k, v)

    def step(self, x, rope, kc, vc, pos: int):
        """One new token at position pos. kc/vc are preallocated caches, written in place."""
        B = x.shape[0]
        q, k, v = self.qkv_proj(x).split([self.q_dim, self.kv_dim, self.kv_dim], dim=-1)
        q = q.reshape(B, 1, self.heads, self.head_dim).transpose(1, 2)
        k = k.reshape(B, 1, self.kv_heads, self.head_dim).transpose(1, 2)
        v = v.reshape(B, 1, self.kv_heads, self.head_dim).transpose(1, 2)
        if rope is not None:
            q, k = _apply_rope(q, k, *rope)
        kc[:, :, pos:pos + 1] = k
        vc[:, :, pos:pos + 1] = v
        # The original masks positions > pos with -1e9 over the whole cache; those get weight 0,
        # so attending to the first pos+1 entries is the same computation.
        out = _sdpa(q, kc[:, :, :pos + 1], vc[:, :, :pos + 1], self.scale, None)
        return self.o_proj(out.transpose(1, 2).reshape(B, 1, self.q_dim)), kc, vc


class SwiGLU(nn.Module):
    def __init__(self, hidden: int, intermediate: int):
        super().__init__()
        self.intermediate = intermediate
        self.gate_up_proj = nn.Linear(hidden, 2 * intermediate, bias=False)
        self.down_proj = nn.Linear(intermediate, hidden, bias=False)

    def forward(self, x):
        g, u = self.gate_up_proj(x).split([self.intermediate, self.intermediate], dim=-1)
        return self.down_proj(_silu(g) * u)


class TransformerBlock(nn.Module):
    def __init__(self, hidden: int, intermediate: int, heads: int, kv_heads: int, head_dim: int, eps: float):
        super().__init__()
        self.self_attn = Attention(hidden, heads, kv_heads, head_dim)
        self.mlp = SwiGLU(hidden, intermediate)
        self.input_layernorm = RMSNorm(hidden, eps)
        self.post_attention_layernorm = RMSNorm(hidden, eps)

    def forward(self, x, rope, causal: bool, past_kv=None):
        h, kv = self.self_attn(self.input_layernorm(x), rope, causal, past_kv)
        x = x + h
        return x + self.mlp(self.post_attention_layernorm(x)), kv

    def step(self, x, rope, kc, vc, pos: int):
        h, kc, vc = self.self_attn.step(self.input_layernorm(x), rope, kc, vc, pos)
        x = x + h
        return x + self.mlp(self.post_attention_layernorm(x)), kc, vc


class TransformerStack(nn.Module):
    def __init__(self, hidden: int, intermediate: int, layers: int, heads: int, kv_heads: int,
                 head_dim: int, eps: float, vocab_size: int = 0, rope: Optional[RotaryTable] = None):
        super().__init__()
        if vocab_size > 0:
            self.embed_tokens = nn.Embedding(vocab_size, hidden)
        self.layers = nn.ModuleList(
            [TransformerBlock(hidden, intermediate, heads, kv_heads, head_dim, eps) for _ in range(layers)])
        self.norm = RMSNorm(hidden, eps)
        self._rope = rope

    def forward(self, x, causal: bool = True, past_kvs=None, pos_offset: int = 0):
        rope = self._rope.slice(x.shape[1], pos_offset) if self._rope is not None else None
        kvs = []
        for i, layer in enumerate(self.layers):
            past = (past_kvs[0][i], past_kvs[1][i]) if past_kvs is not None else None
            x, kv = layer(x, rope, causal, past)
            kvs.append(kv)
        return self.norm(x), kvs

    def step(self, x, kcs, vcs, pos: int):
        rope = self._rope.at(pos) if self._rope is not None else None
        nks, nvs = [], []
        for i, layer in enumerate(self.layers):
            x, kc, vc = layer.step(x, rope, kcs[i], vcs[i], pos)
            nks.append(kc)
            nvs.append(vc)
        return self.norm(x), nks, nvs


class BottleneckQuantizer(nn.Module):
    def __init__(self, dim: int, latent_dim: int, scale: int):
        super().__init__()
        self.scale = float(scale)
        self.in_proj = nn.Linear(dim, latent_dim, bias=True)
        self.out_proj = nn.Linear(latent_dim, dim, bias=True)

    def forward(self, x):
        h = torch.tanh(self.in_proj(x))
        # torch.round and mx.round both round half to even.
        return self.out_proj(torch.round(h * self.scale) / self.scale)


class PatchEncoder(nn.Module):
    def __init__(self, cfg: dict, kv_heads: int, eps: float, rope: RotaryTable, feat_dim: int):
        super().__init__()
        h = cfg["hidden_size"]
        self.special_token = nn.Parameter(torch.zeros((1, 1, 1, h), dtype=BF16))
        self.in_proj = nn.Linear(feat_dim, h, bias=True)
        self.encoder = TransformerStack(h, cfg["intermediate_size"], cfg["num_layers"],
                                        cfg["num_heads"], kv_heads, cfg["head_dim"], eps, rope=rope)

    def forward(self, x):
        B, T, P, _ = x.shape
        h = self.in_proj(x)
        cls = self.special_token.to(h.dtype).expand(B, T, 1, h.shape[-1])
        out, _ = self.encoder(torch.cat([cls, h], dim=2).reshape(B * T, P + 1, h.shape[-1]), causal=False)
        return out[:, 0, :].reshape(B, T, -1)


class TimeMLP(nn.Module):
    def __init__(self, dim: int):
        super().__init__()
        self.linear_1 = nn.Linear(dim, dim, bias=True)
        self.linear_2 = nn.Linear(dim, dim, bias=True)

    def forward(self, x):
        return self.linear_2(_silu(self.linear_1(x)))


class FlowEstimator(nn.Module):
    def __init__(self, cfg: dict, kv_heads: int, eps: float, rope: RotaryTable, feat_dim: int):
        super().__init__()
        h = cfg["hidden_size"]
        self.hidden = h
        self.in_proj = nn.Linear(feat_dim, h, bias=True)
        self.cond_proj = nn.Linear(feat_dim, h, bias=True)
        self.out_proj = nn.Linear(h, feat_dim, bias=True)
        self.time_mlp = TimeMLP(h)
        self.delta_time_mlp = TimeMLP(h)
        self.decoder = TransformerStack(h, cfg["intermediate_size"], cfg["num_layers"],
                                        cfg["num_heads"], kv_heads, cfg["head_dim"], eps, rope=rope)

    def _sin_emb(self, val: float) -> torch.Tensor:
        half = self.hidden // 2
        freq = np.exp(np.arange(half, dtype=np.float32) * -(math.log(10000.0) / (half - 1)))
        ang = 1000.0 * float(val) * freq
        arr = np.concatenate([np.sin(ang), np.cos(ang)])[None, :]
        return torch.from_numpy(np.ascontiguousarray(arr)).to(device=self.in_proj.weight.device, dtype=BF16)

    def time_table(self, t_span: np.ndarray) -> torch.Tensor:
        dt0 = self.delta_time_mlp(self._sin_emb(0.0))
        table = torch.stack([self.time_mlp(self._sin_emb(float(t))) + dt0 for t in t_span[:-1]], dim=0)
        return table[:, :, None, :]

    def velocity(self, x, both_mu, t_emb, both_cond):
        xp = self.in_proj(x)
        seq = torch.cat([both_mu, t_emb.expand(both_mu.shape[0], 1, self.hidden), both_cond,
                         torch.cat([xp, xp], dim=0)], dim=1)
        hidden, _ = self.decoder(seq, causal=False)
        return self.out_proj(hidden[:, both_cond.shape[1] + both_mu.shape[1] + 1:, :])


class CaramelAcousticModel(nn.Module):
    def __init__(self, cfg: dict):
        super().__init__()
        b = cfg["backbone"]
        self.lm_rope = RotaryTable(b["head_dim"], b["rope_theta"], b["max_pos"], b["rope_orig_max_pos"],
                                   b["rope_short_factor"], b["rope_long_factor"], cfg["max_length"])
        self.local_rope = RotaryTable(cfg["flow"]["head_dim"], b["rope_theta"], b["max_pos"], b["rope_orig_max_pos"],
                                      b["rope_short_factor"], b["rope_long_factor"], 64)
        self.base_lm = TransformerStack(b["hidden_size"], b["intermediate_size"], b["num_layers"],
                                        b["num_heads"], b["num_kv_heads"], b["head_dim"], b["rms_eps"],
                                        vocab_size=b["vocab_size"], rope=self.lm_rope)
        self.residual_lm = TransformerStack(b["hidden_size"], b["intermediate_size"], b["residual_layers"],
                                            b["num_heads"], b["num_kv_heads"], b["head_dim"], b["rms_eps"],
                                            rope=None if b["residual_no_rope"] else self.lm_rope)
        self.feat_encoder = PatchEncoder(cfg["encoder"], b["num_kv_heads"], b["rms_eps"], self.local_rope, cfg["feat_dim"])
        self.estimator = FlowEstimator(cfg["flow"], b["num_kv_heads"], b["rms_eps"], self.local_rope, cfg["feat_dim"])
        self.fsq_layer = BottleneckQuantizer(b["hidden_size"], cfg["fsq_dim"], cfg["fsq_scale"])
        self.enc_to_lm_proj = nn.Linear(cfg["encoder"]["hidden_size"], b["hidden_size"], bias=True)
        self.lm_to_dit_proj = nn.Linear(b["hidden_size"], cfg["flow"]["hidden_size"], bias=True)
        self.res_to_dit_proj = nn.Linear(b["hidden_size"], cfg["flow"]["hidden_size"], bias=True)
        self.fusion_concat_proj = nn.Linear(b["hidden_size"] * 2, b["hidden_size"], bias=True)
        self.stop_proj = nn.Linear(b["hidden_size"], b["hidden_size"], bias=True)
        self.stop_head = nn.Linear(b["hidden_size"], 2, bias=False)

    def to_device(self, device):
        self.to(device)
        self.lm_rope.to(device)
        self.local_rope.to(device)
        return self

    @staticmethod
    def fused_state_dict(path: Path) -> Dict[str, torch.Tensor]:
        raw = load_file(str(path))
        renamed = {(k[len("feat_decoder."):] if k.startswith("feat_decoder.estimator.") else k): v.to(BF16)
                   for k, v in raw.items()}
        # Same q/k/v and gate/up fusion as the original
        fused = {}
        consumed = set()
        for k in list(renamed.keys()):
            if k in consumed:
                continue
            if k.endswith(".self_attn.q_proj.weight"):
                pre = k[:-len("q_proj.weight")]
                qk, kk, vk = pre + "q_proj.weight", pre + "k_proj.weight", pre + "v_proj.weight"
                fused[pre + "qkv_proj.weight"] = torch.cat([renamed[qk], renamed[kk], renamed[vk]], dim=0)
                consumed.update((qk, kk, vk))
            elif k.endswith(".mlp.gate_proj.weight"):
                pre = k[:-len("gate_proj.weight")]
                gk, uk = pre + "gate_proj.weight", pre + "up_proj.weight"
                fused[pre + "gate_up_proj.weight"] = torch.cat([renamed[gk], renamed[uk]], dim=0)
                consumed.update((gk, uk))
            elif not k.endswith((".self_attn.k_proj.weight", ".self_attn.v_proj.weight", ".mlp.up_proj.weight")):
                fused[k] = renamed[k]
        return fused


def load_acoustic_model(cfg: dict, path: Path, device) -> CaramelAcousticModel:
    with torch.device("meta"):
        model = CaramelAcousticModel(cfg)
    sd = CaramelAcousticModel.fused_state_dict(path)
    model.load_state_dict(sd, strict=True, assign=True)  # raises on any missing or unused key
    model.lm_rope.to(device)
    model.local_rope.to(device)
    model.to(device)
    model.eval()
    return model


# ---------------------------------------------------------------------------
# Caramel-2 Audio Vocoder  (MLX works channels-last; this works channels-first)
# ---------------------------------------------------------------------------

def _snake(x, a):
    s = torch.sin(a * x)
    return x + (1.0 / (a + 1e-9)) * (s * s)


def _cconv(x, w, b, pad: int, dil: int = 1, groups: int = 1):
    if pad > 0:
        x = F.pad(x, (pad, 0))
    return F.conv1d(x, w, b, stride=1, padding=0, dilation=dil, groups=groups)


class CaramelVocoder:
    def __init__(self, path: Path, rates: List[int], device):
        sd = {k: v.float() for k, v in load_file(str(path)).items()}
        self.rates = rates

        def conv_w(t):   # MLX conv1d weight [out, kernel, in/groups] -> torch [out, in/groups, kernel]
            return t.permute(0, 2, 1).contiguous().to(device)

        def convt_w(t):  # MLX conv_transpose1d weight [out, kernel, in] -> torch [in, out, kernel]
            return t.permute(2, 0, 1).contiguous().to(device)

        def chan(t):     # [1, 1, C] channels-last -> [1, C, 1]
            return t.reshape(1, -1, 1).contiguous().to(device)

        def vec(t):
            return t.contiguous().to(device)

        self.in0_w, self.in0_b, self.in0_g = conv_w(sd["in0.w"]), vec(sd["in0.b"]), int(sd["in0.w"].shape[0])
        self.in1_w, self.in1_b = conv_w(sd["in1.w"]), vec(sd["in1.b"])
        self.blocks = []
        used = {"in0.w", "in0.b", "in1.w", "in1.b", "out.a", "out.w", "out.b"}
        for bi, stride in enumerate(rates):
            bp = f"b{bi}"
            pad = math.ceil(stride / 2)
            rus = []
            for ri, dil in enumerate((1, 3, 9)):
                rp = f"{bp}.r{ri}"
                rus.append((chan(sd[f"{rp}.a0"]), conv_w(sd[f"{rp}.w1"]), vec(sd[f"{rp}.b1"]), int(sd[f"{rp}.w1"].shape[0]),
                            dil, 6 * dil, chan(sd[f"{rp}.a2"]), conv_w(sd[f"{rp}.w3"]), vec(sd[f"{rp}.b3"])))
                used.update(f"{rp}.{n}" for n in ("a0", "w1", "b1", "a2", "w3", "b3"))
            self.blocks.append((chan(sd[f"{bp}.sr_scale"]), chan(sd[f"{bp}.sr_bias"]), chan(sd[f"{bp}.up_a"]),
                                convt_w(sd[f"{bp}.up_w"]), chan(sd[f"{bp}.up_b"]), stride, pad * 2 - (stride % 2), rus))
            used.update(f"{bp}.{n}" for n in ("sr_scale", "sr_bias", "up_a", "up_w", "up_b"))
        self.out_a, self.out_w, self.out_b = chan(sd["out.a"]), conv_w(sd["out.w"]), vec(sd["out.b"])
        unused = set(sd) - used
        if unused:
            raise ValueError(f"vocoder weights not used: {sorted(unused)}")

    @torch.inference_mode()
    def decode(self, latents: torch.Tensor, state: Optional[dict] = None) -> np.ndarray:
        """Decode a full utterance or carry convolution history between live chunks.

        latents: [B, T, feat] (channels-last, like the original)."""
        def causal(key, x, w, b, pad, groups=1, dil=1):
            if state is not None:
                # The next chunk needs exactly the inputs covered by left padding.
                if key in state:
                    x = torch.cat([state[key], x], dim=2)
                else:
                    x = F.pad(x, (pad, 0))
                state[key] = x[:, :, -pad:]
                pad = 0
            return _cconv(x, w, b, pad=pad, dil=dil, groups=groups)

        x = causal("in", latents.float().transpose(1, 2), self.in0_w, self.in0_b, 6, self.in0_g)
        x = _cconv(x, self.in1_w, self.in1_b, pad=0)
        for i, (sr_s, sr_b, up_a, up_w, up_b, stride, trim, rus) in enumerate(self.blocks):
            x = _snake(x * sr_s + sr_b, up_a)
            x = F.conv_transpose1d(x, up_w, stride=stride, padding=0)
            if state is not None and trim:
                # A transposed convolution overlaps the next block by one stride.
                # Accumulate that tail before bias or the nonlinear residual layers.
                tail = x[:, :, -trim:]
                x = x[:, :, :-trim]
                if i in state:
                    x = torch.cat([x[:, :, :trim] + state[i], x[:, :, trim:]], dim=2)
                state[i] = tail
            elif trim:
                x = x[:, :, :-trim]
            x = x + up_b
            for j, (a0, w1, b1, g1, dil, pad, a2, w3, b3) in enumerate(rus):
                y = causal((i, j), _snake(x, a0), w1, b1, pad, g1, dil)
                x = x + _cconv(_snake(y, a2), w3, b3, pad=0)
        x = torch.tanh(causal("out", _snake(x, self.out_a), self.out_w, self.out_b, 6))
        return x[0, 0, :].float().cpu().numpy().astype(np.float32)


# ---------------------------------------------------------------------------
# Output Voice Conditioning & Loudness Mastering
# ---------------------------------------------------------------------------

def _opus_roundtrip(y: np.ndarray, rate: int) -> Optional[np.ndarray]:
    """Encode to Opus and back, standing in for the original's ffmpeg libopus step
    (-application voip -b:a 48k -frame_duration 20 -vbr on).

    libsndfile's Opus encoder is used instead (its own application mode and frame size, which
    can't be set from soundfile); compression_level 0.83 measured about 48 kbit/s on this
    model's speech. Returns None (and warns once) if Opus isn't available."""
    global _OPUS_WARNED
    try:
        scale = min(1.0, 0.80 / max(float(np.max(np.abs(y))), 1e-9))
        buf = io.BytesIO()
        sf.write(buf, (y * scale).astype(np.float32), rate, format="OGG", subtype="OPUS",
                 compression_level=OPUS_COMPRESSION_LEVEL)
        buf.seek(0)
        dec, _ = sf.read(buf, dtype="float32")
    except Exception as e:
        if not _OPUS_WARNED:
            print(f"warning: Opus conditioning skipped ({e})")
            _OPUS_WARNED = True
        return None
    dec = np.asarray(dec, dtype=np.float64)
    if dec.ndim > 1:
        dec = dec[:, 0]
    if len(dec) < len(y):
        dec = np.pad(dec, (0, len(y) - len(dec)))
    return dec[:len(y)] / scale


OPUS_COMPRESSION_LEVEL = 0.83
_OPUS_WARNED = False
OPUS_CONDITIONING = True


def _master_audio(audio: np.ndarray, rate: int = SAMPLE_RATE, target_lufs: float = -16.0) -> np.ndarray:
    x = np.asarray(audio, dtype=np.float64)
    if np.max(np.abs(x)) < 0.001:
        return x.astype(np.float32)

    # Clean voice high-pass at 72 Hz + subtle +1 dB presence at 2.7 kHz (Q = 0.8)
    sos = signal.butter(2, 72, btype="highpass", fs=rate, output="sos")
    y = signal.sosfilt(sos, x)
    w = 2.0 * math.pi * 2700.0 / rate
    a = 10.0 ** (1.0 / 40.0)
    alpha = math.sin(w) / 1.6
    mid = -2.0 * math.cos(w)
    y = signal.lfilter([1.0 + alpha * a, mid, 1.0 - alpha * a],
                       [1.0 + alpha / a, mid, 1.0 - alpha / a], y)

    # Output voice conditioning (the original uses ffmpeg/libopus when ffmpeg is installed)
    if OPUS_CONDITIONING:
        rt = _opus_roundtrip(y, rate)
        if rt is not None:
            y = rt

    # Single-gain -16 LUFS normalization with smooth transient true-peak limiter (preserves natural dynamics)
    padded = np.pad(y, (0, max(0, round(rate * 0.4) - len(y))))
    with np.errstate(divide="ignore", invalid="ignore"):
        before = float(pyln.Meter(rate).integrated_loudness(padded))
    gain = min(24.0, target_lufs - before) if (np.isfinite(before) and before > -55.0) else 0.0
    size = rate // 1000
    peaks = np.maximum.reduceat(np.abs(y), np.arange(0, len(y), size))
    ceiling = 10.0 ** (-1.35 / 20.0)
    for _ in range(3):
        factor = 10.0 ** (gain / 20.0)
        trim = np.minimum(0.0, 20.0 * np.log10(ceiling / np.maximum(peaks * factor, 1e-9)))
        if trim.min() < 0.0:
            held = ndimage.minimum_filter1d(trim, 45, origin=10, mode="nearest")
            smooth = ndimage.gaussian_filter1d(held, 4, truncate=2.5, mode="nearest")
            env = np.interp(np.arange(len(y)) / size, np.arange(len(smooth)), smooth)
            out = y * (10.0 ** ((gain + env) / 20.0))
        else:
            out = y * factor
        out_pad = np.pad(out, (0, max(0, round(rate * 0.4) - len(out))))
        with np.errstate(divide="ignore", invalid="ignore"):
            after = float(pyln.Meter(rate).integrated_loudness(out_pad))
        if not np.isfinite(after) or not np.isfinite(before) or before <= -55.0 or gain >= 24.0 or (target_lufs - after) < 0.06:
            break
        gain = min(24.0, gain + target_lufs - after)
    peak = float(np.max(np.abs(out)))
    if peak > ceiling:
        out = out * (ceiling / peak)
    return out.astype(np.float32)


# ---------------------------------------------------------------------------
# High-Level Caramel-2 Engine
# ---------------------------------------------------------------------------

def _guidance_schedule(n_steps: int, name: str = "cosine125_180") -> Tuple[np.ndarray, np.ndarray, int]:
    kind, lo, hi = SCHEDULES[name]
    t = np.linspace(1.0, 0.0, n_steps + 1, dtype=np.float32)
    t = t + (np.cos(math.pi / 2.0 * t) - 1.0 + t)
    zero = max(1, int((n_steps + 1) * 0.04))
    w = [0.0] * zero
    for i in range(n_steps - zero):
        u = i / max(1, n_steps - zero - 1)
        if kind == "cosine":
            u = (1.0 - math.cos(math.pi * u)) / 2.0
        elif kind == "flat":
            u = 0.0
        w.append(lo + (hi - lo) * u)
    return t, np.array(w, dtype=np.float32), zero


def _score_candidates(candidates: list, ref_feat: np.ndarray, sr: int = SAMPLE_RATE) -> int:
    """Rank batched candidates by single-voice clarity, clean pauses, speaker match, and pace consensus."""
    if len(candidates) == 1:
        return 0

    if ref_feat.ndim == 1:
        ref_vec = ref_feat.astype(np.float32)
    else:
        ref_flat = ref_feat.reshape(-1, ref_feat.shape[-1]).astype(np.float32)
        ref_norms = np.linalg.norm(ref_flat, axis=1)
        ref_vec = ref_flat[ref_norms >= np.percentile(ref_norms, 25)].mean(axis=0)
    ref_vec = ref_vec / (np.linalg.norm(ref_vec) + 1e-8)

    sos_voice = signal.butter(3, [80.0, 3400.0], btype="bandpass", fs=sr, output="sos")
    sos_mid = signal.butter(3, [150.0, 3400.0], btype="bandpass", fs=sr, output="sos")
    win, hop, nfft = int(0.030 * sr), int(0.010 * sr), 4096
    lag_lo, lag_hi, fry_lag = int(sr / 400), int(sr / 65), int(sr / 79)

    clean_durs = [len(w) / sr for _, w, stopped in candidates if stopped]
    all_durs = [len(w) / sr for _, w, _ in candidates]
    med_dur = float(np.median(clean_durs if clean_durs else all_durs))

    best_idx, best_score = 0, -1e9
    for idx, (patches_np, wav, stopped) in enumerate(candidates):
        dur = len(wav) / sr
        if len(wav) < win * 4:
            continue

        # 1. Single-voice harmonic clarity (HNR) & demonic/creaky vocal fry penalty
        band = signal.sosfilt(sos_voice, wav).astype(np.float32)
        n_f = (len(band) - win) // hop + 1
        strides = (band.strides[0] * hop, band.strides[0])
        frames = np.lib.stride_tricks.as_strided(band, shape=(n_f, win), strides=strides)
        frms = np.sqrt(np.mean(frames * frames, axis=1))
        p90 = float(np.percentile(frms, 90)) + 1e-8
        voiced = frames[frms > max(0.012, 0.25 * p90)]
        if len(voiced) >= 4:
            v = voiced - voiced.mean(axis=1, keepdims=True)
            spec = np.fft.rfft(v, n=nfft, axis=1)
            ac = np.fft.irfft(spec.real * spec.real + spec.imag * spec.imag, n=nfft, axis=1)
            e0 = ac[:, 0:1] + 1e-8
            r_win = ac[:, lag_lo:lag_hi] / e0
            peaks = r_win.max(axis=1)
            peak_lags = r_win.argmax(axis=1) + lag_lo
            hnr = float(np.median(peaks))
            fry_frac = float(np.mean(peak_lags > fry_lag))
        else:
            hnr, fry_frac = 0.0, 1.0

        # 2. Pause-gap crosstalk / background murmur penalty
        mid = signal.sosfilt(sos_mid, wav).astype(np.float32)
        m_frames = np.lib.stride_tricks.as_strided(mid, shape=(n_f, win), strides=(mid.strides[0] * hop, mid.strides[0]))
        mrms = np.sqrt(np.mean(m_frames * m_frames, axis=1))
        inner = mrms[15:-15] if len(mrms) > 40 else mrms
        mp90 = float(np.percentile(inner, 90)) + 1e-8
        quiet = inner[inner <= np.percentile(inner, 35)]
        bleed = float(np.percentile(quiet, 75)) / mp90 if len(quiet) else 0.0
        bleed_pen = max(0.0, bleed - 0.03)

        # 3. Speaker timbre fidelity in latent patch space
        flat = patches_np.reshape(-1, patches_np.shape[-1]).astype(np.float32)
        norms = np.linalg.norm(flat, axis=1)
        active = flat[norms >= np.percentile(norms, 25)] if len(flat) > 4 else flat
        cand_vec = active.mean(axis=0)
        sim = float(np.dot(cand_vec, ref_vec) / (np.linalg.norm(cand_vec) + 1e-8))

        # 4. Batch duration consensus & clean stop
        dur_dev = abs(dur - med_dur) / max(med_dur, 1.0)
        stop_pen = 0.0 if stopped else 3.5

        score = 2.6 * hnr - 2.2 * fry_frac - 3.5 * bleed_pen + 1.6 * sim - 2.2 * dur_dev - stop_pen
        if score > best_score:
            best_score, best_idx = score, idx

    return best_idx


class CaramelEngine:
    def __init__(self, weights_dir: Path = WEIGHTS, device: Optional[str] = None, cuda_graphs: bool = True):
        if device is None:
            device = "cuda" if torch.cuda.is_available() else "cpu"
        self.device = torch.device(device)
        if self.device.type == "cuda":
            # The original computes in true float32 where it upcasts; keep TF32 off.
            torch.backends.cuda.matmul.allow_tf32 = False
            torch.backends.cudnn.allow_tf32 = False

        weights_dir = Path(weights_dir)
        self.cfg = json.loads((weights_dir / "config.json").read_text())
        self.patch_size = int(self.cfg["patch_size"])
        self.feat_dim = int(self.cfg["feat_dim"])
        self.max_length = int(self.cfg["max_length"])

        self.tokenizer = CaramelTokenizer(weights_dir / "tokenizer.json")
        raw_voices = load_file(str(weights_dir / "voices.safetensors"))
        dev = self.device
        self.voices: Dict[str, Dict[str, object]] = {
            v: {
                "bk": raw_voices[f"{v}.bk"].to(device=dev, dtype=BF16),
                "bv": raw_voices[f"{v}.bv"].to(device=dev, dtype=BF16),
                "rk": raw_voices[f"{v}.rk"].to(device=dev, dtype=BF16),
                "rv": raw_voices[f"{v}.rv"].to(device=dev, dtype=BF16),
                "vec": raw_voices[f"{v}.vec"].float().numpy(),
            }
            for v in VOICES
            if f"{v}.bk" in raw_voices
        }
        self.model = load_acoustic_model(self.cfg, weights_dir / "model.safetensors", dev)
        self.vocoder = CaramelVocoder(weights_dir / "vocoder.safetensors", self.cfg["vocoder_rates"], dev)
        self._sched_cache: Dict[Tuple[int, str], tuple] = {}
        # Hook for tests: noise_fn(cap, seed) -> [cap, 1, patch, feat] bf16 tensor on the device.
        self.noise_fn = None
        # The flow loop (all guidance steps of one patch) has fixed shapes, so on CUDA it is
        # captured once per (batch, steps, schedule) as a CUDA graph and replayed. Same kernels,
        # same order: the output is the same as the eager loop (checks/graph_check.py).
        self.cuda_graphs = bool(cuda_graphs) and self.device.type == "cuda"
        self._graphs: Dict[tuple, tuple] = {}

    # -- pieces mirroring the original's compiled steps ---------------------------------

    def _noise(self, cap: int, seed: int) -> torch.Tensor:
        if self.noise_fn is not None:
            return self.noise_fn(cap, int(seed)).to(device=self.device, dtype=BF16)
        g = torch.Generator(device="cpu").manual_seed(int(seed))
        n = torch.randn((cap, 1, self.patch_size, self.feat_dim), generator=g, dtype=torch.float32)
        return n.to(BF16).to(self.device)

    def _get_schedule(self, n_steps: int, schedule: str = "cosine125_180"):
        key = (n_steps, schedule)
        if key not in self._sched_cache:
            t_span, w_np, zero = _guidance_schedule(n_steps, schedule)
            dts = torch.tensor(t_span[:-1] - t_span[1:], dtype=torch.float32, device=self.device)
            ws = torch.tensor(w_np, dtype=torch.float32, device=self.device)
            with torch.inference_mode():
                t_embs = self.model.estimator.time_table(t_span)
            self._sched_cache[key] = (dts, ws, t_embs, zero)
        return self._sched_cache[key]

    def _flow_step(self, x, both_mu, t_emb, both_cond, w_s, dt_s):
        b = x.shape[0]
        vel = self.model.estimator.velocity(x, both_mu, t_emb, both_cond)
        pos_v, neg_v = vel[:b], vel[b:]
        pf, nf = pos_v.float().reshape(b, -1), neg_v.float().reshape(b, -1)
        st = (pf * nf).sum(dim=1, keepdim=True) / ((nf * nf).sum(dim=1, keepdim=True) + 1e-8)
        base = neg_v * st.reshape(b, 1, 1).to(pos_v.dtype)
        guided = base + (w_s * (pos_v - base).float()).to(pos_v.dtype)
        return x - dt_s.to(x.dtype) * guided

    def _flow_eager(self, x, both_mu, both_cond, steps: int, schedule: str):
        dts, ws, t_embs, zero = self._get_schedule(steps, schedule)
        for j in range(zero, steps):
            x = self._flow_step(x, both_mu, t_embs[j], both_cond, ws[j], dts[j])
        return x

    def _flow(self, x, both_mu, both_cond, steps: int, schedule: str):
        """All flow-matching steps for one patch (replaces the original's per-step compiled function)."""
        if not self.cuda_graphs:
            return self._flow_eager(x, both_mu, both_cond, steps, schedule)
        key = (x.shape[0], steps, schedule)
        if key not in self._graphs:
            sx, smu, scond = x.clone(), both_mu.clone(), both_cond.clone()
            side = torch.cuda.Stream()
            side.wait_stream(torch.cuda.current_stream())
            with torch.cuda.stream(side):
                for _ in range(2):  # warm-up outside the capture
                    self._flow_eager(sx, smu, scond, steps, schedule)
            torch.cuda.current_stream().wait_stream(side)
            graph = torch.cuda.CUDAGraph()
            with torch.cuda.graph(graph):
                sout = self._flow_eager(sx, smu, scond, steps, schedule)
            self._graphs[key] = (graph, sx, smu, scond, sout)
        graph, sx, smu, scond, sout = self._graphs[key]
        sx.copy_(x)
        smu.copy_(both_mu)
        scond.copy_(both_cond)
        graph.replay()
        return sout.clone()

    def _ar_step(self, lm_h, pred_feat, pos: int, caches):
        m = self.model
        bk, bv, rk, rv = caches
        stop = torch.argmax(m.stop_head(_silu(m.stop_proj(lm_h))), dim=-1)
        emb = m.enc_to_lm_proj(m.feat_encoder(pred_feat[:, None, :, :]))
        nlm, _, _ = m.base_lm.step(emb, bk, bv, pos)
        nlm_q = m.fsq_layer(nlm)
        rin = m.fusion_concat_proj(torch.cat([nlm_q, emb], dim=-1))
        nres, _, _ = m.residual_lm.step(rin, rk, rv, pos)
        return stop, nlm_q[:, 0, :], nres[:, 0, :]

    def _prepare_prefix(self, text: str, voice: str, style: str, schedule: str):
        if voice not in self.voices:
            raise ValueError(f"Unknown voice {voice!r}. Choose from: {', '.join(VOICES)}")
        if style not in STYLES:
            raise ValueError(f"Unknown tone {style!r}. Choose from: {', '.join(STYLES)}")
        if schedule not in SCHEDULES:
            raise ValueError(f"Unknown schedule {schedule!r}. Choose from: {', '.join(SCHEDULES)}")

        prompt_text = f"({STYLES[style]}){text}" if STYLES[style] else text
        text_ids = self.tokenizer.encode(prompt_text) + [AUDIO_START_ID]
        v = self.voices[voice]
        ref_prefix_len = int(v["bk"].shape[3])

        prefix_len = ref_prefix_len + len(text_ids)
        cap = min(4096, 6 * (len(text_ids) - 1) + 10)
        cache_len = 512
        while cache_len < prefix_len + cap + 4:
            cache_len *= 2
        cache_len = min(cache_len, self.max_length)
        cap = min(cap, max(1, cache_len - prefix_len - 1))

        m = self.model
        tok = torch.tensor([text_ids], dtype=torch.long, device=self.device)
        text_emb = m.base_lm.embed_tokens(tok)
        enc_out, base_kvs = m.base_lm(text_emb, causal=True, past_kvs=(v["bk"], v["bv"]), pos_offset=ref_prefix_len)
        lm_h = enc_out[:, -1, :]

        res_in = m.fusion_concat_proj(torch.cat([enc_out, torch.zeros_like(enc_out)], dim=-1))
        res_out, res_kvs = m.residual_lm(res_in, causal=True, past_kvs=(v["rk"], v["rv"]), pos_offset=ref_prefix_len)
        res_h = res_out[:, -1, :]

        pad = cache_len - prefix_len
        caches = (
            [F.pad(kv[0], (0, 0, 0, pad)) for kv in base_kvs],
            [F.pad(kv[1], (0, 0, 0, pad)) for kv in base_kvs],
            [F.pad(kv[0], (0, 0, 0, pad)) for kv in res_kvs],
            [F.pad(kv[1], (0, 0, 0, pad)) for kv in res_kvs],
        )
        prefix_cond = torch.zeros((1, self.patch_size, self.feat_dim), dtype=BF16, device=self.device)
        return lm_h, res_h, prefix_cond, caches, prefix_len, cap, cache_len

    def _mu_cond(self, lm_h, res_h, prefix_cond, b: int):
        m = self.model
        mu = torch.cat([m.lm_to_dit_proj(lm_h), m.res_to_dit_proj(res_h)], dim=-1).reshape(b, 2, -1)
        both_mu = torch.cat([mu, torch.zeros_like(mu)], dim=0)
        cp = m.estimator.cond_proj(prefix_cond)
        both_cond = torch.cat([cp, cp], dim=0)
        return both_mu, both_cond

    @torch.inference_mode()
    def _patches(self, text: str, voice: str, seed: int, steps: int, style: str,
                 schedule: str) -> Iterator[torch.Tensor]:
        lm_h, res_h, prefix_cond, caches, prefix_len, cap, cache_len = self._prepare_prefix(
            text, voice, style, schedule
        )
        dts, ws, t_embs, zero = self._get_schedule(steps, schedule)
        noise = self._noise(cap, seed)

        for i in range(cap):
            both_mu, both_cond = self._mu_cond(lm_h, res_h, prefix_cond, 1)
            pred = self._flow(noise[i], both_mu, both_cond, steps, schedule)

            stop, lm_h, res_h = self._ar_step(lm_h, pred, prefix_len + i, caches)
            prefix_cond = pred
            yield pred
            if i > 2 and int(stop[0].item()) == 1:
                break

    @torch.inference_mode()
    def _patches_batch(self, text: str, voice: str, seed: int, steps: int, style: str,
                       schedule: str, batch_size: int) -> list:
        """Generate `batch_size` seeds in parallel using one shared prefix prefill."""
        b = max(1, min(4, int(batch_size)))
        if b == 1:
            seq = list(self._patches(text, voice, seed, steps, style, schedule))
            return [(torch.cat(seq, dim=1), True)]

        lm_h, res_h, prefix_cond, caches, prefix_len, cap, cache_len = self._prepare_prefix(
            text, voice, style, schedule
        )
        lm_h = lm_h.repeat_interleave(b, dim=0)
        res_h = res_h.repeat_interleave(b, dim=0)
        prefix_cond = prefix_cond.repeat_interleave(b, dim=0)
        caches = tuple([c.repeat_interleave(b, dim=0) for c in group] for group in caches)

        noise = torch.cat([self._noise(cap, int(seed) + k) for k in range(b)], dim=1)
        dts, ws, t_embs, zero = self._get_schedule(steps, schedule)

        seqs = [[] for _ in range(b)]
        done = [False] * b
        finish_lens = []
        runaway_cap = cap

        for i in range(cap):
            both_mu, both_cond = self._mu_cond(lm_h, res_h, prefix_cond, b)
            pred = self._flow(noise[i], both_mu, both_cond, steps, schedule)

            stop, lm_h, res_h = self._ar_step(lm_h, pred, prefix_len + i, caches)
            prefix_cond = pred

            stops = stop.tolist()
            for k in range(b):
                if not done[k]:
                    seqs[k].append(pred[k:k + 1])
                    if i > 2 and int(stops[k]) == 1:
                        done[k] = True
                        finish_lens.append(i + 1)

            if all(done):
                break
            if len(finish_lens) >= (b + 1) // 2:
                runaway_cap = min(cap, int(np.median(finish_lens) * 1.35) + 4)
            if i + 1 >= runaway_cap:
                break

        return [(torch.cat(seqs[k], dim=1), done[k]) for k in range(b)]

    # -- public API ----------------------------------------------------------------

    def stream(self, text: str, voice: str = VOICES[0], steps: int = 7, style: str = "normal") -> Iterator[np.ndarray]:
        """Yield contiguous mono samples as the model speaks, without writing a file."""
        state = {}
        pending = []
        # steps/style added 16 Dec 2026 for the voice chat (the original streams at 7 steps, normal tone only)
        for patch in self._patches(text, voice, 697, steps, style, "cosine125_180"):
            pending.append(patch)
            if len(pending) == 2:  # 320 ms of audio
                yield self.vocoder.decode(torch.cat(pending, dim=1), state)
                pending.clear()
        if pending:
            yield self.vocoder.decode(pending[0], state)

    def synthesize(self, text: str, voice: str = "caramel-2-female", seed: int = 697,
                   steps: int = 16, style: str = "normal", schedule: str = "cosine125_180",
                   best_of: int = 4) -> np.ndarray:
        """Return the mastered 48 kHz mono waveform (float32) without writing a file."""
        if steps < 2:
            raise ValueError("steps must be at least 2.")
        raw_cands = self._patches_batch(text, voice, seed, steps, style, schedule, best_of)
        decoded = []
        for patches_t, stopped in raw_cands:
            wav = self.vocoder.decode(patches_t)
            decoded.append((patches_t.float().cpu().numpy().astype(np.float32), wav, stopped))
        best_idx = _score_candidates(decoded, self.voices[voice]["vec"], SAMPLE_RATE)
        self.last_candidates = decoded
        self.last_best = best_idx
        return _master_audio(decoded[best_idx][1], SAMPLE_RATE)

    def generate(self, text: str, voice: str = "caramel-2-female", seed: int = 697,
                 steps: int = 16, style: str = "normal", schedule: str = "cosine125_180",
                 output: Optional[Path] = None, best_of: int = 4) -> Tuple[Path, float, float]:
        t0 = time.perf_counter()
        wav = self.synthesize(text, voice, seed, steps, style, schedule, best_of)

        if output is None:
            OUT_DIR.mkdir(parents=True, exist_ok=True)
            name = f"{voice}_{time.strftime('%Y%m%d_%H%M%S')}"
            out_path, take = OUT_DIR / f"{name}.wav", 2
            while out_path.exists():
                out_path, take = OUT_DIR / f"{name}_{take}.wav", take + 1
        else:
            output = Path(output)
            if output.suffix.lower() != ".wav":
                output = output.with_name(output.name + ".wav")
            out_path = output if output.is_absolute() else OUT_DIR / output.name
        out_path.parent.mkdir(parents=True, exist_ok=True)
        sf.write(str(out_path), wav, SAMPLE_RATE, subtype="PCM_24")

        elapsed = time.perf_counter() - t0
        duration = len(wav) / SAMPLE_RATE
        return out_path, duration, elapsed


def main():
    global OPUS_CONDITIONING
    parser = argparse.ArgumentParser(description="Caramel-2 speech synthesis (PyTorch port of the MLX original).")
    parser.add_argument("text", help="Text to speak (supports natural punctuation, um/uh, and <p:200>/<p:500>/<p:900>).")
    parser.add_argument("-v", "--voice", choices=VOICES, default="caramel-2-female", help="Voice (default: caramel-2-female).")
    parser.add_argument("--tone", choices=tuple(STYLES), default="normal", help="Delivery tone (default: normal).")
    parser.add_argument("--schedule", choices=tuple(SCHEDULES), default="cosine125_180", help="Guidance schedule.")
    parser.add_argument("-o", "--output", "--out", dest="output", type=Path,
                        help="Output file name, saved inside generations/ (or a full path).")
    parser.add_argument("--seed", type=int, default=697, help="Random seed (default: 697).")
    parser.add_argument("--steps", type=int, default=16, help="Flow steps (default: 16; 10 is faster).")
    parser.add_argument("--best-of", type=int, default=4, choices=(1, 2, 3, 4),
                        help="Parallel candidates to generate and auto-select from (default: 4).")
    parser.add_argument("--device", default=None, help="cuda or cpu (default: cuda if available).")
    parser.add_argument("--no-graphs", action="store_true", help="Run the flow loop eagerly (no CUDA graphs).")
    parser.add_argument("--no-opus", action="store_true",
                        help="Skip the Opus round trip in mastering (the original skips it when ffmpeg is missing).")
    args = parser.parse_args()

    if not args.text.strip():
        parser.error("there is no text to speak")
    if args.steps < 2:
        parser.error("--steps must be at least 2")
    if not (WEIGHTS / "model.safetensors").exists():
        parser.error(f"the model isn't in {WEIGHTS}. Set CARAMEL_WEIGHTS or see README-port.md.")
    OPUS_CONDITIONING = not args.no_opus

    engine = CaramelEngine(device=args.device, cuda_graphs=not args.no_graphs)
    path, duration, elapsed = engine.generate(args.text, voice=args.voice, seed=args.seed, steps=args.steps,
                                              style=args.tone, schedule=args.schedule, output=args.output,
                                              best_of=args.best_of)
    print(f"Saved {path} ({duration:.2f}s audio in {elapsed:.2f}s)")


if __name__ == "__main__":
    main()

# -*- coding: utf-8 -*-
"""Unit tests for tools/pretrained_inspect.py (standard RVC v2 G+D pre-check)."""

from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from infer.lib.safe_load import UnsafeCheckpointError
from tools import pretrained_inspect as pi


class _FakeTensor:
    def __init__(self, *shape: int):
        self.shape = tuple(shape)


def _make_g(
    *,
    feature_dim: int = 768,
    f0: bool = True,
    kernels: tuple[int, ...] = (24, 20, 4, 4),
    channels: tuple[tuple[int, int], ...] = (
        (512, 256),
        (256, 128),
        (128, 64),
        (64, 32),
    ),
    resblocks: bool = True,
    module_prefix: bool = False,
) -> dict:
    p = "module." if module_prefix else ""
    model = {
        f"{p}enc_p.emb_phone.weight": _FakeTensor(192, feature_dim),
    }
    if f0:
        model[f"{p}enc_p.emb_pitch.weight"] = _FakeTensor(256, 192)
        model[f"{p}dec.noise_convs.0.weight"] = _FakeTensor(256, 1, 1)
    for idx, ((in_ch, out_ch), k) in enumerate(zip(channels, kernels)):
        model[f"{p}dec.ups.{idx}.weight_v"] = _FakeTensor(in_ch, out_ch, k)
    if resblocks:
        model[f"{p}dec.resblocks.0.convs1.0.weight_v"] = _FakeTensor(256, 256, 3)
    return {"model": model}


def _make_d(*, count: int = 9, module_prefix: bool = False) -> dict:
    p = "module." if module_prefix else ""
    model = {
        f"{p}discriminators.{i}.convs.0.weight": _FakeTensor(16, 1, 3)
        for i in range(count)
    }
    return {"model": model}


class PretrainedInspectTests(unittest.TestCase):
    def test_accepts_standard_32k_40k_48k_v2(self):
        cases = [
            ((20, 16, 4, 4), "32k"),
            ((16, 16, 4, 4), "40k"),
            ((24, 20, 4, 4), "48k"),
        ]
        for kernels, expected_sr in cases:
            with self.subTest(sr=expected_sr):
                res = pi.inspect_state_dicts(
                    _make_g(kernels=kernels, module_prefix=True),
                    _make_d(count=9, module_prefix=True),
                )
                self.assertTrue(res["ok"], res)
                self.assertEqual(res["sample_rate"], expected_sr)
                self.assertEqual(res["arch"], "rvc-v2-hifigan")
                self.assertTrue(res["f0"])

    def test_rejects_rvc_v1_256_dim(self):
        res = pi.inspect_state_dicts(_make_g(feature_dim=256), _make_d(count=9))
        self.assertFalse(res["ok"])
        self.assertEqual(res["error_code"], "rvc_v1_unsupported")

    def test_rejects_non_f0(self):
        res = pi.inspect_state_dicts(_make_g(f0=False), _make_d(count=9))
        self.assertFalse(res["ok"])
        self.assertEqual(res["error_code"], "non_f0_unsupported")

    def test_rejects_incompatible_vocoder_channels_or_missing_resblocks(self):
        res = pi.inspect_state_dicts(_make_g(resblocks=False), _make_d(count=9))
        self.assertFalse(res["ok"])
        self.assertEqual(res["error_code"], "unsupported_vocoder")

        bad_ch = ((1024, 512), (512, 256), (256, 128), (128, 64))
        res2 = pi.inspect_state_dicts(_make_g(channels=bad_ch), _make_d(count=9))
        self.assertFalse(res2["ok"])
        self.assertEqual(res2["error_code"], "unsupported_vocoder")

    def test_rejects_unknown_upsample_kernels(self):
        res = pi.inspect_state_dicts(_make_g(kernels=(18, 12, 4, 4)), _make_d(count=9))
        self.assertFalse(res["ok"])
        self.assertEqual(res["error_code"], "unsupported_sample_rate")

    def test_rejects_rvc_v1_discriminator_and_other_discriminators(self):
        res_v1 = pi.inspect_state_dicts(_make_g(), _make_d(count=7))
        self.assertFalse(res_v1["ok"])
        self.assertEqual(res_v1["error_code"], "rvc_v1_discriminator")

        res_other = pi.inspect_state_dicts(_make_g(), {"model": {"mpd.0.weight": _FakeTensor(1)}})
        self.assertFalse(res_other["ok"])
        self.assertEqual(res_other["error_code"], "incompatible_discriminator")

    def test_rejects_swapped_gd_and_voice_models(self):
        res_swap = pi.inspect_state_dicts(_make_d(), _make_g())
        self.assertFalse(res_swap["ok"])
        self.assertEqual(res_swap["error_code"], "gd_swapped")

        res_voice = pi.inspect_state_dicts({"weight": {}, "config": []}, _make_d())
        self.assertFalse(res_voice["ok"])
        self.assertEqual(res_voice["error_code"], "voice_model_not_pretrained")

    def test_inspect_files_strictly_calls_safe_torch_load_weights_only_true(self):
        with tempfile.TemporaryDirectory() as tmp:
            g = Path(tmp) / "G.pth"
            d = Path(tmp) / "D.pth"
            g.write_bytes(b"stub")
            d.write_bytes(b"stub")

            calls = []

            def fake_load(path, map_location="cpu", *, weights_only=None, **kwargs):
                calls.append((Path(path), map_location, weights_only))
                return _make_g() if Path(path) == g else _make_d()

            with patch.object(pi, "safe_torch_load", side_effect=fake_load):
                res = pi.inspect_files(g, d)
            self.assertTrue(res["ok"])
            self.assertEqual(res["sample_rate"], "48k")
            self.assertEqual(len(calls), 2)
            self.assertTrue(all(w is True for _, _, w in calls))

    def test_inspect_files_reports_unsafe_checkpoint_cleanly(self):
        with tempfile.TemporaryDirectory() as tmp:
            g = Path(tmp) / "G.pth"
            d = Path(tmp) / "D.pth"
            g.write_bytes(b"bad")
            d.write_bytes(b"bad")
            with patch.object(
                pi,
                "safe_torch_load",
                side_effect=UnsafeCheckpointError(g, "pickle global blocked"),
            ):
                res = pi.inspect_files(g, d)
            self.assertFalse(res["ok"])
            self.assertEqual(res["error_code"], "unsafe_checkpoint")

    def test_cli_json_output(self):
        with tempfile.TemporaryDirectory() as tmp:
            g = Path(tmp) / "G.pth"
            d = Path(tmp) / "D.pth"
            g.write_bytes(b"stub")
            d.write_bytes(b"stub")
            out = []
            with patch.object(
                pi,
                "safe_torch_load",
                side_effect=[_make_g(kernels=(20, 16, 4, 4)), _make_d()],
            ), patch.object(sys.stdout, "write", side_effect=out.append):
                code = pi.main([str(g), str(d)])
            self.assertEqual(code, 0)
            payload = json.loads("".join(out))
            self.assertTrue(payload["ok"])
            self.assertEqual(payload["sample_rate"], "32k")


if __name__ == "__main__":
    unittest.main()

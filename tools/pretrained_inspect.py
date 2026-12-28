"""Safe pre-check for standard RVC v2 third-party pretrained base models (G + D).

Always loads checkpoints via ``infer.lib.safe_load.safe_torch_load(..., weights_only=True)``
and never opts into unrestricted pickle execution.

Usage::

    python tools/pretrained_inspect.py <g_path> <d_path>

Outputs a single JSON object on stdout::

    {"ok": true, "sample_rate": "48k", "arch": "rvc-v2-hifigan", "f0": true}
    {"ok": false, "sample_rate": null, "arch": null, "error_code": "...", "error": "..."}
"""

from __future__ import annotations

import json
import re
import sys
from pathlib import Path
from typing import Any, Dict, Mapping, Optional, Tuple

ROOT = Path(__file__).resolve().parent.parent
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from infer.lib.safe_load import UnsafeCheckpointError, safe_torch_load  # noqa: E402

ARCH_RVC_V2_HIFIGAN = "rvc-v2-hifigan"

# Standard RVC v2 HiFi-GAN NSF upsample kernel sizes (dec.ups.0..3).
# Matches configs/v2/32k.json, configs/v1/40k.json (used by v2 40k), configs/v2/48k.json.
UPSAMPLE_KERNELS_TO_SR: Dict[Tuple[int, ...], str] = {
    (20, 16, 4, 4): "32k",
    (16, 16, 4, 4): "40k",
    (24, 20, 4, 4): "48k",
}

EXPECTED_UPS_CHANNELS: Tuple[Tuple[int, int], ...] = (
    (512, 256),
    (256, 128),
    (128, 64),
    (64, 32),
)

_DISC_RE = re.compile(r"^discriminators\.(\d+)\.")
_UPS_RE = re.compile(r"^dec\.ups\.(\d+)\.(?:weight_v|weight)$")


def _strip_module_prefix(state: Mapping[str, Any]) -> Dict[str, Any]:
    out: Dict[str, Any] = {}
    for k, v in state.items():
        key = k[7:] if isinstance(k, str) and k.startswith("module.") else k
        out[key] = v
    return out


def _tensor_shape(value: Any) -> Optional[Tuple[int, ...]]:
    shape = getattr(value, "shape", None)
    if shape is None:
        return None
    try:
        return tuple(int(dim) for dim in shape)
    except (TypeError, ValueError):
        return None


def _err(code: str, message: str) -> Dict[str, Any]:
    return {
        "ok": False,
        "sample_rate": None,
        "arch": None,
        "error_code": code,
        "error": message,
    }


def _extract_model_dict(ckpt: Any, role: str) -> Tuple[Optional[Dict[str, Any]], Optional[Dict[str, Any]]]:
    if not isinstance(ckpt, Mapping):
        return None, _err(
            "invalid_checkpoint",
            f"{role} 权重文件格式无效：未包含模型参数字典。",
        )
    if "model" not in ckpt or not isinstance(ckpt["model"], Mapping):
        if "weight" in ckpt and "config" in ckpt:
            return None, _err(
                "voice_model_not_pretrained",
                f"{role} 是推理用音色模型，不是训练底模（缺少 model 字典）。",
            )
        return None, _err(
            "missing_model_dict",
            f"{role} 权重文件缺少 model 字典，无法作为 RVC v2 训练底模使用。",
        )
    return _strip_module_prefix(ckpt["model"]), None


def inspect_state_dicts(g_ckpt: Any, d_ckpt: Any) -> Dict[str, Any]:
    """Validate loaded G and D checkpoints for standard RVC v2 HiFi-GAN f0 training."""
    g_model, g_err = _extract_model_dict(g_ckpt, "G")
    if g_err is not None:
        return g_err
    d_model, d_err = _extract_model_dict(d_ckpt, "D")
    if d_err is not None:
        return d_err

    assert g_model is not None and d_model is not None

    # Detect accidental G/D swap before deeper checks.
    if "enc_p.emb_phone.weight" not in g_model and "enc_p.emb_phone.weight" in d_model:
        return _err(
            "gd_swapped",
            "G 与 D 权重文件可能选反了：请确认 G 为生成器权重、D 为判别器权重。",
        )

    # 1. Verify HuBERT v2 768-dim input encoder.
    emb_phone = g_model.get("enc_p.emb_phone.weight")
    emb_shape = _tensor_shape(emb_phone)
    if emb_shape is None or len(emb_shape) != 2:
        return _err(
            "unsupported_arch",
            "G 权重缺少标准 RVC 文本编码器（enc_p.emb_phone.weight），不支持该模型架构。",
        )
    in_dim = emb_shape[1]
    if in_dim == 256:
        return _err(
            "rvc_v1_unsupported",
            "检测到 RVC v1（256 维 HuBERT）底模，当前仅支持标准 RVC v2（768 维 HuBERT）底模。",
        )
    if in_dim != 768:
        return _err(
            "unsupported_feature_dim",
            f"不支持的特征维度（{in_dim} 维），标准 RVC v2 底模要求 768 维 HuBERT 输入。",
        )

    # 2. Verify f0/NSF support.
    if "enc_p.emb_pitch.weight" not in g_model or not any(
        k.startswith("dec.noise_convs.") for k in g_model
    ):
        return _err(
            "non_f0_unsupported",
            "检测到无音高引导（non-f0）底模，当前训练流程仅支持带 f0 音高引导的 RVC v2 底模。",
        )

    # 3. Verify standard HiFi-GAN NSF vocoder and infer sample rate from dec.ups kernels.
    ups_shapes: Dict[int, Tuple[int, ...]] = {}
    for key, tensor in g_model.items():
        m = _UPS_RE.match(key)
        if not m:
            continue
        idx = int(m.group(1))
        # Prefer weight_v when weight_norm is used, otherwise accept plain weight.
        if idx in ups_shapes and not key.endswith(".weight_v"):
            continue
        shape = _tensor_shape(tensor)
        if shape is not None:
            ups_shapes[idx] = shape

    if not ups_shapes or not any(k.startswith("dec.resblocks.") for k in g_model):
        return _err(
            "unsupported_vocoder",
            "检测到非标准 HiFi-GAN 声码器架构（如 RingFormer / RefineGAN / Vocos），暂不支持该类声码器底模。",
        )

    if sorted(ups_shapes.keys()) != [0, 1, 2, 3]:
        return _err(
            "unsupported_vocoder",
            f"G 权重的上采样层数（{len(ups_shapes)} 层）与标准 RVC v2 HiFi-GAN（4 层）不匹配。",
        )

    kernels = []
    for idx in range(4):
        shape = ups_shapes[idx]
        if len(shape) != 3:
            return _err(
                "unsupported_vocoder",
                f"dec.ups.{idx} 权重维度异常，不符合标准 HiFi-GAN 声码器结构。",
            )
        in_ch, out_ch, k_size = shape
        if (in_ch, out_ch) != EXPECTED_UPS_CHANNELS[idx]:
            return _err(
                "unsupported_vocoder",
                f"dec.ups.{idx} 通道数 ({in_ch}->{out_ch}) 与标准 RVC v2 HiFi-GAN 不一致，可能使用了自定义声码器。",
            )
        kernels.append(k_size)

    sample_rate = UPSAMPLE_KERNELS_TO_SR.get(tuple(kernels))
    if sample_rate is None:
        return _err(
            "unsupported_sample_rate",
            f"无法识别采样率（dec.ups 卷积核 {tuple(kernels)}），仅支持标准 32k / 40k / 48k RVC v2 底模。",
        )

    # 4. Verify MultiPeriodDiscriminatorV2 (1 DiscriminatorS + 8 DiscriminatorP = 9 sub-discriminators).
    disc_indices = set()
    for key in d_model.keys():
        m = _DISC_RE.match(key)
        if m:
            disc_indices.add(int(m.group(1)))

    if not disc_indices:
        return _err(
            "incompatible_discriminator",
            "D 权重不包含 MultiPeriodDiscriminatorV2 结构（可能为其他声码器判别器或文件选错）。",
        )
    if disc_indices == set(range(7)):
        return _err(
            "rvc_v1_discriminator",
            "检测到 RVC v1 判别器（7 路周期判别器），请使用 RVC v2 判别器（MultiPeriodDiscriminatorV2，9 路）。",
        )
    if disc_indices != set(range(9)):
        return _err(
            "incompatible_discriminator",
            f"D 判别器分支数（{len(disc_indices)} 路）与标准 MultiPeriodDiscriminatorV2（9 路）不兼容。",
        )

    return {
        "ok": True,
        "sample_rate": sample_rate,
        "arch": ARCH_RVC_V2_HIFIGAN,
        "f0": True,
    }


def inspect_files(g_path: str | Path, d_path: str | Path) -> Dict[str, Any]:
    """Load G and D checkpoints safely (weights_only=True) and inspect compatibility."""
    g_p = Path(g_path)
    d_p = Path(d_path)
    if not g_p.is_file():
        return _err("file_not_found", f"找不到 G 权重文件：{g_p}")
    if not d_p.is_file():
        return _err("file_not_found", f"找不到 D 权重文件：{d_p}")

    try:
        g_ckpt = safe_torch_load(g_p, map_location="cpu", weights_only=True)
    except UnsafeCheckpointError as exc:
        return _err("unsafe_checkpoint", f"G 权重安全校验未通过：{exc}")
    except Exception as exc:
        return _err("load_failed", f"读取 G 权重失败：{exc}")

    try:
        d_ckpt = safe_torch_load(d_p, map_location="cpu", weights_only=True)
    except UnsafeCheckpointError as exc:
        return _err("unsafe_checkpoint", f"D 权重安全校验未通过：{exc}")
    except Exception as exc:
        return _err("load_failed", f"读取 D 权重失败：{exc}")

    return inspect_state_dicts(g_ckpt, d_ckpt)


def main(argv: Optional[list[str]] = None) -> int:
    args = sys.argv[1:] if argv is None else argv
    if len(args) != 2:
        result = _err("usage", "用法：pretrained_inspect.py <G.pth> <D.pth>")
        sys.stdout.write(json.dumps(result, ensure_ascii=False) + "\n")
        return 2
    result = inspect_files(args[0], args[1])
    sys.stdout.write(json.dumps(result, ensure_ascii=False) + "\n")
    return 0 if result.get("ok") else 1


if __name__ == "__main__":
    raise SystemExit(main())

"""Prepare a locally built NSIS installer for the Mirafuwa release process.

This stages and signs files locally. Publishing to GitHub, Cloudflare R2, and
ModelScope remains separate.
"""

from __future__ import annotations

import argparse
import ctypes
import hashlib
import json
import os
import re
import shutil
import subprocess
from pathlib import Path

REPO = Path(__file__).resolve().parents[1]
CONFIG = REPO / "app/src-tauri/tauri.conf.json"


def tool(name: str) -> str:
    executable = shutil.which(name + ".cmd") or shutil.which(name)
    if not executable:
        raise RuntimeError(f"Required tool not found: {name}")
    return executable


def run_json(command: list[str], *, cwd: Path = REPO) -> object:
    result = subprocess.run(
        command, cwd=cwd, capture_output=True, text=True, encoding="utf-8", timeout=300,
    )
    if result.returncode:
        # Do not echo CLI arguments, credential-bearing diagnostics, or signing env.
        raise RuntimeError(f"{Path(command[0]).name} failed (exit {result.returncode})")
    return json.loads(result.stdout)


def digest(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def verify_local_version(source: Path, version: str) -> None:
    """Read the signed PE's fixed version resource using the Windows API."""
    if os.name != "nt":
        raise RuntimeError("Local installer version inspection requires Windows")
    from ctypes import wintypes
    api = ctypes.WinDLL("version", use_last_error=True)
    api.GetFileVersionInfoSizeW.argtypes = [wintypes.LPCWSTR, ctypes.POINTER(wintypes.DWORD)]
    api.GetFileVersionInfoSizeW.restype = wintypes.DWORD
    api.GetFileVersionInfoW.argtypes = [wintypes.LPCWSTR, wintypes.DWORD, wintypes.DWORD, ctypes.c_void_p]
    api.VerQueryValueW.argtypes = [ctypes.c_void_p, wintypes.LPCWSTR,
                                  ctypes.POINTER(ctypes.c_void_p), ctypes.POINTER(wintypes.UINT)]
    size = api.GetFileVersionInfoSizeW(str(source), None)
    buffer = ctypes.create_string_buffer(size)
    pointer, length = ctypes.c_void_p(), wintypes.UINT()
    if (not size or not api.GetFileVersionInfoW(str(source), 0, size, buffer) or
            not api.VerQueryValueW(buffer, "\\", ctypes.byref(pointer), ctypes.byref(length)) or
            length.value < 52):
        raise RuntimeError("Cannot read local installer PE version resource")
    info = ctypes.cast(pointer, ctypes.POINTER(wintypes.DWORD * 13)).contents
    actual = (info[4] >> 16, info[4] & 65535, info[5] >> 16, info[5] & 65535)
    expected = tuple(int(part) for part in version.split(".")) + (0,)
    if info[0] != 0xFEEF04BD or actual != expected:
        raise RuntimeError(f"Local installer product version {actual} does not match {version}")


def prepare(source: Path, output: Path, version: str, provenance: dict) -> dict:
    installer = output / f"RVC Fabric_{version}_x64-setup.exe"
    (output / "release-input.json").unlink(missing_ok=True)
    sidecars = (".sig", ".manifest.json", ".manifest.json.sig", ".release.json")
    for suffix in sidecars:
        Path(str(installer) + suffix).unlink(missing_ok=True)
    shutil.copyfile(source, installer)
    if all(Path(str(source) + suffix).is_file() for suffix in sidecars):
        for suffix in sidecars:
            shutil.copyfile(str(source) + suffix, str(installer) + suffix)
        command = [tool("node"), str(REPO / "scripts/sign_release.mjs"), "verify", str(installer)]
    else:
        if not (os.environ.get("TAURI_SIGNING_PRIVATE_KEY") or os.environ.get("TAURI_SIGNING_PRIVATE_KEY_PATH")):
            raise RuntimeError("Set the existing TAURI_SIGNING_PRIVATE_KEY_PATH or TAURI_SIGNING_PRIVATE_KEY locally")
        if os.environ.get("TAURI_SIGNING_PRIVATE_KEY_PASSWORD") is None:
            raise RuntimeError("Set TAURI_SIGNING_PRIVATE_KEY_PASSWORD locally before signing")
        minimum = os.environ.get("FULL_PACKAGE_MIN_APP_VERSION", "0.0.0")
        command = [tool("node"), str(REPO / "scripts/sign_release.mjs"), "sign", str(installer),
                   version, "full_package", minimum]
    result = subprocess.run(command, cwd=REPO, capture_output=True, text=True, encoding="utf-8")
    if result.returncode:
        raise RuntimeError("Local release signing/verification failed; check the signing settings and sidecars")
    verification = run_json([
        tool("node"), str(REPO / "scripts/verify_setup_signature.mjs"), str(installer), str(CONFIG),
    ])
    if verification["sha256"] != digest(source):
        raise RuntimeError("Installer bytes changed while staging/signing")
    fixed = output / "RVC_Fabric_Setup.exe"
    shutil.copyfile(installer, fixed)
    for path in (installer, fixed):
        (output / (path.name + ".sha256")).write_text(
            f"{verification['sha256']}  {path.name}\n", encoding="utf-8",
        )
    result = {
        **provenance, **verification, "version": version,
        "installer": str(installer), "fixed_installer": str(fixed),
        "published_to_production": False,
    }
    (output / "release-input.json").write_text(
        json.dumps(result, ensure_ascii=False, indent=2) + "\n", encoding="utf-8",
    )
    return result


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", choices=("local",), default="local")
    parser.add_argument("--commit", help="Optional full Git SHA provenance for local builds")
    parser.add_argument("--installer", type=Path, help="Existing local NSIS installer")
    parser.add_argument("--out", type=Path, help="Release staging directory (default: dist/setup-release/local)")
    args = parser.parse_args()
    if args.commit and not re.fullmatch(r"[0-9a-f]{40}", args.commit):
        parser.error("--commit must be a full lowercase Git SHA")
    version = json.loads(CONFIG.read_text(encoding="utf-8"))["version"]
    output = (args.out or REPO / "dist/setup-release/local").resolve()
    output.mkdir(parents=True, exist_ok=True)
    (output / "release-input.json").unlink(missing_ok=True)
    provenance = {"build_source": "local", "source_commit": args.commit}
    source = (args.installer or REPO / "app/src-tauri/target/release/bundle/nsis" /
              f"RVC Fabric_{version}_x64-setup.exe").resolve()
    verify_local_version(source, version)
    if source.resolve() == output / f"RVC Fabric_{version}_x64-setup.exe":
        parser.error("--out must differ from the input installer's directory")
    result = prepare(source, output, version, provenance)
    print(json.dumps({**result, "signature": "[verified; see release-input.json]"}, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (OSError, ValueError, KeyError, RuntimeError, subprocess.TimeoutExpired) as error:
        raise SystemExit(str(error)) from None

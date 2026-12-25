"""Local staging and signing checks for prepare_setup_release.py."""

import importlib.util
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

SCRIPT = Path(__file__).resolve().parents[1] / "scripts/prepare_setup_release.py"
SPEC = importlib.util.spec_from_file_location("prepare_setup_release", SCRIPT)
release = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(release)


class LocalReleasePreparationTests(unittest.TestCase):
    def test_missing_key_does_not_leave_previous_release_metadata(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            source = root / "source.exe"
            source.write_bytes(b"test")
            output = root / "out"
            output.mkdir()
            (output / "release-input.json").write_text('{"signature_verified":true}')
            (output / "RVC Fabric_2.0.0_x64-setup.exe.sig").write_text("stale signature")
            with patch.dict(release.os.environ, {}, clear=True), self.assertRaises(RuntimeError):
                release.prepare(source, output, "2.0.0", {})
            self.assertFalse((output / "release-input.json").exists())
            self.assertFalse((output / "RVC Fabric_2.0.0_x64-setup.exe.sig").exists())

    def test_cnb_source_is_removed(self):
        with tempfile.TemporaryDirectory() as temp:
            argv = ["prepare_setup_release.py", "--source", "cnb", "--out", temp]
            with patch("sys.argv", argv), self.assertRaises(SystemExit) as ctx:
                release.main()
            self.assertNotEqual(ctx.exception.code, 0)

    def test_failed_local_version_check_invalidates_previous_release_metadata(self):
        with tempfile.TemporaryDirectory() as temp:
            output = Path(temp)
            previous = output / "release-input.json"
            previous.write_text('{"signature_verified":true}')
            argv = ["prepare_setup_release.py", "--source", "local", "--installer", str(output / "missing.exe"),
                    "--out", str(output)]
            with patch("sys.argv", argv), patch.object(
                    release, "verify_local_version", side_effect=RuntimeError("version mismatch")):
                with self.assertRaisesRegex(RuntimeError, "version mismatch"):
                    release.main()
            self.assertFalse(previous.exists())


if __name__ == "__main__":
    unittest.main()

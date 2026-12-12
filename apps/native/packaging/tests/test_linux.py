"""Exercise Linux launchers and desktop installation without a release build."""

import importlib.util
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch


SOURCE = Path(__file__).resolve().parents[1] / "linux/package.py"
spec = importlib.util.spec_from_file_location("linux_package", SOURCE)
package = importlib.util.module_from_spec(spec)
spec.loader.exec_module(package)


@unittest.skipUnless(sys.platform.startswith("linux"), "Linux launcher scripts")
class LinuxLaunchers(unittest.TestCase):
    def test_launchers_forward_arguments_and_keep_helpers_beside_editor(self):
        with tempfile.TemporaryDirectory(prefix="powermove test ") as directory:
            root = Path(directory)
            binaries = root / "release"
            package.write_executable(
                binaries / package.APP_BINARY,
                """#!/bin/sh
set -eu
for tool in pm-glsl-compiler ffmpeg ffprobe; do
    test -x "$(dirname "$0")/$tool"
done
speech="$(dirname "$0")/transcribe"
test -d "$speech" || speech="$(dirname "$0")/../lib/powermove/transcribe"
test -f "$speech/contract.json" && test -f "$speech/libtranscribe.so" && test -f "$speech/licenses/LICENSE" || exit 1
printf '%s\\0' "$@"
""",
            )
            for helper in (*package.HELPERS, "ffmpeg", "ffprobe"):
                package.write_executable(binaries / helper, "#!/bin/sh\nexit 0\n")
            stage = root / "tarball"
            speech = root / "speech"
            (speech / "licenses").mkdir(parents=True)
            for name in ("libtranscribe.so", "contract.json", "licenses/LICENSE"):
                (speech / name).touch()
            with patch.dict(os.environ, {"PATH": str(binaries)}):
                package.stage_payload(stage, binaries, speech)
            appdir = root / "AppDir"
            package.write_appdir(appdir, stage)
            prefix = root / "local prefix"
            subprocess.run(
                [stage / "install.sh", prefix],
                check=True,
                env={**os.environ, "HOME": directory, "XDG_DATA_HOME": str(prefix / "share")},
                capture_output=True,
            )
            desktop = prefix / f"share/applications/{package.APP_ID}.desktop"
            self.assertIn(f'Exec="{prefix}/bin/powermove" %u', desktop.read_text().splitlines())
            for launcher in [stage / "powermove", appdir / "AppRun", prefix / "bin/powermove"]:
                alias = root / f"alias-{launcher.parent.name}"
                alias.symlink_to(launcher)
                for args in [
                    ["--profile", "/tmp/test profile", "file:///tmp/test%20project.pmv"],
                    ["--export", "clip $1.pmv", "render 1.mp4"],
                    ["--powermove-mcp", "--profile", "/tmp/test profile"],
                ]:
                    with self.subTest(launcher=launcher, args=args):
                        output = subprocess.check_output([alias, *args], cwd=root)
                        self.assertEqual(output, b"".join(os.fsencode(a) + b"\0" for a in args))

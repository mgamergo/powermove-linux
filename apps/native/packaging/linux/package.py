#!/usr/bin/env python3
"""Build Powermove's Linux release binaries and assemble a tarball/AppImage."""

import argparse
import gzip
import hashlib
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile
import urllib.request

HERE = Path(__file__).resolve().parent
NATIVE = HERE.parents[1]
ROOT = NATIVE.parents[1]
APP_ID = "com.powermove.native"
APP_BINARY = "powermove-native"
HELPERS = ("pm-glsl-compiler",)
PACKAGE_BASENAME = "powermove-linux-x86_64"
APPIMAGE_NAME = "Powermove-x86_64.AppImage"
# Keep in sync with pm-transcribe's ABI and the Flatpak manifest.
TRANSCRIBE_URL = "https://registry.npmjs.org/@transcribe-cpp/linux-x64-cpu-vulkan/-/linux-x64-cpu-vulkan-0.6.0.tgz"
TRANSCRIBE_SHA256 = "2dccc0b66ebd438f0972bdd3f1af0208b51261cb2cda96fa268a8334e0d42da2"


def run(args, cwd=None, env=None):
    print("+", " ".join(str(arg) for arg in args), flush=True)
    subprocess.run([str(arg) for arg in args], cwd=cwd, env=env, check=True)


def cargo_build(target_dir, profile):
    env = os.environ.copy()
    env["CARGO_TARGET_DIR"] = str(target_dir)
    run(["bun", "install", "--frozen-lockfile"], cwd=ROOT / "apps/native/js/v4")
    run(
        [
            "cargo",
            "+1.96.1",
            "build",
            "--locked",
            "--profile",
            profile,
            "--manifest-path",
            ROOT / "apps/native/Cargo.toml",
            "-p",
            "pm-native-app",
            "--features",
            "telemetry",
        ],
        cwd=ROOT,
        env=env,
    )
    run(
        [
            "cargo",
            "+1.96.1",
            "build",
            "--locked",
            "--profile",
            profile,
            "--manifest-path",
            ROOT / "engine/Cargo.toml",
            "-p",
            "pm-glsl",
            "--bin",
            "pm-glsl-compiler",
        ],
        cwd=ROOT,
        env=env,
    )


def copy_file(source, destination, executable=None):
    destination.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(source, destination)
    if executable is None:
        executable = os.access(source, os.X_OK)
    destination.chmod(0o755 if executable else 0o644)


def copy_tree(source, destination):
    for path in sorted(source.rglob("*")):
        if path.is_file():
            copy_file(path, destination / path.relative_to(source), path.stat().st_mode & 0o111 != 0)


def write_executable(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)
    path.chmod(0o755)


def write_payload_launcher(path):
    write_executable(
        path,
        '#!/bin/sh\nhere=$(CDPATH= cd -- "$(dirname -- "$(readlink -f "$0")")" && pwd)\nexec "$here/usr/bin/powermove-native" "$@"\n',
    )


def stage_transcribe(work, archive):
    if archive is None:
        archive = work / "transcribe.tgz"
        with urllib.request.urlopen(TRANSCRIBE_URL, timeout=90) as response, archive.open("wb") as out:
            shutil.copyfileobj(response, out)
    with archive.open("rb") as source:
        if hashlib.file_digest(source, "sha256").hexdigest() != TRANSCRIBE_SHA256:
            raise ValueError("transcribe.cpp Linux runtime checksum mismatch")
        source.seek(0)
        with tarfile.open(fileobj=source, mode="r:gz") as package:
            package.extractall(work, filter="data")
    return work / "package"


def stage_payload(stage, binary_dir, speech, notices=None):
    usr = stage / "usr"
    binaries = [APP_BINARY, *HELPERS]
    for name in binaries:
        source = binary_dir / name
        if not source.is_file() or not os.access(source, os.X_OK):
            raise ValueError(f"missing built executable: {source}")
        copy_file(source, usr / "bin" / name, True)
    for name in ("ffmpeg", "ffprobe"):
        source = shutil.which(name)
        if source is None:
            raise ValueError(f"{name} is required on PATH for media thumbnails and proxies")
        copy_file(Path(source), usr / "bin" / name, True)
    # Keep the ggml CPU/Vulkan backends and their licenses with libtranscribe.so.
    (usr / "lib/powermove").mkdir(parents=True, exist_ok=True)
    speech.rename(usr / "lib/powermove/transcribe")
    copy_file(HERE / f"{APP_ID}.desktop", usr / "share/applications" / f"{APP_ID}.desktop")
    copy_file(HERE / f"{APP_ID}.metainfo.xml", usr / "share/metainfo" / f"{APP_ID}.metainfo.xml")
    copy_file(HERE / f"{APP_ID}.xml", usr / "share/mime/packages" / f"{APP_ID}.xml")
    copy_tree(HERE / "icons/hicolor", usr / "share/icons/hicolor")
    copy_file(ROOT / "LICENSE", usr / "share/doc/powermove/copyright")
    if notices is not None:
        copy_tree(notices, usr / "share/doc/powermove")
    write_payload_launcher(stage / "powermove")
    write_executable(
        stage / "install.sh",
        r'''#!/bin/sh
set -eu
prefix_input=${1:-"$HOME/.local"}
case $prefix_input in
  *%*)
    printf '%s\n' "install.sh: installation prefixes containing '%' are not supported" >&2
    printf '%s\n' "install.sh: choose a prefix without '%' because desktop Exec entries reserve that character" >&2
    exit 2
    ;;
esac
root=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
mkdir -p "$prefix_input"
prefix=$(CDPATH= cd -- "$prefix_input" && pwd)
case $prefix in
  *%*)
    printf '%s\n' "install.sh: installation prefixes containing '%' are not supported" >&2
    printf '%s\n' "install.sh: choose a prefix without '%' because desktop Exec entries reserve that character" >&2
    exit 2
    ;;
esac
mkdir -p "$prefix/bin" "$prefix/lib/powermove" "$prefix/share"

fail_before_desktop() {
  printf 'install.sh: %s\n' "$1" >&2
  printf '%s\n' 'install.sh: installation stopped before updating desktop integration files' >&2
  exit 1
}

install_binary() {
  source=$1
  target=$2
  temporary="$target.install.$$"
  rm -f "$temporary"
  if ! cp "$source" "$temporary"; then
    rm -f "$temporary"
    fail_before_desktop "could not copy $source to $target"
  fi
  if ! chmod 755 "$temporary"; then
    rm -f "$temporary"
    fail_before_desktop "could not make $target executable"
  fi
  if ! mv -f "$temporary" "$target"; then
    rm -f "$temporary"
    fail_before_desktop "could not replace $target"
  fi
}

install_binary "$root/usr/bin/powermove-native" "$prefix/lib/powermove/powermove-native"
install_binary "$root/usr/bin/pm-glsl-compiler" "$prefix/lib/powermove/pm-glsl-compiler"
install_binary "$root/usr/bin/ffmpeg" "$prefix/lib/powermove/ffmpeg"
install_binary "$root/usr/bin/ffprobe" "$prefix/lib/powermove/ffprobe"
speech="$prefix/lib/powermove/transcribe"
mkdir -p "$speech/licenses"
for file in "$root/usr/lib/powermove/transcribe/"*.so; do
  install_binary "$file" "$speech/${file##*/}"
done
cp "$root/usr/lib/powermove/transcribe/licenses/"* "$speech/licenses/"
cp "$root/usr/lib/powermove/transcribe/contract.json" "$speech/"

write_launcher() {
cat <<'LAUNCHER'
#!/bin/sh
here=$(CDPATH= cd -- "$(dirname -- "$(readlink -f "$0")")" && pwd)
exec "$here/../lib/powermove/powermove-native" "$@"
LAUNCHER
}
launcher_target="$prefix/bin/powermove"
launcher_temporary="$launcher_target.install.$$"
rm -f "$launcher_temporary"
if ! write_launcher > "$launcher_temporary"; then
  rm -f "$launcher_temporary"
  fail_before_desktop "could not write $launcher_target"
fi
if ! chmod 755 "$launcher_temporary"; then
  rm -f "$launcher_temporary"
  fail_before_desktop "could not make $launcher_target executable"
fi
if ! mv -f "$launcher_temporary" "$launcher_target"; then
  rm -f "$launcher_temporary"
  fail_before_desktop "could not replace $launcher_target"
fi

if ! cp -R "$root/usr/share/." "$prefix/share/"; then
  printf '%s\n' 'install.sh: could not copy desktop integration files' >&2
  exit 1
fi
desktop="$prefix/share/applications/com.powermove.native.desktop"
escape_exec() {
  printf '%s' "$1" | sed \
    -e 's/\\/\\\\/g' \
    -e 's/"/\\"/g' \
    -e 's/`/\\`/g' \
    -e 's/\$/\\$/g' \
    -e 's/%/%%/g' | sed 's/\\/\\\\/g'
}
escape_sed_replacement() {
  printf '%s' "$1" | sed 's/[\\&|]/\\&/g'
}
if [ -f "$desktop" ]; then
  quoted=\"$(escape_exec "$prefix/bin/powermove")\"
  quoted=$(escape_sed_replacement "$quoted")
  sed -i "s|^Exec=powermove-native %u$|Exec=$quoted %u|" "$desktop"
fi
if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database "$prefix/share/applications" 2>/dev/null || true
fi
if command -v update-mime-database >/dev/null 2>&1; then
  update-mime-database "$prefix/share/mime" >/dev/null
fi
printf '%s\n' "Powermove installed under $prefix"
printf '%s\n' "Run '$prefix/bin/powermove' or add '$prefix/bin' to PATH."
''',
    )


def deterministic_tar(root, output):
    output.parent.mkdir(parents=True, exist_ok=True)
    paths = [root, *sorted(root.rglob("*"))]
    with output.open("wb") as raw:
        with gzip.GzipFile(filename="", mode="wb", fileobj=raw, mtime=0) as compressed:
            with tarfile.open(fileobj=compressed, mode="w", format=tarfile.PAX_FORMAT) as archive:
                for path in paths:
                    arcname = path.relative_to(root.parent)
                    info = archive.gettarinfo(str(path), str(arcname))
                    info.uid = info.gid = 0
                    info.uname = info.gname = ""
                    info.mtime = 0
                    if path.is_dir():
                        info.mode = 0o755
                        archive.addfile(info)
                    elif path.is_file():
                        info.mode = 0o755 if os.access(path, os.X_OK) else 0o644
                        with path.open("rb") as data:
                            archive.addfile(info, data)
                    else:
                        raise ValueError(f"unsupported package entry: {path}")


def write_appdir(appdir, staged):
    shutil.copytree(staged / "usr", appdir / "usr")
    copy_file(staged / "usr/share/applications" / f"{APP_ID}.desktop", appdir / f"{APP_ID}.desktop")
    copy_file(
        staged / "usr/share/icons/hicolor/256x256/apps" / f"{APP_ID}.png",
        appdir / f"{APP_ID}.png",
    )
    (appdir / "usr/share/metainfo" / f"{APP_ID}.appdata.xml").symlink_to(
        f"{APP_ID}.metainfo.xml"
    )
    write_payload_launcher(appdir / "AppRun")


def build_appimage(staged, output, tool, work, runtime=None):
    appdir = work / (output.stem + ".AppDir")
    appdir.mkdir()
    write_appdir(appdir, staged)
    env = os.environ.copy()
    env.setdefault("APPIMAGE_EXTRACT_AND_RUN", "1")
    env.setdefault("ARCH", "x86_64")
    if runtime is not None:
        env["APPIMAGETOOL_RUNTIME_FILE"] = str(runtime)
    command = [tool]
    if runtime is not None:
        command.extend(["--runtime-file", runtime])
    command.extend([appdir, output])
    run(command, env=env)
    shutil.rmtree(appdir)


def parse_args():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, default=ROOT / "dist/linux", help="artifact output directory")
    parser.add_argument("--cargo-target-dir", type=Path, default=os.environ.get("CARGO_TARGET_DIR", ROOT / "target/native"), help="Cargo target directory for the release build")
    parser.add_argument("--skip-build", action="store_true", help="reuse binaries already in the Cargo target directory")
    parser.add_argument("--appimagetool", type=Path, default=os.environ.get("APPIMAGETOOL"), help="appimagetool executable; otherwise PATH is searched")
    parser.add_argument("--appimage-runtime", type=Path, default=os.environ.get("APPIMAGETOOL_RUNTIME_FILE"), help="type2-runtime file for appimagetool; otherwise it downloads its runtime")
    parser.add_argument("--require-appimage", action="store_true", help="fail instead of only writing the tarball when appimagetool is unavailable")
    parser.add_argument("--transcribe-archive", type=Path, help="use the pinned Linux transcribe.cpp tarball from disk instead of downloading it")
    parser.add_argument("--notices", type=Path, help="directory of third-party notices to ship under usr/share/doc/powermove")
    return parser.parse_args()


def main():
    args = parse_args()
    if os.uname().machine != "x86_64":
        raise ValueError("the Linux packaging layout is currently x86_64-only")
    target_dir = Path(args.cargo_target_dir).resolve()
    output = args.output.resolve()
    if not args.skip_build:
        cargo_build(target_dir, "release")
    binary_dir = target_dir / "release"
    output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".powermove-package-", dir=output) as temporary:
        temporary = Path(temporary)
        staged = temporary / PACKAGE_BASENAME
        staged.mkdir()
        stage_payload(staged, binary_dir, stage_transcribe(temporary, args.transcribe_archive), args.notices)
        tarball = output / f"{PACKAGE_BASENAME}.tar.gz"
        deterministic_tar(staged, tarball)
        print(f"wrote {tarball}")
        tool = args.appimagetool or shutil.which("appimagetool")
        if tool is None:
            message = "appimagetool not found; wrote the tarball only (set APPIMAGETOOL or use --appimagetool)"
            if args.require_appimage:
                raise ValueError(message)
            print(message)
        else:
            appimage = output / APPIMAGE_NAME
            runtime = Path(args.appimage_runtime).resolve() if args.appimage_runtime else None
            build_appimage(staged, appimage, Path(tool), temporary, runtime)
            print(f"wrote {appimage}")


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        print(f"package.py: {error}", file=sys.stderr)
        sys.exit(1)

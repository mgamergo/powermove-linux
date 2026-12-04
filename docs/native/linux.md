# Build and run Powermove on Linux

The Linux editor builds from `apps/native` for x86_64. It uses GPUI's Wayland
and X11 backends with wgpu. The shared dock workspace opens by default.
Its viewer uses `pm-engine-service` to render SDR preview frames on the
window's GPU device.
The viewer queues pipeline warm-up when a composition changes. Opening a
project can take longer with a cold shader cache or large embedded media.

## Dependencies

On Ubuntu 26.04, with Rustup installed:

```sh
sudo apt install build-essential pkg-config clang libclang-dev cmake \
  libavcodec-dev libavformat-dev libavutil-dev libswscale-dev ffmpeg \
  libasound2-dev fontconfig fonts-dejavu-core \
  libwayland-dev libxcb1-dev libxcb-xkb-dev libxkbcommon-dev libxkbcommon-x11-dev \
  libvulkan1 mesa-vulkan-drivers xdg-desktop-portal xdg-desktop-portal-gtk \
  libdbus-1-dev xdg-utils
```

Use the Vulkan driver for your GPU. FFmpeg must include `libx264` for H.264
export. The file chooser needs a running desktop portal and a FileChooser
backend for your session. GPUI also handles clipboard and file drops through
the desktop session. The commands use Rust 1.96.1, the version pinned in
`apps/native/rust-toolchain.toml`.

## Editor

Run these commands from the repository root:

```sh
export PATH="$HOME/.cargo/bin:$PATH"
rustup toolchain install 1.96.1 --profile minimal
export CARGO_TARGET_DIR="$PWD/target/native"
cargo +1.96.1 build --locked --manifest-path apps/native/Cargo.toml -p pm-native-app
cargo +1.96.1 build --locked --manifest-path engine/Cargo.toml -p pm-glsl --bin pm-glsl-compiler

"$CARGO_TARGET_DIR/debug/powermove-native"
"$CARGO_TARGET_DIR/debug/powermove-native" --profile /tmp/powermove-test-profile /path/to/project.pmv
```

The editor stores its profile under
`${XDG_DATA_HOME:-$HOME/.local/share}/powermove/native`. Use `--profile` to
open an isolated profile. Launch without a project path to open Welcome or to
restore the project windows open when the app last quit.

One app instance owns a profile. A second `powermove-native` invocation with
the same profile sends its project path or `file://` URI to the running app
over a per-profile Unix socket and exits successfully. The running app focuses
the project when it is already open, reuses an empty window, or opens another
project window. Linux has one project per window; native tab groups and window
geometry restoration are still pending. New Project, Open and Open Recent use
the current window when it is empty and otherwise open a window. Each window's
menus and shortcuts act on that window. Closing or quitting a dirty project
asks whether to save, discard or cancel. Quitting keeps the open project list
in the profile's `windows.json`, and the next launch reopens those projects.

### Per-user locations

Linux follows the XDG Base Directory Specification. Relative or empty
`XDG_*_HOME` values are ignored in favor of the specification's defaults.

- Configuration: `${XDG_CONFIG_HOME:-$HOME/.config}/powermove`.
- Data: `${XDG_DATA_HOME:-$HOME/.local/share}/powermove` (the `native`
  profile, cross-profile project locks under `locks`, and the engine corpus
  under `Powermove Engine Corpus`). During the lock-root transition a
  writable open also takes the pre-XDG lock under the account home's
  `.local/share/powermove/locks` when that is a different location, so an
  older Linux build and this build cannot both write the same project.
- Cache: `${XDG_CACHE_HOME:-$HOME/.cache}/powermove` (generated media and
  model corpora, custom FFmpeg tool builds, and other engine
  tool caches).

A `--profile` override still wins over the default data location. Engine
corpus and media-corpus environment overrides (`PM_CORPUS_ROOT`,
`PM_ENGINE_CORPUS_ROOT`, `PM_MEDIA_CORPUS`, `PM_MODEL_CORPUS` and
`PM_FFMPEG_DIR`) keep their existing meanings. On Linux the FFmpeg test and
media tools use `$XDG_CACHE_HOME/powermove/ffmpeg/out/bin` when that custom
toolchain exists and the system `ffmpeg`/`ffprobe` otherwise.

### Credentials and provider sign-in

Powermove-managed provider credentials use the desktop Secret Service through
the `keyring` crate's synchronous D-Bus backend (GNOME Keyring, KWallet, or
another `org.freedesktop.secrets` provider). There is no plain-file fallback:
when the session bus or Secret Service is unavailable or locked, the operation
fails with an error asking the person to start or unlock that provider. The
development-only fake/refused keychain lanes are unchanged.

ChatGPT sign-in validates OpenAI's returned HTTPS sign-in URL and opens it with
`xdg-open`. The OAuth redirect and login completion remain owned by the Codex
runtime, as on macOS; Powermove polls Codex's `account/login/*` state and does
not implement a second loopback listener. Claude sign-in is likewise owned by
the Claude runtime's `auth login` command. Runtime credential stores stay in
their isolated profile homes; Powermove does not copy them into its own Secret
Service items. The macOS Powermove-account and extension secret stores are not
wired yet because those desktop modules are still macOS-only.

The managed Codex/Claude runtime installer still has reviewed npm pins only for
macOS binaries, so a default Linux install cannot yet download those runtimes.
`CODEX_BINARY` and `CLAUDE_BINARY` overrides are honored first; with a Linux
binary supplied there, the browser sign-in flow above is the intended path.

The dock hosts the shared native timeline and canvas tools, plus the
authored Viewer, Project, Properties, Effect Controls, Effects, Settings,
Agent and Export panels. Ctrl is the primary menu shortcut modifier.
New Project creates a composition. Import Media retains the original and
places a layer. File drops use the shared import pipeline for batches,
folders, image sequences and SVGs; a drop away from a more specific target
places media at the playhead. You can also drag an asset from Project to the
timeline. Project grid thumbnails are generated under the profile's media
cache and drawn for image, video and audio assets. Ctrl+C/Ctrl+V copy and
paste selected layers or keyframes inside the application; panel text fields
use the system clipboard. Workspace arrangements are read from and written
to the kernel workspace store, so a project's saved layout and named
workspace settings follow the same model as macOS. Drag the ruler to scrub,
select a layer to edit it on canvas, and press Space to play or pause. Save
writes a portable `.pmv` project.

See [linux-test-matrix.md](linux-test-matrix.md) for the current manual
input and layout matrix.

Settings, Agent and Export open in auxiliary GPUI windows. Ctrl+E opens
Export. Destination pickers use the desktop portal. The Export panel renders
MP4/H.264, QuickTime/ProRes, WebM/VP9, PNG sequences, still PNGs and portable
`.pmv` projects; it also supports overwrite confirmation with archiving,
progress/cancel, queueing and queued rendering.

The simple editor can still be launched through the environment.

```sh
POWERMOVE_LINUX_SIMPLE_EDITOR=1 "$CARGO_TARGET_DIR/debug/powermove-native"
```

The `--workspace-preview` flag remains an alias for the dock workspace.

## Project save safety

Project saves use Linux `renameat2` where the volume supports it:
`RENAME_EXCHANGE` replaces the project atomically and `RENAME_NOREPLACE`
takes a new name without replacing a file that arrives first. Support is
proven with one-byte files beside the project during every save, not inferred
from the filesystem type; current ext4, btrfs, XFS, tmpfs and f2fs volumes
generally support both operations. Where the probe fails, the save uses the
existing hard-link or exclusive-copy route instead. Files and their parent
directories are synced with `fsync` (Linux has no separate `F_FULLFSYNC`;
`fsync` is the durable sync request). Linux `user.*` extended attributes mark
incomplete copies and retained versions where the filesystem supports them;
without them recovery conservatively leaves unidentified files in place.
Interrupted-save records use the machine ID and `/proc` process start times
to tell a dead writer from a reused process number.

## Linux packages

`apps/native/packaging/linux/package.py` builds the release editor and shader
compiler, then writes a tarball and, when appimagetool is available, an
AppImage. The package script copies the host's `ffmpeg` and `ffprobe` tools
because media workers resolve them next to the editor executable. GUI panel
JavaScript and built-in WGSL shaders are compiled into the editor; the GLSL
compiler is an external helper copied next to it. Other shared libraries are
not vendored: the artifacts still require the distribution packages listed in
[Dependencies](#dependencies), including the FFmpeg library sonames used at
build time.

The staged `ffmpeg` and `ffprobe` executables come from the build host. The
reviewed host build is a GPL build (`--enable-gpl`); the exact binaries can
differ by host. Before any distribution, verify those exact binaries'
licences and supply the required notices and corresponding source. See
[FFmpeg's legal page](https://ffmpeg.org/legal.html).

```sh
export PATH="$HOME/.cargo/bin:$PATH"
export CARGO_TARGET_DIR="$PWD/target/native"
(cd apps/native/js/v4 && bun install --frozen-lockfile)
python3 apps/native/packaging/linux/package.py --output dist/linux
```

If appimagetool is not on `PATH`, pass it explicitly. On x86_64 the outputs
are `powermove-linux-x86_64.tar.gz` and `Powermove-x86_64.AppImage`:

```sh
python3 apps/native/packaging/linux/package.py \
  --output dist/linux \
  --appimagetool /path/to/appimagetool-x86_64.AppImage \
  --require-appimage
```

The tarball can run in place or install into a prefix (`$HOME/.local` by
default). The installer copies the editor and its helper executables into
`lib/powermove`, exposes only the `powermove` launcher in `bin`, copies the
desktop entry, icons, MIME type and AppStream metadata, refreshes the user
caches when the tools are present, and rewrites the desktop entry to the
installed launcher.

```sh
tar -xzf powermove-linux-x86_64.tar.gz
./powermove-linux-x86_64/powermove
./powermove-linux-x86_64/install.sh
xdg-mime default com.powermove.native.desktop application/vnd.powermove.project
```

To uninstall a prefix installation, remove Powermove's installed files
(adjust `prefix` if a different prefix was used), then refresh the
desktop, MIME and icon caches when their tools are available:

```sh
prefix="$HOME/.local"
rm -f \
  "$prefix/bin/powermove" \
  "$prefix/lib/powermove/powermove-native" \
  "$prefix/lib/powermove/pm-glsl-compiler" \
  "$prefix/lib/powermove/ffmpeg" \
  "$prefix/lib/powermove/ffprobe"
rm -f \
  "$prefix/share/applications/com.powermove.native.desktop" \
  "$prefix/share/metainfo/com.powermove.native.metainfo.xml" \
  "$prefix/share/mime/packages/com.powermove.native.xml" \
  "$prefix/share/doc/powermove/copyright" \
  "$prefix/share/icons/hicolor/16x16/apps/com.powermove.native.png" \
  "$prefix/share/icons/hicolor/22x22/apps/com.powermove.native.png" \
  "$prefix/share/icons/hicolor/24x24/apps/com.powermove.native.png" \
  "$prefix/share/icons/hicolor/32x32/apps/com.powermove.native.png" \
  "$prefix/share/icons/hicolor/48x48/apps/com.powermove.native.png" \
  "$prefix/share/icons/hicolor/64x64/apps/com.powermove.native.png" \
  "$prefix/share/icons/hicolor/128x128/apps/com.powermove.native.png" \
  "$prefix/share/icons/hicolor/256x256/apps/com.powermove.native.png" \
  "$prefix/share/icons/hicolor/512x512/apps/com.powermove.native.png"
rmdir "$prefix/lib/powermove" "$prefix/share/doc/powermove" 2>/dev/null || true
for size in 16x16 22x22 24x24 32x32 48x48 64x64 128x128 256x256 512x512; do
  rmdir "$prefix/share/icons/hicolor/$size/apps" \
    "$prefix/share/icons/hicolor/$size" 2>/dev/null || true
done
if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database "$prefix/share/applications"
fi
if command -v update-mime-database >/dev/null 2>&1; then
  update-mime-database "$prefix/share/mime"
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
  gtk-update-icon-cache -f -t "$prefix/share/icons/hicolor"
fi
```

The desktop entry passes `%u`; the Linux launcher accepts a local path or a
`file://` URI. Opening a `.pmv` while Powermove is already running is forwarded
to the running instance through the per-profile single-instance routing
service, which focuses an existing window or opens another project window.
`xdg-open` and the OpenURI portal behavior for links and revealing files come
from GPUI's Linux platform layer.

Sparkle is not built or enabled on Linux. These packages have no automatic
updater; replace the tarball/AppImage with a newer artifact or use a future
distribution package. Flatpak packaging and publish/update automation remain
out of scope.

### GPU and playback diagnostics

The window and preview share a device and queue. On a hybrid system, GPUI
tries the compositor's adapter first when it can identify it, then other
surface-compatible hardware. Set `ZED_DEVICE_ID` to prioritize a PCI device
ID for the editor. GPUI can fall back if that adapter cannot present to the
window or meet the device requirements. Use `vulkaninfo --summary` to find
the `deviceID` values. `ZED_DEVICE_ID` applies to the window and viewer. The
headless exporter requests its own high-performance Vulkan adapter.

```sh
ZED_DEVICE_ID=0x1114 PM_LINUX_PREVIEW_TRACE=1 \
  "$CARGO_TARGET_DIR/debug/powermove-native" --profile /tmp/powermove-test-profile /path/to/project.pmv
```

`PM_LINUX_PREVIEW_TRACE` prints the selected adapter, preview render times
in milliseconds, and the video and audio media times when each playback
frame is ready. The viewer currently renders at up to 960 pixels on the
longest edge.

The agent tests are live-only. They wait for a signed-in provider, and a
runner has no session to sign in with, so without `PM_AGENT_LIVE=1` each one
prints the test it skipped and returns, and the suite still passes. Set it on
a box with a signed-in agent to run them for real:

```sh
PM_AGENT_LIVE=1 cargo +1.96.1 test --locked --manifest-path apps/native/Cargo.toml \
  -p pm-builtins --lib -- agent_tests
```

### Hardware video acceleration

Linux decoding is software by default. It is measurably faster than the
hardware download path at 4K on the validation hardware. Explicitly selecting
`PM_HWACCEL=vaapi` or `PM_HWACCEL=nvdec` enables FFmpeg hardware decoding for
opaque 8-bit 4:2:0 H.264 and HEVC: VA-API on AMD or Intel, or CUDA/NVDEC on
NVIDIA. The decoded hardware frame is downloaded and repacked without chroma
resampling, so the decoder still delivers the same planar CPU frame layout,
cropping and colour metadata as the software decoder. Layered HEVC alpha
stays on the software decoder because hardware decoding drops its alpha
layer. If device creation, decoder opening, decoding, cropping, or frame
download fails, the failed hardware decoder is closed and the session retries
once before using the software FFmpeg decoder for that stream. Hardware frames
are therefore a CPU-offload choice, not zero-copy and not a throughput choice.

Linux export uses `h264_nvenc`/`hevc_nvenc` or `h264_vaapi`/`hevc_vaapi` for
opaque 8-bit 4:2:0 H.264 and HEVC when a one-frame probe of the exact codec,
size, rate, bit rate and colour tags succeeds. The probe encodes a tagged raw
NV12 frame with known luma and asymmetric chroma, decodes it again, checks
those sample values, and requires matching colour tags. An encoder that opens
but corrupts the picture, changes range, exchanges chroma channels, or loses
tags is rejected; probe results are cached for the process. Failed probes and
unsupported settings use `libx264`/`libx265`. Ten-bit HEVC, alpha, and
top-left-sited 4:2:0 chroma (including HDR delivery) currently remain on the
software encoders because these hardware encoder paths cannot preserve those
output contracts.

`PM_HWACCEL` controls decode and encode separately:

- `auto` (default): software decode; probe NVENC and VA-API encode, using
  `PM_GPU_ADAPTER` as a vendor hint for probe order where the adapter name
  identifies NVIDIA, AMD, or Intel. `PM_NVENC_GPU` selects the CUDA ordinal
  passed to NVENC (default 0) independently of the Vulkan adapter selection.
- `off`: always use software decode and encode.
- `vaapi`: probe VA-API decode and encode only.
- `nvdec`: probe CUDA/NVDEC decode and NVENC encode only.

VA-API uses the `/dev/dri/renderD*` nodes; NVIDIA's hardware path uses the
proprietary CUDA driver. Hardware support varies by GPU generation, driver,
codec, resolution and bit depth. Fallback is part of normal operation, so a
machine without usable hardware still exports and plays the same files in
software.

On the RTX 5050 / Radeon 860M development machine, sequential 10 s
3840x2160 30 fps decode through the decode service measured:

| codec | software | CUDA/NVDEC | VA-API |
|---|---:|---:|---:|
| H.264 | 237.86 fps, 337% CPU | 30.93 fps, 88% CPU | 38.08 fps, 97% CPU |
| HEVC | 203.52 fps, 358% CPU | 37.37 fps, 94% CPU | 38.20 fps, 96% CPU |

Hardware decode therefore has lower throughput but much lower CPU use; it is
an explicit offload path, not zero-copy throughput. Hardware frame hashes matched
software for the sampled frames. A 10 s 4K headless H.264 export measured
54.03 s with NVENC and 53.35 s with VA-API, versus 93.17 s on NVIDIA and
172.86 s on AMD with software encoding before the change. On this machine
`hevc_vaapi` failed the decoded tagged-frame probe (the decoded picture was
noisy), so HEVC through VA-API fell back to libx265; `h264_vaapi` and both
NVENC codecs passed their probes.

### Shader caches

On Vulkan, Powermove stores its pipeline cache under
`${XDG_CACHE_HOME:-$HOME/.cache}/powermove/pipeline-cache/`. File names include
the adapter's vendor and device IDs plus a hash of its name, driver and PCI
identity, so a driver or adapter change uses a fresh cache. Translated GLSL
programs are under `${XDG_CACHE_HOME:-$HOME/.cache}/powermove/shader-cache/`.
Both directories are cache data: remove them (or use a fresh `XDG_CACHE_HOME`)
to measure or recover from a cold start. Corrupt or incompatible entries are
ignored and translated or compiled again. Set `PM_GPU_PIPELINE_CACHE=0` to
disable the persistent pipeline cache for a measurement or comparison.

On NVIDIA, Vulkan Loader 1.4.341 has a race in
`vkSetDebugUtilsObjectNameEXT` that can SIGSEGV at startup independent of the
pipeline cache; Vulkan Loader 1.4.345 or newer is recommended.

Linux audio uses the shared `pm-audio` playback stream through CPAL's
default ALSA output. With the PipeWire ALSA plugin, `pactl list sink-inputs`
shows an ALSA stream from `powermove-native` during playback. The audio
device's monotonic presentation timestamps clock video playback. The editor falls back to a
monotonic clock if the device is unavailable. Seeking pauses audio and draws
the requested video frame. Press Play to resume there.

## Headless checks

```sh
scratch="$(mktemp -d)"
fixture=apps/native/crates/acceptance/data/fixtures/portable-media.pmv
"$CARGO_TARGET_DIR/debug/powermove-native" --export "$fixture" "$scratch/frame.png"
"$CARGO_TARGET_DIR/debug/powermove-native" --export "$fixture" "$scratch/clip.mp4"
ffprobe -v error -count_frames -show_streams "$scratch/clip.mp4"

cargo +1.96.1 test --locked --manifest-path apps/native/Cargo.toml -p pm-native-app --bins --tests
cargo +1.96.1 test --locked --manifest-path apps/native/Cargo.toml -p pm-shell --lib --tests
cargo +1.96.1 test --locked --manifest-path apps/native/Cargo.toml -p pm-engine-service --lib --test av
cargo +1.96.1 test --locked --manifest-path apps/native/Cargo.toml -p pm-acceptance
```

The app test command skips examples that depend on the macOS engine service
or a migrated macOS profile. The macOS app's stdio MCP and bundle profile
tests stay in the test inventory with platform-specific ignore reasons.
For wider workspace coverage, exclude crates that still include macOS
integration harnesses, the AppKit and WebKit spikes, and the early V8 spike
that needs a different archive:

```sh
cargo +1.96.1 test --locked --manifest-path apps/native/Cargo.toml \
  --workspace --lib --bins --tests --no-fail-fast \
  --exclude pm-engine-service --exclude pm-builtins --exclude pm-shell --exclude pm-aero-core \
  --exclude pm-native-s1-spike --exclude pm-native-s2-spike \
  --exclude pm-native-s3-spike --exclude pm-native-s5-spike
```

The built-in panel crate also builds on Linux. Its build script bundles the
actual panel sources with Bun and uses `pm-runtime-v8` and its pinned prebuilt
Linux V8 archive. Install the panel dependencies before building:

```sh
(cd apps/native/js/v4 && bun install --frozen-lockfile)
cargo +1.96.1 build --locked --manifest-path apps/native/Cargo.toml \
  -p pm-shell -p pm-engine-service -p pm-builtins
```

The optional [acceptance runtime](acceptance.md) uses Bun and the same
Linux V8 archive. Install the JavaScript dependencies in
`apps/native/js/compat` and `apps/native/js/remote-dom` with
`bun install --frozen-lockfile`, then run the runtime separately:

```sh
cargo +1.96.1 test --locked --manifest-path apps/native/Cargo.toml -p pm-acceptance-runtime
```

The pinned main report can also drive the Linux desktop for the supported
keyboard cases. Run it in an active Wayland or X11 session with a debug app
build.

```sh
cargo +1.96.1 build --locked --manifest-path apps/native/Cargo.toml \
  -p pm-acceptance -p pm-acceptance-runtime -p pm-native-app
bun build apps/native/crates/acceptance/runtime/compat-probes.ts --target=browser \
  --format=iife --outfile=/tmp/powermove-compat-probes.js
"$CARGO_TARGET_DIR/debug/pm-acceptance" --reference main \
  --runtime-runner "$CARGO_TARGET_DIR/debug/pm-acceptance-runtime" \
  --desktop-runner "$CARGO_TARGET_DIR/debug/powermove-native" \
  --compat-bundle /tmp/powermove-compat-probes.js --format json
```

The desktop driver checks normal and held-key dispatch, command arguments,
and the resulting state for a set of editing, transport and tool commands.
It also runs the pinned group-split end-to-end case over the same controller.
The pinned inventory still records pending keyboard contexts and full
workflow fixtures.

## Platform coverage

The Linux entry point and controller use the shared GPUI dock, kernel session,
native timeline, canvas gesture code and authored panels. The viewer
renders SDR video and a separate WGSL pass for selection geometry, transform
handles and the anchor. The shared GPUI canvas draws vector and effect
control details alongside it.

Apple-specific onboarding, native project tab groups and window geometry
restoration, gradient colour popovers, HDR/EDR, scopes, the disk render cache,
WebKit compatibility, some account services, updates, ScreenCaptureKit,
Quick Look, haptics, and Seatbelt remain pending. The Linux build of Aero core
reports that it is unavailable.

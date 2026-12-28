# Build and run Powermove on Linux

The Linux editor builds from `apps/native` for x86_64. It uses GPUI's Wayland
and X11 backends with wgpu. A normal build runs the shared desktop controller
and docked workspace. The legacy `linux-compile-shell` feature is accepted
for compatibility and has no effect.
The viewer uses `pm-engine-service` to render SDR preview frames on the
window's GPU device.
The viewer queues pipeline warm-up when a composition changes. Opening a
project can take longer with a cold shader cache or large embedded media.

## Dependencies

Install Rustup and Bun first. The Linux CI and Flatpak builds use Bun 1.4.4
for the embedded panel sources. On Ubuntu 26.04 install the native dependencies
with the following command.

```sh
sudo apt install build-essential pkg-config clang libclang-dev cmake \
  libavcodec-dev libavformat-dev libavutil-dev libswscale-dev ffmpeg \
  libdav1d-dev libopenexr-dev libturbojpeg0-dev libpipewire-0.3-dev \
  libasound2-dev libfontconfig1-dev fontconfig fonts-dejavu-core \
  libwayland-dev libxcb1-dev libxcb-xkb-dev libxkbcommon-dev libxkbcommon-x11-dev \
  libvulkan1 mesa-vulkan-drivers vulkan-tools xdg-desktop-portal xdg-desktop-portal-gtk \
  libdbus-1-dev xdg-utils curl
```

Use the Vulkan driver for your GPU. FFmpeg must include `libx264` for H.264
export. The file chooser needs a running desktop portal and a FileChooser
backend for your session. GPUI also handles clipboard and file drops through
the desktop session. The commands use Rust 1.96.1, the version pinned in
`apps/native/rust-toolchain.toml`.

### Optional Aero core

On x86_64 Linux with glibc, run the following command from the repository
root before building the editor or a Linux package with Aero.

```sh
apps/native/vendor/fx/install-zig.sh
```

The installer checks the SHA-256 of the pinned Zig 0.17.1 archive and puts
it under `~/.cache/powermove/zig`. To use another directory, export
`PM_ZIG_HOME` before both installation and compilation. Cargo builds the
vendored core and links it into the editor. The installed app does not need
Zig. If the toolchain is missing or the target is unsupported, Cargo warns
and builds the editor without Aero. The current Flatpak manifest omits Zig.

## Editor

Run these commands from the repository root.

```sh
export PATH="$HOME/.cargo/bin:$PATH"
rustup toolchain install 1.96.1 --profile minimal
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target/native}"
export PM_FFMPEG_DIR="${PM_FFMPEG_DIR:-/usr}"
(cd apps/native/js/v4 && bun install --frozen-lockfile)
cargo +1.96.1 build --locked --manifest-path engine/Cargo.toml -p pm-glsl --bin pm-glsl-compiler
cargo +1.96.1 build --locked --manifest-path apps/native/Cargo.toml -p pm-native-app

"$CARGO_TARGET_DIR/debug/powermove-native"
"$CARGO_TARGET_DIR/debug/powermove-native" --profile /tmp/powermove-test-profile /path/to/project.pmv
```

The editor stores its profile under
`${XDG_DATA_HOME:-$HOME/.local/share}/powermove/native`. Use `--profile` to
open an isolated profile. On the first normal launch, Welcome opens above
the editor. Choosing Finish setup saves your preferences and closes Welcome.
Closing the window early leaves setup pending. File opens, restored windows,
explicit profiles and headless exports skip Welcome.

Choose Layers or Tracks as the starting layout for new projects. Welcome
also lets you choose a default assistant and describe how you want to work.
You can connect an assistant later in Settings › Providers.
If the local speech runtime is available, Welcome can queue a speech model
download when you finish setup. You can skip it and choose one later in
Settings › Transcription.

One app instance owns a profile. A second `powermove-native` invocation with
the same profile sends its project path or `file://` URI to the running app
over a per-profile Unix socket and exits successfully. The running app focuses
the project when it is already open, reuses an empty window, or opens another
project window. Linux has one project per window. The app restores window
size, maximized or fullscreen state, and position where the compositor
exposes it. Wayland controls placement. New Project, Open and Open Recent use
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
Service items.

In a release build, choose **Sign in after setup** in Welcome or open
**Settings › Account** to sign in to Powermove with an emailed code. A
browser check may be required. Linux keeps the verification clearance in
memory and stores the session in Secret Service for this profile and
registry. To manage your plan or buy extra usage, open the billing page
from Settings. After checkout, choose **Refresh** beside **Plan and credits**.
Linux does not register the macOS Google sign-in callback.

The Powermove account service stays offline in debug builds and when
`PM_NATIVE_NO_ORIGINAL` is set. Debug builds can use a local development
server by setting `PM_CLOUD_ORIGIN=http://127.0.0.1:<port>`. A signed-out
launch skips authenticated account and billing requests.

**Aero** appears in the assistant picker when the [core](#optional-aero-core)
and the Powermove account service are available. Open a project, sign in
to Powermove and choose a model from the account's catalog. Aero uses
your plan's credits for hosted inference. It requires a subscription and
does not use your other providers' API keys. Signing out or switching
accounts stops an active turn. Editing and local exports work without
a Powermove account.

When a provider sign-in needs a missing runtime, Linux downloads the same
reviewed versions as macOS. It installs Codex 0.169.0 or Claude 2.1.334 for the machine's
x86_64 or aarch64 architecture. The installer checks the versioned npm
release's OS/CPU metadata and exact SHA-512 SRI, extracts only the native
runtime tree, probes the executable with `--version`, and atomically activates
it under the profile's `runtimes` directory. The default profile is in the XDG
data location above, so no runtime is written to the person's normal Codex or
Claude homes. Runtime credential homes remain the isolated `codex-runtime` and
`claude-runtime` profile directories and are never installer inputs.
`CODEX_BINARY` and `CLAUDE_BINARY` overrides are still honored first.

Claude's pinned Linux packages are upstream's glibc artifacts. Separate musl
artifacts exist upstream but are not part of the validated glibc desktop
baseline; musl systems should use the explicit binary overrides until they are
validated. Codex publishes one static Linux binary per architecture under an
`unknown-linux-musl` vendor triple, which also runs on glibc systems. If the
profile's filesystem is mounted `noexec`, installation fails before execution
with an error asking for a profile or `XDG_DATA_HOME` on an executable
filesystem.

### Editing and export

The dock hosts the shared native timeline and canvas tools, plus the
authored Viewer, Project, Properties, Effect Controls, Effects, Settings,
Agent and Export panels. Ctrl is the primary menu shortcut modifier.
New Project creates a composition. Import Media retains the original and
places a layer. With no project open, importing or dropping media on Home first
creates a project for it. Ctrl+K searches every command by name. File drops use the shared import pipeline for batches,
folders, image sequences and SVGs; a drop away from a more specific target
places media at the playhead. You can also drag an asset from Project to the
timeline. Project grid thumbnails are generated under the profile's media
cache and drawn for image, video and audio assets. A Project source preview
shows an image, a video frame or an audio waveform. Click its time bar to
inspect another point without moving the composition playhead. The preview
does not play sound. Ctrl+C/Ctrl+V copy and paste selected layers or keyframes
inside the application. Panel text fields use the system clipboard. Workspace
arrangements are read from and written to the kernel workspace store, so a project's saved layout and named
workspace settings follow the same model as macOS. Drag the ruler to scrub,
select a layer to edit it on canvas, and press Space to play or pause. Save
writes a portable `.pmv` project.

Use **Insert Clip**, **Overwrite Clip** or **Append to Storyline** to place
selected media on the timeline. **Link Clips** detaches or relinks a video's
audio. The Project panel watches linked folders for filesystem changes.

Open the **Transcript** panel to search a composition's dialogue. Click a
word to seek, then Shift-click another to select a passage. **Cut** removes
the selected passage from one clip in a single undo step. Cut words remain
visible with a strikethrough. **Change…** adds the selection and its
time range to the Agent composer.

See [the Linux test matrix](linux-test-matrix.md) for automated coverage and
the earlier desktop input and layout results.

Colour wells in Properties and Effect Controls open the shared colour
popover anchored to the well. The popover edits the saturation/value plane,
hue and alpha, numeric channels and hex text; Tab moves through its controls,
arrow keys nudge focused sliders and numeric fields, Enter commits and Escape
restores the starting colour. A committed edit is one undo step. The
eyedropper uses the xdg-desktop-portal colour picker when the desktop portal
provides it. Double-clicking a gradient stop on the canvas opens the same
popover for that stop, including its alpha.

Ctrl+E opens the Export sheet. Destination pickers use the desktop portal.
The Export panel renders
MP4/H.264, QuickTime/ProRes, WebM/VP9, PNG sequences, still PNGs and portable
`.pmv` projects; it also supports overwrite confirmation with archiving,
progress/cancel, queueing and queued rendering.

### Store and extension compatibility

In a release build, open **Window › Store** to browse public catalog shelves.
Choose a category or submit a search with Enter or the Search button. Select
Load more for another results page and Browse to clear the filters. Linux
supports read-only browsing. Installation, execution and publishing are
disabled.

The Store contacts `https://cloud.trypowermove.com` only when opened or when
you request results. It sends public catalog requests, including your search
terms and filters, without account credentials. It rejects redirects. Debug
builds and launches with `PM_NATIVE_NO_ORIGINAL` stay offline by default.
To use a local catalog fixture in a debug build, set
`PM_CLOUD_ORIGIN=http://127.0.0.1:<port>`. The native Store tests use an
in-memory fixture and need no network.

Linux preserves project extension data but cannot execute extension packages.
The viewer and popout warn when a composition needs unavailable effects,
transitions, extension layers or effect versions. Rendered exports refuse
active unsupported definitions. Explicit missing placeholders remain bypassed,
as they are on other platforms. Built-in effects and transitions with stale
missing markers are restored when their saved versions are supported.
Leave **Include Extensions** enabled when exporting a portable project to
retain bundled extension files. Turning it off excludes the packages.

### Privacy

Linux tarball and AppImage builds include the optional `telemetry` feature.
Sharing starts off. Enable **Share Usage and Error Reports** in Settings → Privacy to opt in. The app
discards events generated before consent and purges pending events when you
turn sharing off. With sharing enabled, an account refresh may associate
the installation with the account's opaque ID. It does not send the email
address to telemetry. Debug builds, custom profiles and headless exports
leave telemetry disabled. To build without the reporting client, omit
`--features telemetry` from the Cargo build.

## Command line

Use `powermove-native --help` for the supported invocation forms. The
installed `powermove` launcher accepts the same arguments. Headless export
takes a project path followed by a new destination path. A `.png` captures
the first frame and an `.mp4` encodes the full composition with audio.
An existing output file is left untouched.

For a local MCP client, configure the executable with the arguments
`--powermove-mcp --profile /absolute/path/to/profile`. The process speaks
MCP over standard input and output. It connects to the running editor for
that profile or starts a headless host. Open projects through MCP. The command
accepts no positional project argument.

Use `render_effect_lab` with Editor access to compare a built-in effect
across parameter sets. It returns a labeled PNG contact sheet. Supply a
reference image for whole-image and shape-edge similarity scores. A solid
color, gradient, checkerboard or workspace image needs no open project.
For a composition backdrop, open its project and specify a time inside
the composition. A `backdropWarning` identifies skipped effects. Linux
rejects staged and installed third-party effects.

## Speech and caption verification

The Linux packages include the CPU and Vulkan backends of transcribe.cpp
0.6.0. For a development build, set `PM_TRANSCRIBE_RUNTIME` to the extracted
`package` directory from `@transcribe-cpp/linux-x64-cpu-vulkan@0.6.0`. Keep
`contract.json`, `libtranscribe.so` and the ggml libraries together. The
editor checks the ABI before loading a model.

Choose **Local** in Settings › Transcription to keep speech recognition on
your computer. Cohere Transcribe 2 Nano is the recommended local model.
Powermove can also verify and reuse compatible downloads from Handy and
the Hugging Face cache. Model files live under `models/transcription` in
the profile. Turn off **Transcribe Speech on Import** to avoid automatic
recognition of new clips.

Cloud transcription sends audio to the selected service. To use your own
ElevenLabs API key, add it under Advanced and enable the switch. The desktop
Secret Service stores the key. Powermove Cloud requires a signed-in account
and available credits.

MCP video exports check the written file against the edit. Speech checks
need a local word-timing model. Checking burned-in text additionally uses
the local `tesseract` executable with English language data. On Ubuntu,
install `tesseract-ocr` and `tesseract-ocr-eng`. The OCR process receives
sampled frames through standard input. If OCR is unavailable the result
reports zero checked frames and explains why. The video remains saved.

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

The packages use the system's libraries, so each release has two builds:

- `powermove-linux-x86_64.tar.gz` and `Powermove-x86_64.AppImage` are built on
  Ubuntu 26.04. They need glibc 2.43 or newer, FFmpeg 8 (`libavcodec.so.62`),
  OpenEXR 3.1 and a Vulkan driver.
- `powermove-linux-x86_64-arch.tar.gz` is built on Arch Linux for Arch and
  Omarchy. It needs FFmpeg 9 (`libavcodec.so.63`), OpenEXR 3.5 and a Vulkan
  driver.

Neither starts on a distribution with other FFmpeg or OpenEXR versions. There,
build the package from source with the command below.

To publish a release, set the version in `apps/native/crates/app/Cargo.toml`
and `Cargo.lock`, add it to `com.powermove.native.metainfo.xml`, and merge.
Then run the **Release Linux** workflow with that version. It builds and checks
both packages, collects the notices and the FFmpeg source, and leaves
everything on a draft release. Check the draft's files, write its notes and
publish it.

`apps/native/packaging/linux/package.py` builds the release editor and shader
compiler, then writes a tarball and, when appimagetool is available, an
AppImage. The package script copies the host's `ffmpeg` and `ffprobe` tools
because media workers resolve them next to the editor executable. GUI panel
JavaScript and built-in WGSL shaders are compiled into the editor; the GLSL
compiler is an external helper copied next to it. The script verifies the
SHA-256 of the speech runtime before staging its libraries and licenses
under `lib/powermove/transcribe`. For an offline build, pass
`--transcribe-archive /path/to/linux-x64-cpu-vulkan-0.6.0.tgz`. The same
checksum applies. The artifacts still require the distribution packages in
[Dependencies](#dependencies), including the FFmpeg library sonames used at
build time.

The staged `ffmpeg` and `ffprobe` executables come from the build host. The
reviewed host build is a GPL build (`--enable-gpl`); the exact binaries can
differ by host. Before any distribution, verify those exact binaries'
licences and supply the required notices and corresponding source. See
[FFmpeg's legal page](https://ffmpeg.org/legal.html).

```sh
export PATH="$HOME/.cargo/bin:$PATH"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target/native}"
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
tar -xzf dist/linux/powermove-linux-x86_64.tar.gz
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
rm -rf "$prefix/lib/powermove/transcribe"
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
distribution package. The [Flatpak build guide](../../apps/native/packaging/linux/flatpak/README.md)
covers sandbox permissions and the hardware encoder requirement for MP4
in that package.

### GPU and playback diagnostics

The window and preview share a device and queue. On a hybrid system, GPUI
tries the compositor's adapter first when it can identify it, then other
surface-compatible hardware. Set `ZED_DEVICE_ID` to prioritize a PCI device
ID for the editor. GPUI can fall back if that adapter cannot present to the
window or meet the device requirements. Use `vulkaninfo --summary` to find
the `deviceID` values. `ZED_DEVICE_ID` applies to the window and viewer. The
headless exporter requests its own high-performance Vulkan adapter.

```sh
ZED_DEVICE_ID=0x1114 PM_NATIVE_MAIN_TRACE=1 \
  "$CARGO_TARGET_DIR/debug/powermove-native" --profile /tmp/powermove-test-profile /path/to/project.pmv
```

`PM_NATIVE_MAIN_TRACE` writes timestamped `PM_MAIN` diagnostic records to
standard error. Use `PM_GPU_ADAPTER=amd` or `PM_GPU_ADAPTER=nvidia` to
select a vendor for headless export.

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

Run these commands after building the editor and shader compiler above.
The subshell removes its temporary output and isolated cache on exit.

```sh
(
set -eu
scratch="$(mktemp -d)"
trap 'rm -rf -- "$scratch"' EXIT
export XDG_CACHE_HOME="$scratch/cache"
export POWERMOVE_GLSL_COMPILER="$CARGO_TARGET_DIR/debug/pm-glsl-compiler"
fixture=apps/native/crates/acceptance/data/fixtures/portable-media.pmv
"$CARGO_TARGET_DIR/debug/powermove-native" --export "$fixture" "$scratch/frame.png"
"$CARGO_TARGET_DIR/debug/powermove-native" --export "$fixture" "$scratch/clip.mp4"
ffprobe -v error -count_frames -show_streams "$scratch/clip.mp4"
cargo +1.96.1 test --locked --manifest-path apps/native/Cargo.toml -p pm-native-app --test linux_cli -- --include-ignored
)

cargo +1.96.1 test --locked --manifest-path apps/native/Cargo.toml -p pm-native-app --bins --tests -- --test-threads=1
cargo +1.96.1 test --locked --manifest-path apps/native/Cargo.toml -p pm-shell --lib --tests
cargo +1.96.1 test --locked --manifest-path apps/native/Cargo.toml -p pm-engine-service --lib --test av -- --test-threads=1
cargo +1.96.1 test --locked --manifest-path apps/native/Cargo.toml -p pm-acceptance
```

The export checks need Vulkan but no desktop. For CPU-only systems, use
Mesa lavapipe by pointing `VK_DRIVER_FILES` at the installed
`/usr/share/vulkan/icd.d/lvp_icd*.json` file. Keep GPU-heavy test suites
serial on memory-constrained machines. See the [engine test guide](../../engine/README.md#linux-gpu-tests).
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

The kernel’s storage checks run the original v1.2 and v1.3 readers on
synthetic projects. They load the same commits as the Linux workflow and
need no local release tags. In a shallow clone, fetch the two revisions
before running those checks.

```sh
git fetch --depth=1 --filter=blob:none origin \
  07ed5fa17ee640659cb075f9cad1af2095011d60 \
  3a4edb1f912eb2ab05af821406ac1181d35dee1e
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
(
set -eu
scratch="$(mktemp -d)"
trap 'rm -rf -- "$scratch"' EXIT
bun build apps/native/crates/acceptance/runtime/compat-probes.ts --target=browser \
  --format=iife --outfile="$scratch/compat-probes.js"
"$CARGO_TARGET_DIR/debug/pm-acceptance" --reference main \
  --runtime-runner "$CARGO_TARGET_DIR/debug/pm-acceptance-runtime" \
  --desktop-runner "$CARGO_TARGET_DIR/debug/powermove-native" \
  --compat-bundle "$scratch/compat-probes.js" --format json
)
```

The desktop driver opens an isolated temporary profile and submits events
directly to its own GPUI window. The `--acceptance-keyboard` entry point is
only present in builds with debug assertions. The driver checks normal and
held-key dispatch, command arguments and the resulting state for editing,
transport and tool commands.
It also runs the pinned group-split end-to-end case over the same controller.
The pinned inventory still records pending keyboard contexts and full
workflow fixtures.

## Platform coverage

The Linux entry point and controller use the shared GPUI dock, kernel session,
native timeline, canvas gesture code and authored panels. The viewer
renders SDR video and a separate WGSL pass for selection geometry, transform
handles and the anchor. The shared GPUI canvas draws vector and effect
control details alongside it.

Linux supports scopes, background render caching and queued exports through
the shared controller. The [HDR guide](linux-hdr.md) describes SDR presentation
and the current limits on live HDR output. Linux does not support native tab
groups, third-party extension execution, Store installation or publishing,
or automatic app updates.

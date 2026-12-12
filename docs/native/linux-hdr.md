# Linux HDR output capability

## Status

Linux viewer output is SDR. The engine now has the shared PQ and HLG
mastering math, output-tone selection, and offscreen encode tests, but no
live HDR window presentation exists. GPUI does not expose an HDR surface
configuration, and the machine probed for this document does not have an HDR
output active. EDR remains unsupported on Linux.

HDR activation needs all of these gates at once:

1. The compositor advertises `wp_color_manager_v1` with parametric image
   descriptions, BT.2020 primaries, and the requested transfer function.
2. At least one output reports useful HDR headroom: a peak luminance of at
   least 203 cd/m² and more than 1.2 times its reference white. The peak
   evidence is the output description's target luminance range. For an ST
   2084 PQ description the primary color volume maximum is fixed by the
   protocol at min + 10,000 cd/m² whatever the panel reproduces, so it can
   never prove headroom; without target evidence the gate stays closed.
3. The presenter chooses a compatible swapchain format and color space and
   labels the surface truthfully for PQ or HLG.

The View menu marks the accepted output and disables unsupported modes.
The controller checks project output changes, `PM_NATIVE_VIEWER_OUTPUT`
and direct `viewer.output` requests against the same capabilities. A refused
request leaves both the viewer and its popout in SDR and reports the missing
capabilities in the status bar. An HDR project retains its authored output
and export settings.

## What the stack exposes

| Layer | Evidence | Consequence |
| --- | --- | --- |
| Wayland color-management-v1 | `wp_color_manager_v1` is present at version 2 on the probed session. `wp_color_representation_manager_v1` is present at version 1. | The compositor has the protocol objects needed to describe output color and can advertise transfer functions and primaries. |
| frog-color-management | No frog protocol global appears in the Wayland registry. | It is not a fallback path on this compositor. |
| X11 | No equivalent standard output color-description protocol is available to the Linux viewer. | X11 is not a truthful HDR presentation target for this implementation. |
| wgpu 30 | `wgpu::SurfaceColorSpace` includes `Bt2100Pq` and `Bt2100Hlg`. Vulkan maps them to `VK_COLOR_SPACE_HDR10_ST2084_EXT` and `VK_COLOR_SPACE_HDR10_HLG_EXT`. Surface capabilities expose per-format color-space support through `format_capabilities`. | The wgpu API can express the required swapchain color spaces. |
| vendored GPUI | `gpui_wgpu::wgpu_renderer::target::RenderTarget` prefers the 8-bit `Bgra8Unorm` or `Rgba8Unorm` formats from `SurfaceCapabilities::formats`, then configures `color_space: Auto`. `WgpuSurfaceConfig` has no output-mode, format-preference, or color-space policy. No `gpui_linux` or `gpui_wgpu` code references Wayland color-management. | GPUI currently configures a conventional 8-bit SDR swapchain. `formats` carries no per-format color-space pairing, and `Auto` cannot select BT.2100. |
| wgpu `Auto` color space | wgpu resolves `Auto` to sRGB, except that an `Rgba16Float` surface may resolve to extended linear sRGB when the driver supports it. `Auto` never resolves to BT.2100 PQ or HLG. | Even selecting a float format is not enough. The presenter must request the HDR color space explicitly. |
| wgpu `display_hdr_info` | The API can report peak luminance, SDR-white luminance, headroom, primaries, and a tone-map headroom hint. The Vulkan backend implements it only for Win32 through DXGI. Wayland and X11 return `None`. | wgpu cannot answer the live-output headroom gate on Linux. The Wayland color-management probe is still required. |

## Probe of this machine

The probed session is GNOME Shell, not Niri. The compositor process is
`/usr/bin/gnome-shell --mode=ubuntu`, and `NIRI_SOCKET` is unset. These
results therefore describe this GNOME Wayland session, not Niri.

The probes opened no visible window and injected no input. The Wayland probe
opened a short client connection and read registry, color-manager, and output
events. The Vulkan probe created an invisible `wl_surface` only to query
surface formats.

| Component | Observed capability | HDR meaning |
| --- | --- | --- |
| Wayland color manager | Version 2. Features `[0, 1, 2, 3, 4]`: ICC, parametric, primaries, transfer power, and luminances. Transfer functions `[2, 3, 11, 1, 5, 14]`; this includes ST 2084 PQ but not HLG. Primaries `[1, 6, 4, 3, 9]`; this includes BT.2020. | The compositor understands enough static color metadata for a PQ image description. HLG is not advertised. |
| Wayland outputs | One `wl_output` global exists. It reports sRGB primaries, gamma 2.2, minimum luminance 0.2 cd/m², maximum luminance 80 cd/m², and reference luminance 80 cd/m². | No output reaches the 203 cd/m² and 1.2-times-reference-white gate. This is the decisive live-output failure on this machine. |
| NVIDIA discrete adapter | Vulkan type discrete, vendor `0x10de`, API 1.4.329, 31 surface formats. `A2B10G10R10_UNORM_PACK32` and `A2R10G10B10_UNORM_PACK32` pair with `HDR10_ST2084`. `Rgba16Float` does not pair with `HDR10_ST2084` in this probe. No `HDR10_HLG`, extended-sRGB-linear, or extended-sRGB-nonlinear pairing appears. | PQ swapchain formats exist at the driver surface level. HLG does not. |
| AMD integrated adapter | Vulkan type integrated, vendor `0x1002`, API 1.4.354, 72 surface formats. `Rgba16Float`, both 10-bit formats, and 8-bit formats pair with `HDR10_ST2084`. BT.709 linear, BT.709 nonlinear, BT.2020 linear, Display P3 nonlinear, pass-through, and sRGB nonlinear also appear. No `HDR10_HLG` or extended-sRGB pairing appears. | PQ swapchain formats exist at the driver surface level. HLG does not. |
| llvmpipe adapter | Vulkan type CPU, vendor `0x10005`, API 1.4.354, 64 surface formats, including `HDR10_ST2084` pairings. | This is a software fallback and is not evidence of HDR display output. |
| Engine adapter policy | `pm_gpu` requests a high-performance Vulkan adapter unless `PM_GPU_ADAPTER` selects one by vendor or name. The probed machine exposes NVIDIA discrete, AMD integrated, and llvmpipe adapters. | Adapter choice can change which swapchain format supports PQ, so the presenter policy must query the selected adapter rather than hard-code one GPU. |

Vulkan surface-format support is not proof of HDR presentation. The compositor
can accept or convert a swapchain color space while the output remains SDR.
The live output description is the authoritative output gate here.

## Implemented engine and model path

The Linux implementation now has these pieces:

- `viewer_model::LinuxOutputSupport` composes compositor support and
  presenter support. Its unit test proves that compositor support alone does
  not enable PQ or HLG and that EDR is never enabled.
- `linux_output::probe_wayland` performs the read-only compositor and output
  probe. The failure message shown after a refused mode names missing system
  gates when the probe can read them.
- `ViewerRuntime::output_mastering` carries the shared
  `engine_service::color::Mastering` value. The Linux runtime validates it,
  stores it, and rejects EDR. A runtime attached to a presentation surface
  also rejects PQ and HLG mastering today: GPUI's 8-bit sRGB swapchain cannot
  carry BT.2100-encoded pixels, so accepting them there would be wrong output
  rather than HDR. Offscreen runtimes keep the seam for capture and tests.
- The Linux draw path applies the shared `HdrView` rules before presentation.
  An HDR project in the SDR view receives the project's SDR output tone. PQ
  and HLG hold the untoned frame for the viewer's own encode. The disk-cache
  identity records the output tone, as the macOS runtime does. Because cache
  fill jobs still render untoned frames, the shared cache refuses fills while
  the viewer tone-maps — the same deliberate refusal macOS has today, except
  that SDR is Linux's only output mode, so HDR projects always miss disk-cache
  acceleration until fills learn to render the matching tone. That is a known
  cost of correct color, not a silent fallback.
- `linux_viewer/display.wgsl` implements Rec.709 to P3 to BT.2020 conversion,
  BT.2390 EETF, PQ inverse EOTF encoding, and the HLG inverse-OOTF plus OETF chain
  using the same math as `viewer.metal`.
- The SDR branch keeps the existing delivery behavior. PQ and HLG skip the
  SDR gamut mapping before encode so light above reference white remains
  available to the HDR transfer functions.

The encode pass currently renders into the existing `Rgba8Unorm` presentation
texture. That is enough for offscreen colorimetry tests of the transfer math.
It is not a final 10-bit HDR signal path. The live presenter must preserve
precision and must not interpret PQ or HLG values as sRGB while compositing
the viewer texture.

## Missing live-presentation wiring

These parts remain outside the implemented path:

1. `LINUX_OUTPUT_MODES` contains only `OutputMode::Sdr`. The controller in
   `viewer2_linux.rs` combines that list with the Wayland probe. The Linux
   surface independently enforces the list before the controller asks the
   runtime to change mastering. If the runtime refuses, the controller
   restores the prior surface mode before updating the popout.
2. GPUI needs a small, explicit surface policy instead of its current
   8-bit BGRA or RGBA preference. That policy must read
   `SurfaceCapabilities::format_capabilities`, choose a supported precision
   such as `Rgb10a2Unorm` or `Rgba16Float`, and configure
   `SurfaceColorSpace::Bt2100Pq` or `SurfaceColorSpace::Bt2100Hlg`.
3. The presenter must connect the Wayland color-management description, or
   establish that the compositor honors the Vulkan swapchain color space as
   the complete surface label on every supported compositor. This must be
   verified per compositor rather than assumed.
4. The probe currently knows only that some output has headroom. Live activation
   needs the viewer window's output, through Wayland surface feedback or
   `wl_output` enter and leave events, plus safe swapchain reconfiguration when
   the window moves or compositor capabilities change.
5. The final presentation path needs at least 10-bit precision. The current
   offscreen encode test proves math, not delivery precision.
6. `LINUX_OUTPUT_MODES`, or its replacement, must become dynamic only after
   the presenter gate exists. It must combine the probed compositor support,
   live output headroom, and swapchain support.

## Tests

The HDR implementation has tests that do not require an HDR display:

- CPU reference tests compare white-point PQ and HLG values with
  `pm_color::tonemap`.
- GPU tests compare PQ and HLG encoded pixels with the same reference math
  when a Vulkan adapter is available.
- An SDR GPU fixture protects the existing presentation bytes.
- Capability tests use fake compositor and presenter support and prove that
  unsupported systems expose only SDR.
- A controller test opens a PQ project, checks the View menu, opens a popout,
  and verifies that HLG and EDR requests leave both surfaces in SDR while
  the project retains PQ delivery.
- The live Wayland probe test is read-only and structured. It records what
  the current session advertises without changing compositor state.

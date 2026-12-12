# Linux convergence design: seam-first onto the desktop architecture

Status: executable design for the first convergence wave. Scope is the public native app and engine crates; contributor-owned lanes are excluded.

## Decision and invariants

Linux converges on the macOS product architecture: one `session::Controller` per editor window, the shared desktop modules, and the existing `pm_shell::integration::Integration` boundary. Linux does not grow a second copy of every feature in `linux::Editor`. The migration is a strangler: the current Linux shell remains the shipping path until the converged path can open, edit, play, export and close projects without regressions.

The invariants are:

1. Both targets compile after every chunk. Linux remains runnable after every chunk.
2. macOS behavior changes are mechanical moves behind adapters, not rewrites. Where a behavior cannot be proven without a Mac, the code stays bit-for-bit in the macOS implementation and only gains a seam call.
3. No keyboard or pointer injection is used in verification. Tests use reducers, kernel assertions, command dispatch, headless GPUI, offscreen rendering and non-interactive smoke launches.
4. A module is not “ported” merely because it compiles. Its visible actions either work through real Linux implementations or truthfully refuse; no silent no-op and no fake platform capability.
5. Extension/WebKit hosting (M7) is outside this design's committed sequence. It needs the separate webview and containment decision.
6. Contributor-owned areas are not touched: Flatpak packaging, GitHub workflows, `engine/crates/pm-render/src/media.rs` and its source-storage tests, `engine/crates/pm-media/src/ff/decoder.rs`, `pm-kernel` `commands_layers` tests, and the screencast/capture crate.

## Evidence baseline

The split is explicit in the binary crate. On Linux, `main.rs` compiles the narrow `linux` tree and calls `linux::entry::run()` (`apps/native/crates/app/src/main.rs:55-64`). On macOS it includes `desktop_modules.rs` and `main_macos.rs` (`apps/native/crates/app/src/main.rs:49-53`); the module list is at `apps/native/crates/app/src/desktop_modules.rs:1-150` and continues beyond that range.

Both shells already implement the same product boundary. `pm_shell::integration::Integration` begins at `apps/native/crates/shell/src/integration.rs:22`; it supplies command dispatch, panel content, menu state, panel menus, drops and status to the shell. The macOS implementation is `session::Bridge(pub Entity<Controller>)` at `apps/native/crates/app/src/session.rs:646`; the Linux implementation is the `Bridge` over `linux::Editor` at `apps/native/crates/app/src/linux/workspace.rs:199-207`. `pm_shell::Host` is already conditional: Linux re-exports the host in `linux/host.rs` (`apps/native/crates/shell/src/lib.rs:43-50`), while macOS re-exports the AppKit host from `native.rs` (`lib.rs:85-95`). This is the convergence point; it is not necessary to invent a second product-facing panel protocol.

The portability audit found that the coupling is concentrated, not uniformly distributed: direct `host.borrow().window` use appears 118 times in 31 production modules, concentrated in `session.rs`, `lifecycle.rs`, `builtins.rs` and `surface_routes.rs`. The corresponding implementation difference is also concentrated: macOS `Host` owns an `NSWindow` and native chrome (`apps/native/crates/shell/src/native.rs:4895`, installed at `:5064`), while Linux `Host` is a GPUI/wgpu host (`apps/native/crates/shell/src/linux/host.rs:20`) with menus, keys and context menus but without macOS tab/page/sheet behavior.

### macOS cross-check on a Linux machine

A Linux-side cross-check was attempted with the `aarch64-apple-darwin` Rust target installed. This command was run from `apps/native`:

```text
cargo +1.96.1 check --locked --target aarch64-apple-darwin -p pm-native-app -j 4
```

It is **not currently a usable macOS compile check on Linux**. It fails before type-checking the app because the `objc2-exception-helper` build script invokes the host `cc` with `-arch arm64` and `-mmacosx-version-min=11.0`; Linux `cc` rejects both options. A cross toolchain and Apple SDK would be required before this command can provide evidence. Therefore the migration cannot claim macOS verification from target-checking here. macOS risk is controlled by cfg discipline, move-only extraction, keeping objc-facing code in cfg-macos files, Linux compile/tests, and review of the diff. If a working cross toolchain becomes available, add the same command as an additional gate, never as the only gate.

### Hard compile closures the design must absorb

Three dependencies are structural, not incidental imports:

1. `pm-engine-service`'s full service is macOS-only today: `lib.rs` includes `macos.rs` only under cfg-macos (`apps/native/crates/engine-service/src/lib.rs:103-104`). Linux already compiles the ungated policy/media/memory/transport modules plus `linux_audio` and `linux_viewer` (`lib.rs:81-84`), but not `EngineService`, `Viewer` or the macOS `ViewerConfig`. That config carries an `Option<metal::MetalLayer>` (`macos.rs:269-280`). A Linux `session::Controller` therefore needs an engine runtime seam before it can compile, not merely a GPUI viewer widget.
2. Extension state is embedded in the controller (`session.rs:192`) but the implementation imports WebKit host types (`extensions.rs:6-10`). Since M7 is excluded, convergence needs an explicit extension capability gate/unavailable implementation. It must omit/refuse extension UI and mark extension-dependent rendering/export truthfully; it must not silently drop extension data or effects.
3. `pm-compat-runner` is only a macOS dependency of the app (`apps/native/crates/app/Cargo.toml:101`), but its uses do not all have the same owner. The regular URL opener needs only the lane-launch policy (`apps/native/crates/app/src/platform.rs:243`); the text clipboard callback is installed for the extension host (`apps/native/crates/app/src/extensions.rs:1001`), and the download/staging/file-token callers in `media_import.rs` are extension-only flows (`media_import.rs:928-1032`). The M7-excluded design must extract the small lane-policy dependency for ordinary URL opening, keep extension-only clipboard/network/file-token callers inside the macOS extension adapter, and move a file utility only when a portable non-extension caller actually needs it.

## 1. Target architecture

### Shape

```text
+-------------------------------------------------------------+
| desktop product modules (session, panels, sheets, library)  |
| compile on macOS and Linux                                  |
+----------------------------+--------------------------------+
                             |
              pm_shell::integration::Integration
                             |
+----------------------------v--------------------------------+
| app-owned platform seams                                    |
| ShellWindow ModalHost AlertHost SheetHost PlatformIo         |
| TextInput NativeControl NativeMenu ViewerSurface FileDrop    |
| AccessibilityAnnouncer SecretStore Notifications             |
+-------------+-----------------------------+-----------------+
              |                             |
   macOS adapters                  Linux adapters
   AppKit/Metal/UNUser...          GPUI/wgpu/xdg portals/D-Bus
              |                             |
+-------------v-------------+   +-----------v-----------------+
| pm_shell macOS Host       |   | pm_shell Linux Host          |
| NSWindow + native chrome  |   | GPUI window + shared docks   |
+---------------------------+   +------------------------------+
```

The product modules do not know whether the shell is macOS or Linux. They see a small set of synchronous main-thread objects and asynchronous receivers. Platform code stays at the edge. The existing kernel, engine-service, model and render crates stay below this diagram and are not re-architected.

### What `session::Controller` means on Linux

`Controller` is already the product session owner on macOS: it owns the kernel handle, engine service, host, project session, media state, panels and extension state (`apps/native/crates/app/src/session.rs:190-260`). Its constructor currently takes `KernelHandle`, the concrete macOS `Arc<EngineService>`, profile paths, MCP host, and `Rc<RefCell<pm_shell::Host>>` (`apps/native/crates/app/src/session.rs:1505-1513`). The macOS startup constructs those dependencies and passes them through the shell factory at `apps/native/crates/app/src/main_macos.rs:401-455` and `:476-520`.

Two hard type dependencies mean this is not a constructor-wiring port. First, `EngineService`, `Viewer` and `ViewerConfig` exist only inside the cfg-macos include in `pm-engine-service` (`apps/native/crates/engine-service/src/lib.rs:103-104`; the `Viewer` struct begins at `macos.rs:956`, its impl at `:971`, and the service implementation is at `:1824`); Linux has the narrower `linux_viewer`/`linux_audio` modules instead (`lib.rs:81-84`). Second, `Controller` stores `extensions::Extensions` (`session.rs:192`), while `extensions.rs` imports `MainThreadMarker` and `MacDomHost` directly (`apps/native/crates/app/src/extensions.rs:6-10`). The target therefore keeps `session::Controller` but changes the types at its edge: the engine becomes an `EngineHost`/`ViewerRuntime` seam, and extension hosting becomes a capability gate with a truthful Linux-unavailable implementation until M7. macOS adapters wrap the existing concrete objects; product behavior is not reimplemented in the seam migration.

Linux already starts important lower halves: its editor owns a `KernelHandle`, preview/export rendering helpers, audio state, panels and MCP attachments (`apps/native/crates/app/src/linux.rs:221-277`, constructed through `apps/native/crates/app/src/linux/workspace.rs:11-35`). These become the first Linux `EngineHost` implementation and platform startup glue. The end state is:

- `linux::entry` becomes only startup glue: parse arguments, resolve an isolated/product profile, start kernel/engine/MCP, install Linux platform seam implementations, and call the Linux equivalent of the shell's integrated open path.
- `session::Controller` is compiled on Linux and constructed by the same `integration::Factory` pattern as macOS. The factory receives the conditional `pm_shell::Host` and returns `Bridge(Entity<Controller>)`.
- `pm_shell::integration::Integration` remains the shell/product boundary. It may gain additive optional hooks for overlays/modals, but existing methods keep their meaning.
- `linux::Editor` is deleted once its remaining real behaviors are either shared in `Controller` or moved into Linux seam implementations.

### Fate of the current Linux tree

| Current Linux code | Target disposition |
|---|---|
| `linux/entry.rs` | Becomes thin Linux startup glue. Profile safety, kernel/engine startup, MCP startup and instance handoff are shared with the desktop bootstrap where possible. |
| `linux.rs` (`Editor`) | Retired. Command routing, project open/close/save state, export state and panel mounting are superseded by `session::Controller`. It remains the shipping implementation only until cutover; desktop modules must not compile against it as a compatibility facade, and no new feature is added here. |
| `linux/workspace.rs` | Retired as the product bridge. Its workspace-store mapping (`workspace_store`/`write_workspace`, `apps/native/crates/app/src/linux/workspace.rs:90-192`) is evidence for the converged implementation and moves into shared session/workspace code if still needed. |
| `linux/project.rs` | Mostly reusable Linux seam logic. Profile resolution and library attachment (`:18-50`, `:52-90`) remain platform startup logic; file path canonicalization and identity helpers are portable utilities; the hard-coded default project (`:202-206`) is replaced by the New Project form path. |
| `linux/panels.rs`, `linux/panel_view.rs` | Their `PlatformRequest`/builtins mounting knowledge becomes the Linux implementation of the shared built-in panel host. The separate modal panel-window policy is retired as panels move into the desktop dock model. |
| `linux/panel_input.rs` | Becomes the initial GPUI implementation behind `TextInput`; secure-field wiping behavior is preserved. |
| `linux/key_prompt.rs` | Retired as a standalone window once `SheetHost` and secure `TextInput` exist. Its zeroizing submit flow (`linux/key_prompt.rs:121-153`) is the behavior to preserve in the provider-key sheet. |
| `linux/viewer.rs` and `engine-service/src/linux_viewer.rs` | The wgpu texture presentation path becomes the Linux `ViewerSurface` implementation. `Preview::frame` returns a `Result` containing the shared `Arc<wgpu::Texture>`, first failure and cost (`apps/native/crates/engine-service/src/linux_viewer.rs:141-150`); this is the seam's core. |
| `linux/export.rs` | Export coordination belongs in shared export modules. Only Linux file-picker/reveal calls remain as `PlatformIo` uses; it already uses GPUI prompts at `linux/export.rs:348` and `:367`. |
| `linux/agents.rs`, `linux/agent_clients.rs` | Linux agent runtime/account work is reused. Platform interactions (keys, consent prompts, attachments) move behind `SecretStore`, `AlertHost`, `SheetHost` and notification seams. |
| `linux/routing.rs` | Retired as an `Editor`-owned router. Window registration, close intents, OS close interception and instance handoff first move behind a controller-facing window interface implemented by the legacy editor during migration and by `Controller` after cutover. |
| `POWERMOVE_LINUX_SIMPLE_EDITOR` startup | Explicitly a development harness, not a parity target. It either routes through the same window interface during migration or is removed/disabled at cutover; it must not remain a second product architecture. |
| `linux/acceptance.rs` | The keyboard-acceptance runner is a debug-only legacy harness and is not convergence evidence because it injects GPUI key events. It may remain for diagnosis, but verification uses direct command/model tests and the isolated-profile smoke defined in the migration sequence. |

## 2. Seam catalogue

The traits below are contract sketches, not a demand for dynamic plugins. They are compile-time platform adapters with a small object boundary where a product module already needs shared ownership. They live in the app crate unless stated otherwise; reusable control primitives belong in `pm-shell`, and existing service policy stays in `pm-services`.

### 2.1 `WindowRef` and `ShellWindow`

**Problem.** Product code uses `NSWindow` as identity, modality owner, key/active state, geometry source and close target. The direct coupling starts in `session.rs` and `lifecycle.rs`; macOS `Host` exposes the concrete window. Linux cannot represent those operations as `NSWindow`.

**Owner.** `apps/native/crates/app/src/seams/window.rs`; the platform host implementation remains in `pm-shell`.

```rust
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct WindowRef(platform::WindowRefImpl); // opaque outside seams

pub trait ShellWindow {
    fn window_ref(&self) -> WindowRef;
    fn key(&self) -> u64;
    fn is_key(&self) -> bool;
    fn is_visible(&self) -> bool;
    fn scale_factor(&self) -> f32;
    fn frame(&self) -> gpui::Bounds<gpui::Pixels>;
    fn title(&self) -> String;
    fn set_title(&mut self, title: &str, subtitle: Option<&str>);
    fn activate(&mut self, cx: &mut gpui::App);
    fn request_close(&mut self, cx: &mut gpui::App);
    fn top_modal(&self) -> Option<ModalId>;
}
```

macOS adapter: wraps the existing `Host`/`NSWindow` (`apps/native/crates/shell/src/native.rs:4895`). Existing host behavior such as frame, key state, page ids, menu publication, context menus and command sending is at `native.rs:7980`, `:8008`, `:8017`, `:8089`, `:8271` and `:8418`.

Linux adapter: extends the existing GPUI host at `apps/native/crates/shell/src/linux/host.rs:20`. It uses GPUI window handles/ids rather than exposing a platform object; GPUI already provides a window id in the Linux window construction (`apps/native/crates/app/src/linux/workspace.rs:27`) and the host already tracks frame/active state (`linux/host.rs:115-129`). Missing behavior (window ordering, close veto, modal ownership, tabs/pages) is implemented there, not in product modules. Window geometry uses GPUI screen-coordinate bounds; `pm_shell::layout::Rect` remains dock/workspace geometry and is not reused for screen frames.

Unblocks: `session`, `lifecycle`, `entry`, `builtins`, `surface_routes`, tab/workspace behavior in A5x, error/settings/tasks window ownership in S9/S12.

### 2.2 `ModalHost`

**Problem.** macOS sheets are attached to a specific `NSWindow`; AppKit also has rules for background windows and already-attached sheets. The existing alert background policy is explicit at `apps/native/crates/app/src/alert.rs:192-208`. GPUI Linux has no equivalent sheet owner unless the shell provides one.

```rust
pub struct ModalId(pub u64);
pub enum ModalPlacement { Sheet(WindowRef), Centered(WindowRef) }

pub trait ModalHost {
    fn reserve(&mut self, placement: ModalPlacement) -> ModalId;
    fn present(&mut self, id: ModalId, content: gpui::AnyElement, cx: &mut gpui::App);
    fn update(&mut self, id: ModalId, content: gpui::AnyElement, cx: &mut gpui::App);
    fn dismiss(&mut self, id: ModalId, cx: &mut gpui::App);
    fn active(&self, owner: &WindowRef) -> Option<ModalId>;
}
```

The shell owns placement, dimming, focus capture and close interaction. The app owns content and actions. Additive `Integration` hooks can ask the bridge for modal elements; defaults return none, so macOS is unaffected while Linux gains an embedded sheet layer.

macOS adapter: initially delegates to existing child-sheet/`NSWindow` behavior. Linux adapter: embedded GPUI overlay in the shared editor window, using the existing modal/sheet visual precedent in `linux/key_prompt.rs` and panel hosting in `linux/panels.rs`.

Unblocks: alerts, sheets, file-picker parenting, consent prompts, close guards.

### 2.3 `AlertHost`

**Problem.** `alert.rs` mixes a mostly portable alert model with `NSAlert`. The copy/button model is defined at `apps/native/crates/app/src/alert.rs:11-91`; presentation constructs `NSAlert` at `:141-188`. The existing presenter also has two semantics a smaller interface would lose: `sheet_with` accepts an accessory configuration hook (`alert.rs:125-129`), and `dismiss_notice` returns whether the owner is now free of sheets (`alert.rs:226-237`), which lifecycle uses while deciding whether quit must wait (`apps/native/crates/app/src/lifecycle.rs:1373-1375`).

Split the file into a portable model and platform presenter:

```rust
pub enum AlertAccessory {
    TextInput { id: String, placeholder: String, secure: bool },
    Checkbox { id: String, label: String, checked: bool },
}

pub enum AccessoryValue { Text(String), Checked(bool) }

pub struct AlertOutcome<A> {
    pub action: A,
    /// Accessory values are committed before the answer is sent; macOS callers
    /// currently commit/validate text editing before reading accessory fields.
    pub accessories: BTreeMap<String, AccessoryValue>,
}

pub struct AlertHandle<A> {
    pub modal: ModalId,
    pub answer: async_channel::Receiver<Option<AlertOutcome<A>>>,
}

pub trait AlertHost {
    fn show<A: Clone + 'static>(
        &mut self,
        owner: &WindowRef,
        alert: Alert<A>,
        accessories: Vec<AlertAccessory>,
    ) -> AlertHandle<A>;

    fn show_when_front<A: Clone + 'static>(
        &mut self,
        owner: &WindowRef,
        alert: Alert<A>,
        accessories: Vec<AlertAccessory>,
    ) -> AlertHandle<A>;

    /// End notice-only sheets. Returns true only when the owner is now free
    /// of sheets, because quit/close logic waits on any remaining sheet.
    fn dismiss_notices(&mut self, owner: &WindowRef) -> bool;
}
```

The semantics are the current ones: aborting or closing answers `None`; Return/Escape/Command-D key equivalents follow `Button::key`; a development lane launch in the background answers the mapped Escape action immediately (which may be `Some(action)`, not always `None`), while a normal background question waits until its window can host it; destructive/default styling is preserved. `ModalId` preserves the sheet-tracking use currently satisfied by capturing `alert.window()` for quit coordination, without exposing `NSWindow` or a GPUI object to product code.

macOS implementation: the existing `Alert::sheet`/`sheet_with` path at `alert.rs:92-189`, with the AppKit accessory configuration adapted move-only rather than dropped. Linux implementation: GPUI alert rendered through `ModalHost`; no separate top-level windows for ordinary questions.

Unblocks: `agent_coedit`, `agent_clients`, `cloud`, `entry`, `project_library`, `storage`, export/recovery close flows, provider keys and most S2/S9/S10 surfaces.

### 2.4 `SheetHost`

**Problem.** The form models are portable but the presenter is AppKit. `surfaces/dialogs.rs` defines `NativePiece`, `Field` and `Surface` at `apps/native/crates/app/src/surfaces/dialogs.rs:45-154`. The AppKit layout implementation is cfg-macos at `surfaces/sheet_layout.rs:68-124`; `sheets.rs` stores `NSWindow`/AppKit controls in `OpenSheet` at `apps/native/crates/app/src/sheets.rs:81-99`. Yet the caller-facing contract is already small and ID-based: actions plus `text`, `popup`, `select`, `set_text`, `enable`, `describe`, `mark`, `changed_colour` and `close` (`sheets.rs:136-234`). The dependency direction matters: `SheetHost::open_surface` needs `Surface` from `dialogs.rs`, so that module's compile closure is mandatory for generic sheets; a narrower bespoke form can precede it.

```rust
pub enum SheetEvent {
    Action(String),
    /// Continuous edit; valid for controls whose spec says they stream changes.
    Changed { id: String, value: String },
    /// End-of-editing commit. Size fields on macOS use this path, so tests
    /// must distinguish it from continuous `Changed` events.
    Committed { id: String, value: String },
    Cancelled,
}

pub trait SheetHost {
    fn open_surface(
        &mut self,
        owner: &WindowRef,
        surface: Surface,
        first: Option<&str>,
    ) -> Result<OpenSheetHandle, SheetError>;

    // Bespoke sheets (New Project's size pair/aspect link) lower to the same
    // portable row model rather than constructing AppKit controls.
    fn open_blueprint(
        &mut self,
        owner: &WindowRef,
        sheet: SheetBlueprint,
        first: Option<&str>,
    ) -> Result<OpenSheetHandle, SheetError>;

    fn text(&self, sheet: SheetId, id: &str) -> String;
    fn popup(&self, sheet: SheetId, id: &str) -> Option<usize>;
    fn select(&mut self, sheet: SheetId, id: &str, index: usize);
    fn set_text(&mut self, sheet: SheetId, id: &str, value: &str);
    fn enable(&mut self, sheet: SheetId, id: &str, enabled: bool);
    fn describe(&mut self, sheet: SheetId, id: &str, text: &str, rgb: u32);
    fn mark(&mut self, sheet: SheetId, id: &str, utf16_offset: Option<usize>, rgb: u32);
    fn changed_colour(&self, sheet: SheetId, id: &str) -> Option<String>;
    fn close(&mut self, sheet: SheetId);
}

pub struct SheetId(pub u64);
pub struct OpenSheetHandle {
    pub id: SheetId,
    pub events: async_channel::Receiver<SheetEvent>,
}
pub struct SheetBlueprint {
    pub title: String,
    pub wide: bool,
    pub rows: Vec<SheetRowSpec>,       // text/number/pair/editor/popup/swatch/button rows
    pub footer: Vec<String>,           // stable button ids in display order
    pub footer_leading: Option<String>,
}
```

`SheetBlueprint` is a portable row tree. Sheet key behavior currently lives in the AppKit sheet target, which sends continuous `changed:<id>` events (`apps/native/crates/app/src/sheets.rs:31-39`, `:60-68`) and optional Return/Escape actions when `use_sheet_keys` is enabled (`sheets.rs:41-55`, `:136-139`); that behavior moves into the contract. Width/height are paired sibling rows with explicit visibility/aspect-link policy; they are not hard-coded in the host. `Field` currently has no event-mode metadata (`apps/native/crates/app/src/surfaces/dialogs.rs:56-73`); the New Project presenter instead configures size fields as non-continuous and sending action on end editing (`apps/native/crates/app/src/surfaces/library_appkit.rs:67-78`). The extraction adds an explicit continuous-edit flag/policy rather than treating every edit alike; end editing emits `Committed` even when continuous events were also emitted.

macOS implementation: adapt `OpenSheet` and the New Project `NSStackView` construction without changing behavior. Linux implementation: GPUI rows (label, text/number, secure text, popup, colour well, segmented action, button, validation/description, footer) inside `ModalHost`. The first Linux implementation only needs the New Project row vocabulary; other rows land with the chunks that consume them.

New Project's pure validation/builder pieces are reusable, but `project_value` allocates a fresh composition ID even though it performs no I/O (`apps/native/crates/app/src/surfaces/library_kernel.rs:428`). Tests therefore compare authored fields and validate ID shape, or inject/supply the ID when deterministic equality is required.

Unblocks: New Project/settings sheets (part of M1), all S2 sheets, provider-key/secret prompts, expression/captions sheets, agent consent/configuration prompts.

### 2.5 `PlatformIo`

**Problem.** `platform.rs` is a useful contract but is implemented directly in AppKit. It includes asynchronous open/save panels (`apps/native/crates/app/src/platform.rs:168-217`), process activity (`:219-237`), URL opening (`:239-267`), import pickers (`:269-285`), pasteboard media (`:340-455`) and Finder reveal (`:899-909`).

```rust
pub enum PickKind {
    Project { save: bool, suggested_name: String, start: Option<PathBuf> },
    Files { extensions: Vec<String>, multiple: bool, folders: bool },
    Media { extensions: Vec<String> },
    Lut,
    Cdl,
}

pub enum PickError { Unavailable, Failed(String) }

pub enum OpenOutcome {
    /// The request was handed to the desktop/portal. This is not proof that
    /// another application opened it.
    HandedOff,
    Refused,
    Unavailable,
}

pub enum ClipboardMedia {
    Files(Vec<PathBuf>),
    Image { data: Vec<u8>, png: bool },
    Svg(String),
    Text(String),
}

pub trait PlatformIo {
    fn pick(&mut self, owner: &WindowRef, kind: PickKind)
        -> async_channel::Receiver<Result<Option<Vec<PathBuf>>, PickError>>;
    fn clipboard_text(&self) -> Option<String>;
    fn write_clipboard_text(&self, text: &str);
    fn clipboard_media(&self) -> Option<ClipboardMedia>;
    // Raw entries preserve string metadata/custom JSON payloads. Async reads
    // are part of the contract because some platforms cannot answer synchronously.
    fn read_clipboard_async(&self)
        -> gpui::Task<Result<Option<gpui::ClipboardItem>, gpui::ClipboardReadError>>;
    fn write_clipboard_item(&self, item: gpui::ClipboardItem);
    fn owns_clipboard(&self) -> bool;
    fn open_url(&self, url: &str) -> OpenOutcome;
    fn reveal(&self, path: &Path);
    fn open_document(&self, path: &Path) -> OpenOutcome;
    fn begin_activity(&self, reason: &'static str) -> Box<dyn ProcessActivity>;
}
pub trait ProcessActivity: Send {}
```

macOS implementation: the existing functions in `platform.rs`; initially the adapter is a move-only re-export layer. Only the lane-launch policy used by the ordinary URL opener is extracted from `pm-compat-runner`; clipboard/download/file-token callers that exist for the extension host remain with the macOS extension adapter because M7 is excluded. A file utility moves only when a portable non-extension caller needs it.

Linux implementation: use GPUI's platform methods plus portal-specific code where GPUI is lossy. GPUI Linux implements portal open-file picking at `apps/native/vendor/gpui-ce/crates/gpui_linux/src/linux/platform.rs:399-457`, save-file picking at `:459-520`, `reveal_path` at `:527-529`, `open_url` at `:390-392`, and explicitly reports that mixed file/folder selection is unsupported by the portal at `:522-525`. However `gpui::PathPromptOptions` has no extension-filter field (`apps/native/vendor/gpui-ce/crates/gpui/src/platform.rs:3273-3282`), and `gpui::App::open_url`/`open_with_system` return `()` rather than an acknowledgement (`apps/native/vendor/gpui-ce/crates/gpui/src/app.rs:1609-1612`, `:1718-1721`). The Linux adapter therefore uses the portal API directly or extends the vendored GPUI API to carry filters, and always validates selected types after selection as a backstop. `OpenOutcome::HandedOff` means only that the request was accepted for handoff. The current Linux app already uses these APIs in `linux.rs:1487` and `:1542`, `linux/export.rs:348` and `:367`, and calls `reveal_path` in `linux/panels.rs:1116`. Clipboard text uses GPUI clipboard APIs, as in the Linux bridge's `copyText` route (`linux/workspace.rs:245-249`). Process activity is initially a no-op token on Linux unless a real power/scheduler inhibition mechanism is added; the design must not pretend otherwise.

Unblocks: import/replace/export pickers (S1/S5/S7/S12), LUT/CDL import (S5), cloud/browser URLs (M9), reveal actions, paste import, process activity during open/export, and the A5x clipboard work. GPUI clipboard strings already carry optional metadata (`apps/native/vendor/gpui-ce/crates/gpui/src/platform.rs:3525-3545`), which is the intended cross-process layer-payload envelope rather than a parallel private clipboard.

### 2.6 `TextInput`

**Problem.** `pm_shell::text` is macOS-only. It wraps `gpui_macos::native_text::NativeTextSlot` (`apps/native/crates/shell/src/text.rs:1-8`), is explicitly AppKit-only in `available` (`:48-55`), and panics for a non-AppKit raw window in `TextField::new` (`:56-72`). Product panels use it for form, dense, multiline and composer text.

**Owner.** `pm-shell`, because the replacement is a shell control rather than product logic.

```rust
pub enum TextInputKind {
    Primary, Form, FormNumber, DenseText, DenseNumber, Multiline, Canvas, Composer, Secure,
}
pub enum TextEvent {
    Changed(String), Committed(String), Cancelled,
    Selection { start: usize, end: usize }, // UTF-16, canvas
    Key(&'static str), Blurred, Submitted(String),
}

pub trait TextInput {
    fn value(&self) -> String;
    fn editing_text(&self) -> String;
    fn is_editing(&self) -> bool;
    fn set_value(&mut self, value: &str);
    fn replace_from_host(&mut self, value: &str, revision: u64);
    fn set_placeholder(&mut self, value: &str);
    fn set_enabled(&mut self, enabled: bool);
    fn focus(&mut self, window: &mut gpui::Window, cx: &mut gpui::App);
    fn blur(&mut self, cx: &mut gpui::App);
    fn events(&self) -> async_channel::Receiver<TextEvent>;
    fn wipe(&mut self); // secure fields; zeroize owned copies
}
```

macOS implementation: adapter around the existing `pm_shell::text::TextField`. Linux implementation: extend the existing pure-GPUI field in `linux/panel_input.rs` and the secure zeroizing flow proven by `linux/key_prompt.rs:121-153`. The event shape is the existing portable part of `gpui_macos::native_text::TextEvent` (`apps/native/vendor/gpui-ce/crates/gpui_macos/src/native_text.rs:61-80`), moved out of the macOS crate. The public contract must also cover IME/composition, selection, undo, multiline wrapping, numeric filtering, host-versus-edit revision reconciliation and accessibility labeling well enough for canvas text, captions/notes/agent composer use; unsupported editing behavior must be explicit in tests.

Unblocks: sheets, captions panel (S7), notes/takes panels (S11), settings forms (S6), provider keys, search fields, agent composer/co-edit (S10).

### 2.7 `NativeControl` and `NativeMenu`

**Problem.** `pm_shell::native_control` is AppKit-backed. Its control vocabulary is portable (`Kind` at `apps/native/crates/shell/src/native_control.rs:369-400`, `ControlSpec` at `:962-997`), but construction requires an AppKit raw window and is unreachable otherwise (`:1403-1419`). `v4_native` additionally builds `NSMenu` and extracts `RawWindowHandle::AppKit`.

```rust
// ControlSpecData is the owned form of the existing borrowed ControlSpec.
// Values stay serde_json::Value: the existing v4 contract carries strings,
// numbers, booleans, indices and key events through one model-driven shape.
pub trait PlatformControl {
    fn spec(&self) -> &ControlSpecData;
    fn set_value(&mut self, value: serde_json::Value, options: Vec<serde_json::Value>);
    fn set_enabled(&mut self, enabled: bool);
    fn measure(&self) -> (f32, f32);
    fn events(&self) -> async_channel::Receiver<serde_json::Value>;
}

pub trait NativeMenu {
    fn popup(&mut self, owner: &WindowRef, entries: Vec<pm_shell::MenuEntry>, at: (f32, f32));
    fn context(&mut self, owner: &WindowRef, entries: Vec<pm_shell::MenuEntry>, at: (f32, f32));
}
```

macOS implementation: existing `native_control` and `v4_native` behavior. Linux implementation: GPUI controls using the existing `pm_shell::kit` vocabulary and the Linux host's context-menu support; popups/sliders/switches/segmented controls are drawn in GPUI. Native look is not a goal on Linux; behavioral parity, focus order, labels and keyboard interaction are.

Unblocks: v4 built-ins (S4/S11), colour picker menus, settings rows, viewer chrome, panel library, sheet controls, extension-free command surfaces.

### 2.8 `AccessibilityAnnouncer`

**Problem.** macOS announcements currently go through AppKit accessibility objects; the project library calls `crate::v4_native::announce` when the controller emits `HostEffect::Announce` (`apps/native/crates/app/src/project_library.rs:405-408`). Linux uses AT-SPI, and GPUI's support may be incomplete.

```rust
pub enum AnnouncementPriority { Medium, High }
pub trait AccessibilityAnnouncer {
    fn announce(&mut self, owner: &WindowRef, text: &str, priority: AnnouncementPriority);
    fn supported(&self) -> bool;
}
```

macOS implementation: current `v4_native::announce`. Linux implementation: GPUI accessibility/AT-SPI where available; otherwise `supported()` returns false and callers must not treat announcement delivery as guaranteed. This seam intentionally reports capability rather than faking it.

Unblocks: library deletion/undo feedback, background task completion, agent consent/status feedback, settings actions. Full M12 remains an open upstream/platform work item.

### 2.9 `ViewerSurface` and output overlay

**Problem.** macOS viewer presentation is native-layer based. `viewer2.rs` says pixels/output transforms are drawn in the engine's final display pass and the file is main-thread AppKit glue (`apps/native/crates/app/src/viewer2.rs:1-6`). Its `OutputMode` and mastering contract are portable data (`:20-90`), while popouts embed a Metal layer (`Popout` at `:709`, `embed` at `:804`). `playback.rs` and `playhead.rs` also use CALayer/display-link behavior.

Linux already has the alternative rendering core: `pm_engine_service::linux_viewer::Preview` owns a wgpu renderer (`apps/native/crates/engine-service/src/linux_viewer.rs:23`) and `frame` returns a `Result` containing the shared `Arc<wgpu::Texture>`, first failure and cost (`:141-150`). Playback quality measurement is platform-independent policy wrapped at `:47-86`. The app already presents that texture through GPUI `window.paint_surface`/`SurfaceSource::Texture` in `apps/native/crates/app/src/linux/viewer.rs:206-253`; this is the precedent for `ViewerSurface`, not a new rendering theory.

There are deliberately two types. `ViewerSurface` is app-owned main-thread presentation. `ViewerSurfaceHandle` is an engine-facing, cloneable sink created by that surface; it must be `Send + Sync`, contain no `gpui::App`/main-thread-only object, and marshal presentation work back to the app thread without blocking engine workers.

```rust
pub struct ViewerFrame {
    pub size: (u32, u32),
    pub texture: ViewerTexture, // opaque platform handle
    pub mastering: pm_engine_service::color::Mastering,
    pub cost_ms: f64,
}

pub trait ViewerFrameSink: Send + Sync {
    fn enqueue_present(&self, frame: ViewerFrame);
    fn set_overlay(&self, lines: Vec<OverlayLine>, geometry: OverlayGeometry);
}
pub type ViewerSurfaceHandle = Arc<dyn ViewerFrameSink>;

pub trait ViewerSurface {
    fn bind(&mut self, owner: &WindowRef, cx: &mut gpui::App);
    fn engine_handle(&self) -> ViewerSurfaceHandle;
    fn present_on_main(&mut self, frame: ViewerFrame, cx: &mut gpui::App);
    fn set_overlay_on_main(&mut self, lines: Vec<OverlayLine>, geometry: OverlayGeometry);
    fn set_output_mode(&mut self, mode: OutputMode) -> Result<(), OutputUnsupported>;
    fn set_visible(&mut self, visible: bool);
    fn snapshot(&mut self) -> gpui::Task<anyhow::Result<image::RgbaImage>>;
}
```

macOS implementation: current Metal layer/output path, with the sink delegating to the existing thread-safe presentation path. Linux implementation: texture-in-GPUI using the existing wgpu texture path and overlay compositor; the sink enqueues into GPUI/app state and never paints from the engine worker. A `None` surface is the offscreen mode already represented by `ViewerConfig.layer: None` on macOS. HDR modes may initially return `OutputUnsupported` on Linux; SDR must be exact. Popout viewers are separate because they need another surface/window, not because the render contract differs.

Unblocks: viewer correctness (W0-A4F reconciliation), LUT/CDL/output work (S5), scopes frame taps (M5), popout viewer, playback/posters, HDR investigation (M6).

### 2.10 `EngineHost` and `ViewerRuntime`

**Problem.** `ViewerSurface` is only the presentation half. `session::Controller` also depends on the concrete macOS engine service and viewer object. That API includes platform types (`ViewerConfig.layer` is an `Option<metal::MetalLayer>` at `apps/native/crates/engine-service/src/macos.rs:269-280`) and dozens of playback/editing operations (`impl Viewer` begins at `macos.rs:971`). macOS session code uses both initial construction and replacement of an existing viewer with the resource feed already attached (`session.rs:4239-4262` calls the service operation implemented around `macos.rs:2043-2051`). Linux currently renders frames imperatively through `linux_viewer::Preview` (`linux_viewer.rs:110-150`) while playback timing lives in the app's Linux viewer/editor. A direct type substitution is impossible, and ownership/threading must be explicit.

**Owner.** `apps/native/crates/engine-service/src/runtime.rs` for the engine-facing contract and platform-neutral request/status types. The app owns `ViewerSurface`; engine-service owns the runtime trait and receives only the opaque `ViewerSurfaceHandle` sink. macOS and Linux implementations live beside their existing service code.

```rust
pub struct ViewerRequest {
    pub snapshot: Snapshot,
    pub composition: String,
    pub media: MediaCatalog,
    pub output: pm_engine_service::policy::Output,
    pub surface: Option<ViewerSurfaceHandle>, // None renders offscreen, as today
    pub rate: pm_time::Rate,
    pub end: Option<i64>,
    pub audio: bool,
}

pub struct ViewerId(pub u64);

pub trait EngineHost: Send + Sync {
    fn notifications(&self) -> async_channel::Receiver<()>;
    fn open_viewer_fed(
        &self,
        request: ViewerRequest,
        feed: ResourceFeed,
    ) -> anyhow::Result<(ViewerId, Box<dyn ViewerRuntime>)>;
    /// Replace an existing viewer while preserving the already-attached feed.
    /// On macOS this delegates to the existing replace path; Linux must either
    /// implement it atomically or expose the gap in ViewerCapabilities.
    fn replace_viewer_fed(
        &self,
        old: ViewerId,
        request: ViewerRequest,
        feed: ResourceFeed,
    ) -> anyhow::Result<(ViewerId, Box<dyn ViewerRuntime>)>;
    fn memory_usage(&self) -> pm_engine_service::memory::CacheUsage;
    fn export_activity(&self) -> ExportActivity; // platform-neutral replacement for jobs::Activity
}

pub trait ViewerRuntime: Send + Sync {
    fn id(&self) -> ViewerId;
    /// Explicitly retire the engine-owned view. Dropping this handle alone is
    /// not lifetime management, matching the existing macOS Viewer::retire.
    fn retire(&self) -> anyhow::Result<()>;
    // Any API naming pm_kernel::Published is behind the crate's `kernel`
    // feature so the documented standalone engine-service build remains valid.
    #[cfg(feature = "kernel")]
    fn publish(&self, published: &pm_kernel::Published) -> anyhow::Result<()>;
    fn snapshot(&self, snapshot: Snapshot) -> anyhow::Result<()>;
    fn media(&self, media: MediaCatalog) -> anyhow::Result<()>;
    fn command(&self, command: TransportCommand) -> anyhow::Result<()>;
    fn skim(&self, time: Option<Ticks>, input: f64) -> anyhow::Result<()>;
    fn scrub(&self, time: Ticks) -> anyhow::Result<()>;
    fn quality(&self, quality: pm_engine_service::policy::Quality) -> anyhow::Result<()>;
    fn set_shown(&self, shown: bool) -> anyhow::Result<()>;
    fn overlays(&self, stamp: pm_engine_service::policy::Stamp, time: Ticks, geometry: OverlayGeometry) -> anyhow::Result<()>;
    fn status(&self) -> ViewerStatus;
    fn capabilities(&self) -> ViewerCapabilities;
}
```

Ownership is explicit: engine-service owns the render/playback state and its registry; `Box<dyn ViewerRuntime>` is only the caller's thread-safe command/status handle. `retire` mirrors the existing explicit macOS lifetime operation (`apps/native/crates/engine-service/src/macos.rs:1805-1811`), while `replace_viewer_fed` atomically places the successor and retires the predecessor as the current implementation does (`macos.rs:2043-2051`). `ResourceSnapshot` is portable data, but `resources.rs` is currently cfg-macos because `ResourceFeed` stores concrete `crate::Viewer` objects (`apps/native/crates/engine-service/src/resources.rs:95-140`). Split the snapshot/feed data from viewer attachment: the feed becomes a platform-neutral engine-service type parameterized by runtime handles or a small attachment trait, while `TransportCommand` moves into `runtime.rs`. This is intentionally the initial core, not a transcription of every macOS method. `MediaCatalog`, `ViewerStatus`, `OverlayGeometry`, stamp/output policy types and the trait grow only when a feature chunk compiles a caller that needs another operation; they move into `runtime.rs` platform-neutrally rather than being duplicated. `ViewerCapabilities` records atomic viewer replacement, scopes, HDR/output transforms, studio/free-view navigation, display-link pacing, popout/retargeting and settled-frame capture support. Unsupported operations return an error and feature UI uses the capability bits; no Linux method silently succeeds.

The Linux implementation initially composes `linux_viewer::Preview`, `linux_audio` and the playback timing code extracted from `linux/viewer.rs`/`linux.rs` inside a runtime adapter. Once this adapter exists, product modules do not own playback clocks or call `Preview` directly; they send runtime commands and consume status. The presentation handle comes from `ViewerSurface`; the runtime must not know whether pixels are presented as a Metal layer or a wgpu texture.

macOS implementation: adapter over the existing `EngineService` and `Viewer` (`macos.rs:1824`; `impl Viewer` begins at `:971`); the adapter is mechanical delegation and preserves `replace_viewer_fed`/feed ownership exactly.

Unblocks: compiling `session::Controller` at all, playback/command routing (S3), viewer/output work (S5), scopes (M5), background render/cache (M4), Studio3D navigation (M10), export/estimate coordination.

### 2.11 `FileDrop` / drop lease

**Problem.** macOS materializes promised drop files and models their lifetime with `gpui_macos::ReceivedDrop`. The type is defined at `apps/native/vendor/gpui-ce/crates/gpui_macos/src/drop_sources.rs:494-539`; publication registers paths at `:580-612`. Product code then uses `ReceivedDrop::for_paths` in session/open and import paths (`apps/native/crates/app/src/session.rs:3043-3048`, `media_import.rs:25-31`). Linux currently receives plain paths and routes them through `Integration::drop_paths` (`apps/native/crates/app/src/linux/workspace.rs:418-420`).

The lower-level import contract is already portable: `pm_builtins::media_import::ReceivedMedia` is implemented by a macOS wrapper at `apps/native/crates/app/src/media_import.rs:12-23`. The missing seam is construction/lifetime.

```rust
pub trait DropLease: Send + Sync + std::fmt::Debug {
    fn owns(&self, path: &Path) -> bool;
    fn keep(&self, paths: &[PathBuf]);
}
pub trait FileDrops {
    fn lease_for_paths(&self, paths: &[PathBuf]) -> Option<Arc<dyn DropLease>>;
    fn clear_incoming(&self, root: &Path) -> std::io::Result<()>;
}
```

macOS implementation: `ReceivedDrop`. Linux implementation: for ordinary file-manager drops the source path is already stable, so no lease is required. For portal/payload drags that materialize bytes, implement a small incoming-directory owner with the same keep/unretained deletion semantics; until such a producer exists, `lease_for_paths` returns `None` and imports treat files as normal disk paths. The seam must not copy every Linux drop unnecessarily.

Unblocks: media import/replace, image sequences, captions import, project-file drops, SVG drops, A5x cross-process clipboard/drop leftovers.

### 2.12 `SecretStore`

**Problem.** Two secret-store contracts already exist and must not be duplicated. Cloud session storage has `Vault` and generic-password `Items` traits at `apps/native/crates/app/src/cloud.rs:32-44`; its macOS implementation uses Keychain items, while `ProfileItems` is a development/profile-session file store (`cloud.rs:155-180`). Separately, provider/account code already uses `pm_agents::edge::Secrets`, a synchronous generic-password trait at `apps/native/crates/agents/src/edge.rs:12-18`.

The Linux implementation already exists for provider secrets: `pm_agents::edge::SecretService` uses the freedesktop Secret Service through the `keyring` crate, deliberately has no plaintext file fallback, and returns user-facing unavailable/locked errors (`apps/native/crates/agents/src/edge.rs:172-225`). The Linux agent environment installs it at `apps/native/crates/app/src/linux/agents.rs:30-34`. The seam work is therefore consolidation, not invention:

```rust
pub trait SecretStore: Send + Sync + std::fmt::Debug {
    fn read(&self, service: &str, account: &str) -> Result<Option<Vec<u8>>, String>;
    fn write(&self, service: &str, account: &str, bytes: &[u8]) -> Result<(), String>;
    fn delete(&self, service: &str, account: &str) -> Result<(), String>;
}
```

`pm_agents::edge::Secrets` already has exactly this shape. Prefer reusing it, or moving it unchanged to a shared crate if `pm-agents` is too narrow a dependency for cloud storage. Adapt `cloud::Items` to that shared implementation; do not create a third store. `ProfileItems` remains only the explicit development/profile-session mechanism, never a silent product fallback. GPUI's `oo7` credential API (`gpui_linux/src/linux/platform.rs:655-728`) is evidence that Secret Service is available in the platform stack, but Powermove does not need to route through its URL/username-shaped API.

Unblocks: provider keys, cloud account sessions (M9), agent account sign-ins, extension publishing credentials later.

### 2.13 `Notifications`

**Problem.** macOS notifications use `UNUserNotificationCenter` (`apps/native/crates/app/src/notifications.rs:1-28`), but the policy is already separated in `pm-services`: `Capability`, `Authorization`, `AuthorizationHost`, `NotificationHost`, and `Notifications` are at `apps/native/crates/services/src/surface_backing/authorization.rs:7-37` and `:156-235`. The policy currently records `Sent` after `deliver` succeeds (`authorization.rs:232-234`), so the host contract must expose whether the transport accepted the notification; “posted to a worker” is not delivery acknowledgement.

The seam therefore already exists at the policy boundary. Linux needs a host implementation with these semantics:

- delivery through XDG notifications/D-Bus, with a synchronous/asynchronous acknowledgement that the notification server accepted the request;
- activation responses routed back to the correct window/thread;
- authorization represented truthfully. XDG notifications generally have no macOS-style pre-authorization prompt, so status is `Authorized` when delivery is available, `Unavailable` when no notification server is present, and `Denied` only if the platform exposes such state.

GPUI Linux has a notification transport using `notify-rust` at `apps/native/vendor/gpui-ce/crates/gpui_linux/src/linux/system_notifications.rs:1-12`, shows notifications off the UI thread at `:38-87`, and routes activation responses back at `:95-118`. That implementation currently discards/logs show failure inside the worker rather than returning acknowledgement to the caller (`system_notifications.rs:55-62`). The Powermove adapter must therefore either use `notify-rust` directly and consume its result, or extend the vendored GPUI transport to return the acknowledgement/activation channel. Do not record `Sent` merely because the request was queued.

Unblocks: S9 agent notifications, export/background completion notices, error escalation. Sound parity is not guaranteed; the current bundled macOS sound name is not part of the portable contract.

### 2.14 Settings form chrome

**Problem.** Settings is not just a window seam. The shell's Settings window is explicitly an AppKit sidebar/search/detail construction (`apps/native/crates/shell/src/settings_window.rs:1-11`), and the app form retains an AppKit scroll/widget tree (`apps/native/crates/app/src/settings_window/form.rs:109-120`). The form file is 2,498 lines and the shell window file 1,895 lines, so this is a rewrite of chrome, not a mechanical adapter.

The portable contract should be data/model-first:

```rust
pub struct SettingsPage {
    pub id: String,
    pub title: String,
    pub sections: Vec<SettingsSection>,
    pub rows: Vec<SettingsRow>,
}
pub enum SettingsRow {
    Action { id: String, label: String, enabled: bool },
    Toggle { id: String, label: String, value: bool, enabled: bool },
    Choice { id: String, label: String, values: Vec<String>, selected: usize },
    Text { id: String, label: String, value: String, secure: bool },
    Custom { id: String },
}
pub trait SettingsHost {
    fn open(&mut self, page: Option<&str>);
    fn publish(&mut self, page: SettingsPage);
    fn events(&self) -> async_channel::Receiver<SettingsEvent>;
}
```

macOS can initially keep the existing AppKit host behind this contract. Linux gets a GPUI settings window/panel using `TextInput` and `NativeControl`. The long-term goal is one GPUI form implementation on both platforms only after macOS parity is proven; before that, do not rewrite the macOS settings UI in the same chunk that enables Linux.

Unblocks: S6 settings facts/actions, M3/M4 settings pages, provider/account settings, shortcuts customization.

## 3. Migration sequence

### Execution mechanics

The sequence uses four techniques to avoid a big-bang port:

1. **Move-only macOS extraction.** Portable models are moved out of AppKit files first. The macOS adapter calls the same code; no behavioral edit is hidden inside the move.
2. **Internal Linux compile closure, not a product facade.** From C08 onward a non-shipping Linux compile target/cfg (for example `linux-desktop-closure`) compiles portable desktop module code against the seam and named controller-accessor contracts that the real `session::Controller` will implement. Methods that are currently `impl Controller` but mostly portable are split so the model/presenter core does not require the full Controller type before C26; only thin controller glue remains for the final closure. The compile shell must not delegate mutable editor state back to `linux::Editor`; that would create a second architecture and hide coupling. If a module accesses controller internals directly, the chunk either preserves the exact shared field semantics or introduces a narrowly named accessor/command used on both platforms.
3. **Shipping strangler.** The existing Linux shell remains the shipping path until C27. A module may be wired into the shipping Linux shell early only when it has no real-controller dependency and uses the production seams; otherwise compiling it in the internal closure is the intermediate evidence.
4. **Compile plus behavior gate.** Each chunk lists newly compiled modules, but completion requires the named tests. A module that compiles dead-in-the-water is not counted as feature work.

The chunks are ordered. Each is sized as a focused agent-day, but a compile-closure surprise is split at the seam boundary rather than landed half-working. Later chunks correspond to the PLAN ids; feature work becomes compiling and connecting modules through these seams.

Common verification gates replace two entries that do not prove this contract on Linux: the repository `--smoke` dispatch is in the cfg-macos entry point (`apps/native/crates/app/src/main_macos.rs:273-275`), and the Linux keyboard acceptance runner is debug-only and injects GPUI key events (`apps/native/crates/app/src/linux/acceptance.rs:322-335`). The Linux gates are:

- standard Linux compile/unit/headless tests for the chunk;
- an isolated-profile Linux smoke that launches the shipping app, observes the readiness line `shell command=panels:ready`, exercises direct command dispatch or kernel assertions rather than input events, verifies a second-launch handoff where relevant, and terminates the process;
- GPU chunks add offscreen renderer assertions. A GPUI headless screenshot requires a renderer factory (`apps/native/vendor/gpui-ce/crates/gpui/src/app/headless_app_context.rs:253-260`), so either that prerequisite is present or the chunk uses layout/scene assertions rather than claiming pixel capture;
- the macOS target compile remains explicitly unverified on this machine unless a working cross-toolchain or Mac runner is added.

### C01 — Move-only New Project model extraction

**Goal.** Extract the New Project draft/validation, number formatting and project-value construction into portable code without adding any UI or host contract. This is deliberately smaller than the original first slice and can start immediately.
**Files.** `surfaces/dialogs.rs` (`number_text` and portable `Surface`/`Field` definitions), `surfaces/library_form.rs`, `surfaces/library_kernel.rs` pure `project_value` path, existing macOS presenters updated only to import the moved code.
**Seams introduced.** None. **Modules newly compiled on Linux.** Portable form/model code only; no presenter.
**Tests without input injection.** Existing pure form validation tests (`surfaces/library_tests.rs`); unit tests for seeded exact fps/duration formatting and validation failures; `project_value` tests compare authored fields and validate generated composition-ID shape because the builder allocates a fresh composition ID (`library_kernel.rs:428` and following); no I/O and no GPU. **macOS risk.** Very low: move-only extraction and import updates. macOS compile remains unverified here.

### C02 — Narrow `SheetHost` contract and macOS adapter extraction

**Goal.** Introduce the sheet event/row contract with distinct continuous-change and end-of-edit commit events, plus the existing Return/Escape sheet-key behavior. Convert the existing macOS `OpenSheet` presenter behind the contract mechanically. Do not implement the Linux renderer or convert arbitrary sheets in this chunk.
**Files.** New `app/src/seams/{window,sheet}.rs` minimal identity types; `sheets.rs` adapter split; portable `SheetBlueprint` row model; `surfaces/sheet_layout.rs` geometry where its closure is clean. `surfaces/dialogs.rs` is mandatory for `open_surface`, so any remaining closure problem is fixed here rather than making the type optional.
**Seams introduced.** Minimal `WindowRef`, `SheetHost`. **Modules newly compiled on Linux.** Contract/model code and sheet layout geometry, not `sheets.rs` behavior yet.
**Tests.** Blueprint equality and row-key coverage tests; adapter unit tests proving continuous `Changed` events are separate from end-editing `Committed` events; macOS size-field behavior is specified as commit-on-end-editing and intermediate edits do not trigger aspect rebalancing. **GPU.** No. **macOS risk.** Low-medium because the central presenter is touched, but the conversion is delegation-only.

### C03 — Linux GPUI sheet presenter and New Project end-to-end

**Goal.** Implement the Linux GPUI modal/sheet presenter for exactly the New Project row vocabulary (text/number pair, resolution popup, aspect-link button, colour swatch, validation notes, footer). Wire welcome “New Project” through the form instead of the hard-coded default at `linux/project.rs:202-206`.
**Files.** New `seams/modal.rs`; Linux sheet presenter in the shell/app edge; `linux/workspace.rs`/`linux/project.rs`; New Project blueprint wiring. `AlertHost` is not introduced here.
**Seams introduced.** `ModalHost`; uses `SheetHost` and minimal `WindowRef`. **Modules newly compiled on Linux.** The Linux presenter plus the already-extracted New Project model.
**Tests.** Headless GPUI layout/scene assertions for required rows, validation-note space and footer order; if a renderer factory exists, offscreen pixel capture is additional rather than prerequisite. Directly dispatch `Changed`, `Committed` and `Action` events into the reducer; kernel test that a valid form creates the expected project value; cancel/close writes nothing. **GPU.** No. **macOS risk.** Low; macOS code is not behaviorally changed after C02.

### C04 — `PlatformIo` file, URL, reveal and activity adapter

**Goal.** Put pickers, clipboard text/media, URL opening, reveal and process activity behind one contract; move existing Linux picker/reveal users onto it. Extract only the lane-launch policy needed by the ordinary URL opener from the macOS-only `pm-compat-runner` edge. Extension-only clipboard/network/file-token helpers remain with the macOS extension adapter.
**Files.** `app/src/platform.rs` split into portable contract plus cfg-macos implementation; new Linux implementation; call-site updates in `linux.rs`, `linux/export.rs`, `linux/panels.rs`; small lane-policy extraction.
**Seams introduced.** `PlatformIo`, `ProcessActivity`. **Modules newly compiled on Linux.** Portable `platform` contract and the lane-policy utility.
**Tests.** `PickKind` mapping tests, including extension filters through a portal API or extended vendored GPUI plus post-selection validation; cancellation maps to `Ok(None)`; missing portal maps to `PickError::Unavailable`; mixed file+folder picks are split because GPUI reports no mixed support; URL/document outcomes mean handoff only; reveal only for existing paths; synchronous-empty/asynchronous-present clipboard behavior and metadata round trips; explicit no-op Linux process activity. **GPU.** No. **macOS risk.** Low: adapter/re-export move only. Preserve the lane/development URL-opening guard exactly.

### C05 — Portable `TextInput`

**Goal.** Introduce the shell-level text input contract and Linux GPUI implementation, including secure wiping; convert the C03 sheet host and provider-key prompt path to it.
**Files.** New `pm-shell/src/text_input.rs`; macOS adapter over `pm-shell/src/text.rs`; Linux implementation generalized from `linux/panel_input.rs`; `linux/key_prompt.rs` zeroizing behavior folded into a sheet-based provider-key path.
**Seams introduced.** `TextInput`. **Modules newly compiled on Linux.** The text seam itself; no broad panels yet.
**Tests.** Edit/undo/selection model unit tests; headless focus and text-event tests driven by API calls rather than key injection; zeroization test with an obviously fake key; multiline line-count tests; secure fields never write clipboard metadata. **GPU.** No. **macOS risk.** Low: existing native text remains the macOS implementation.

### C06 — `NativeControl`, `NativeMenu`, and announcer primitives

**Goal.** Implement GPUI versions of the control vocabulary needed by sheets and panel chrome; hide menu construction/announcement behind adapters.
**Files.** `pm-shell` control/menu seam modules; Linux host context-menu glue; app `v4_control.rs`/`v4_native.rs` split into portable contract plus cfg-macos implementation.
**Seams introduced.** `NativeControl`, `NativeMenu`, `AccessibilityAnnouncer`. **Modules newly compiled on Linux.** Portable control spec and menu-entry mapping; `colour_model` can compile immediately because it is pure.
**Tests.** Control-spec-to-Linux-control unit/scene tests; menu-entry reduction tests; direct dispatch of control events; announcer capability test only checks truthful reporting. **GPU.** No. **macOS risk.** Medium-low because v4 glue is central. Keep existing AppKit control creation behavior move-only.

### C07 — `ShellWindow` and controller-facing window routing

**Goal.** Replace product-facing `NSWindow` identity/geometry/key/close operations with `WindowRef`/`ShellWindow`, including truthful window-geometry restoration and the tab-group capability model required by A5x (a Linux tab model may initially report no OS tab groups rather than pretending macOS tabbing exists). Before any controller cutover, move Linux window registration, close intents, OS close interception and instance handoff in `linux/routing.rs` (`WindowEntry` stores `WeakEntity<Editor>` at `linux/routing.rs:20-25`; the close interceptor takes that editor at `:613-624`) behind a small `ProjectWindow` interface; the legacy `Editor` implements it during migration and `session::Controller` implements it later. Give `POWERMOVE_LINUX_SIMPLE_EDITOR` an explicit disposition: development harness only, either routed through the same interface or removed/disabled at cutover, never a second product architecture.
**Files.** `seams/window.rs`; `pm-shell/src/linux/host.rs`; `pm-shell/src/native.rs` adapter edge; `linux/routing.rs`; `linux/entry.rs`; `session.rs`, `lifecycle.rs`, `entry.rs`, `surface_routes.rs` call-site preparation.
**Seams introduced.** Full `ShellWindow`, `ProjectWindow` routing interface. **Modules newly compiled on Linux.** `host_contract` independent pieces and portable workspace/menu-state logic; not the full session closure.
**Tests.** Close veto/intent ordering reducers; command-dispatch tests for close/quit; second-instance handoff test without input injection; headless fake `ShellWindow`; no product module stores `WeakEntity<Editor>` as routing identity. **GPU.** No. **macOS risk.** Medium because direct `host.window` uses are numerous. Migrate mechanically and do not change close ordering.

### C08 — Shared bootstrap, internal Linux compile shell and extension capability data

**Goal.** Extract shared kernel/engine/MCP startup from `main_macos.rs` where it is already platform-neutral; construct the same dependency set on Linux. Create the non-shipping Linux compile target/cfg that will compile portable desktop modules against the controller-accessor/seam API shape. Define the extension capability gate as data plus explicit availability: the macOS adapter delegates to the existing host, while Linux reports extension hosting unavailable and carries enough bundle/dependency information for later degradation decisions. No webview or extension runtime is implemented.
**Files.** New `app/src/bootstrap.rs`; `main_macos.rs` extraction; `linux/entry.rs`; internal build target/config; extension-capability seam module and cfg platform adapters.
**Seams introduced.** Extension capability gate; consolidate the existing provider Secret Service implementation behind the shared `SecretStore` contract here so later settings/agent chunks do not invent another store. Uses all previous seams. **Modules newly compiled on Linux.** Shared bootstrap and pure startup helpers.
**Tests.** Bootstrap construction with temp profile; kernel attaches library; MCP handoff still works; direct `Integration` command reaches the compile-shell harness; extension-capability tests prove Linux routes are omitted/refuse visibly and never alter stored entries. Isolated-profile smoke passes. **GPU.** Engine-service initialization only. **macOS risk.** Medium: startup ordering matters. Extract only common code and preserve macOS ordering.

**C08 implementation note.** The non-shipping closure is the Cargo feature `linux-compile-shell`, not a raw cfg: feature selection is visible in Cargo metadata/build commands, participates in feature unification, and is absent from the default shipping build. Build or test it explicitly with `cargo +1.96.1 build --locked -p pm-native-app --features linux-compile-shell` (or the same `cargo test` form). The first closure compiles `frame_facts`, `ghost`, `rows` and the C09 runtime-contract evidence plus a probe controller harness; it is compile evidence, not a product shell. Modules still outside the closure block on named later seams: `session`/viewer/playback on remaining controller-owner and direct host-window uses (the C09 `EngineHost`/`ViewerRuntime` blocker is closed); Home/library on the C10 controller-owner, alert and poster/offscreen-frame seams; export coordination on the C23/C24 extension-preflight and queue-compatibility work; extension execution modules on the deliberately excluded M7 webview/runtime decision.

### C09 — Minimum engine runtime contract and legacy Linux transport adapter

**Goal.** Land `EngineHost`/`ViewerRuntime` ownership, thread-boundary and replace-with-feed semantics before any caller such as skimming, timeline playback or capture. Implement the minimum Linux runtime adapter by moving existing Linux playback timing out of app call paths and into the adapter over `linux_viewer`/`linux_audio`. This is not the full output-controls feature chunk.
**Files.** New `engine-service/src/runtime.rs`; platform-neutral `ResourceFeed`/`TransportCommand`/status types; macOS delegation adapter preserving `replace_viewer_fed`; Linux adapter wrapping existing preview/audio/timing; kernel-feature gating for APIs that name `pm_kernel::Published`.
**Seams introduced.** `EngineHost`, `ViewerRuntime`, minimal `ViewerSurface` and its engine-facing `ViewerSurfaceHandle`. **Modules newly compiled on Linux.** Runtime contract and adapter only; shared caller modules wait.
**Tests.** Direct runtime state-machine tests; open/replace feed tests proving no feed is dropped; command/status ordering tests; standalone engine-service build still compiles without `kernel`; Linux adapter never invokes GPUI/main-thread objects from engine workers. **GPU.** Yes for wgpu initialization/offscreen frame assertions. **macOS risk.** Medium-low if adapter is pure delegation and replacement/cache behavior is unchanged.

**C09 status.** `engine-service/src/runtime.rs` now carries the platform-neutral host/runtime/surface contract, transport/status types and shared resource-feed ownership. The macOS adapter is a delegation shell over the existing service/`replace_viewer_fed` implementation; the Linux adapter owns playback/skimming time, audio runs, media ownership and measured preview quality over `linux_viewer`/`linux_audio`, while the legacy Linux shell presents caller-driven frames through `ViewerRuntime`. Kernel-named publication remains behind the existing `kernel` feature, and the standalone engine-service build compiles without it. Shared session/viewer/playback caller modules are not yet in the compile-shell closure; their remaining blockers are controller ownership and host-window use, not the runtime contract.

### C10 — Home/project library surface (M1)

**Goal.** Compile the library controller/model and Home surface in the internal Linux closure: recents, search, trash/archive where kernel support exists, rename/reveal, New Project through C03 and truthful poster capability. Do not pretend the whole Home surface can be wired into the legacy shipping editor merely because `LibraryController` is independent: `project_library.rs` still names `WeakEntity<crate::session::Controller>` (`project_library.rs:98`) and the macOS poster renderer type (`project_library.rs:31-39`). Introduce `AlertHost` before the first library flow that needs it. Resolve the compile boundary explicitly: move the `NSDateFormatter` edge (`project_library.rs:865-867`) behind a small formatting seam, route library kernel telemetry through injection rather than letting `surfaces/library_kernel.rs` call app telemetry directly (`library_kernel.rs:154`), and put poster frame rendering behind an offscreen-frame capability. The shipping legacy shell keeps its existing Home/welcome behavior except for the already-converged New Project form unless those owner/poster seams are real.
**Files.** `surfaces/library*.rs`, `project_library.rs`, `recent_work.rs`, `action_toast.rs`, `document_paths.rs`, internal compile-shell Home wiring, `seams/alert.rs` and GPUI alert presenter.
**Seams introduced/used.** `AlertHost`; SheetHost, PlatformIo, TextInput, NativeMenu, AccessibilityAnnouncer. **PLAN mapping.** M1.
**Tests.** Library reducer/kernel tests on Linux; direct command dispatch for rename/trash/reveal/new; fake kernel completions by serial; alert result/dismissal tests including the free-of-sheets boolean; poster loading offscreen when available. **GPU.** Posters only. **macOS risk.** Low-medium. Preserve sheet accessory/quit semantics and macOS presentation adapters.

**C10a status.** The portable alert blueprint/`AlertHost` seam, macOS move-only presenter adapter, Linux GPUI alert presenter, date-format seam, injected library telemetry and truthful poster capability are in place, and the library controller/model tests run on Linux. The Home surface is still not wired into the legacy Linux editor; owner/Home routing remains for a later C10 slice.

**C10b status.** The Linux shell now starts on the shared Home library surface through `LibraryController` and a narrow editor-backed owner adapter rather than a fake macOS session controller: recents, search, cards, rename, trash/put-back, archive where the kernel admits it, reveal, open, New Project and project-file drop/open route through the Linux SheetHost, AlertHost, PlatformIo and C07 window router. The opening session is adopted by an idle Home window when routing allows it, otherwise by another idle window or a new project window; second-launch handoff, argv open, quit/close semantics and geometry restore remain on the C07/C08 paths. Home starts its library worker only when the surface is first drawn, so a project window that never returns to Home does not carry a duplicate worker or startup load. Poster rendering is still truthfully unavailable on Linux and cards use placeholder art from design tokens; GPU poster rendering waits for the C09 runtime offscreen-frame capability. macOS remains move-only through the existing AppKit adapter.

### C11 — Project panel actions and media import parity (S1)

**Goal.** Compile shared project/media actions on Linux: reveal, replace, delete with undo toast, add/nest/new composition from asset, import sequences/folders, in-app preview substitute for Quick Look. Extension-only import/download/file-token paths stay out of scope with M7.
**Files.** `media_import.rs` ordinary paths, `media_sequence.rs`, `media.rs`, `media_refresh.rs`, `quick_look.rs` substitute path, project panel portions of `builtins`/v4 views, Linux drop planner consolidation.
**Seams introduced/used.** `FileDrop` is introduced here with the stable-path/no-op lease behavior and materialized-drop owner contract; uses PlatformIo, AlertHost, SheetHost, NativeMenu.
**Tests.** Import planner unit tests; drop lease tests for stable-path and materialized-drop cases; kernel asset/layer assertions; undo-toast reducer tests; no extension-host fixtures. **GPU.** Thumbnails/previews partly. **macOS risk.** Medium because media import is central. Preserve `ReceivedDrop` ownership semantics exactly on macOS.

**C11 status.** Linux project-panel actions route through the shared media/project paths: reveal through PlatformIo, replacement, confirmed deletion with an acknowledgement-scoped Undo toast, add/nest/new composition from assets, sequence/folder import and an in-app preview instead of Quick Look. `FileDrop` carries stable-path/no-op leases and the materialized-drop owner contract; Linux drop planning keeps ordinary files and folders independent of a sequence offer, including nested-media and manifest-incompatible frame cases. In the shell workspace the toast and preview mount through the integration overlay seam.

### C12 — Composition and editing sheets, split by sheet (S2)

**Goal.** Compile composition settings/new composition, precompose/release, speed/duration, keyframe value/velocity, interpret footage and expression editor as separate landable subchunks. Each presenter compiles only against named controller accessors/commands; direct controller-state access, AppKit sheet access or `Host.window` access is not hidden behind a facade. Speed/Duration is its own subchunk because it currently reaches controller state and platform sheets directly (`speed_sheet.rs:197-204`).
**Files.** `speed_sheet.rs`, `keyframe_sheets.rs`, `expression_sheet.rs`, `interpret_sheet.rs`, composition sheet call sites in `session`/`surface_routes`, GPUI sheet host expression/multiline support.
**Seams used.** SheetHost, TextInput, NativeControl, AlertHost.
**Tests.** Existing pure draft/validation tests; kernel command construction assertions; direct `Changed`/`Committed` event sequences; parser-error `mark` model test. Expression evaluation remains queued exactly as macOS. **GPU.** No. **macOS risk.** Medium for expression and speed presenters; preserve macOS behavior move-only.

**C12a status.** Composition settings/new composition, precompose, keyframe value/velocity/scale and Interpret Footage share portable drafts and blueprint rows; Linux presents them through SheetHost and routes their commits to the same kernel commands.

**C12b status.** Speed/Duration and the expression editor share portable models and blueprints across macOS and Linux. Linux presents both through SheetHost, including a multiline expression editor row on the shared TextInput with parser-error marks, and applies the same kernel timing/property commands as macOS; cancel writes nothing. macOS presenters are move-only over the portable models and sheet seam.

### C13 — Timeline, playback and window command routing (S3 plus A5x routing leftovers)

**Goal.** Compile shared command routing and timeline interaction modules on Linux: work-area set/reset, edge/event navigation, shuttle J/K/L, skimming, shared layer-planner commands, tab/window commands where a tab model exists. Include the A5x cross-process layer clipboard here by carrying the layer payload in clipboard string metadata while preserving ownership/generation checks; off-thread/permission-gated reads use the async PlatformIo contract. These callers use the C09 runtime rather than reaching the Linux preview/timing implementation.
**Files.** `frame_facts.rs`, `after_open.rs`, `play_range.rs`, `shuttle.rs`, `skimming.rs`, `timeline_surface.rs` shared portions, command dispatch in `session.rs`; Linux legacy routing migrated through C07 interfaces.
**Seams used.** EngineHost/ViewerRuntime, ShellWindow, NativeMenu.
**Tests.** Command matrix: command name + args reaches expected kernel/runtime call; stale project/document/composition commands cancel; work-area reducers; shuttle state machine; skim calls go through `ViewerRuntime::skim`; clipboard metadata round-trip and stale ownership/generation tests. **GPU.** No new GPU feature. **macOS risk.** Low-medium; guard command availability semantics.

**C13 status.** Linux compiles `after_open` in the compile-shell inventory and routes playback/navigation, loop/skimming, work-area, layer-planner and window/tab command names through the shared `command_matrix` into ViewerRuntime transport commands, the shared timeline route, or truthful tab-model refusals. Layer copy uses the shared capture/paste planner; clipboard string metadata carries the serialized layer/comp/media-reference payload across processes, with async paste reads, off-thread decode, and the existing ownership/generation gate for process-local payloads. macOS session playback uses the same matrix move-only; macOS compile remains unverified on this Linux host.

### C14 — Colour and Easing panels (S4)

**Goal.** Compile colour picker/easing panel paths on Linux through GPUI controls/menus. Replace the macOS-system-colour-panel dependency with the GPUI colour popover/picker path on Linux; do not port `colour_panel` literally.
**Files.** `colour_model.rs`, `colour_picker.rs`, relevant v4 builtins, `colour.rs` LUT/CDL portions that do not require scopes, Linux colour popover integration.
**Seams used.** NativeControl/Menu, PlatformIo for LUT/CDL, ViewerSurface only for immediate preview refresh.
**Tests.** Colour arithmetic tests; popup/menu model tests; LUT/CDL picker cancellation and type validation; command dispatch to kernel colour/easing properties; optional offscreen swatch render. **GPU.** Optional. **macOS risk.** Low.

**Status note (2026-12-08, branch `linux/c14-colour-easing`).** Linux Colour and Easing panels route pop-ups, toggles, switches and colour wells through the C06 GPUI control/menu vocabulary; colour wells open the GPUI colour picker and commit through the kernel-bound colour gesture path. LUT/CDL import/export run through PlatformIo with portal type filters, cancellation and post-selection validation; `fileGrades` is enabled because those paths are real. Scopes remain Linux-unavailable pending C28.

### C15 — Captions panel and import/export (S7)

**Goal.** Compile captions panel on Linux: add/split/delete, SRT/WebVTT import/export, Import Captions sheet/routes.
**Files.** `captions_panel.rs`, captions sheet call sites, shared captions engine crates, FileDrop/PlatformIo integration.
**Seams used.** TextInput, SheetHost, PlatformIo, FileDrop, NativeControl.
**Tests.** Caption model/reducer tests; SRT/WebVTT fixtures; direct text-model edits; picker cancellation; kernel assertions. **GPU.** No. **macOS risk.** Low-medium.

**Status note (2026-12-09, branch `linux/c15-captions`).** Linux mounts the Captions workspace panel with layer choice, search, cue selection/seek sync, add/split/delete, direct text editing and numeric timing edits through kernel transactions. SRT/WebVTT import uses the PlatformIo picker or panel FileDrop lease, malformed files refuse visibly through status plus the C17 Error Log, and export uses the Linux SheetHost route, a save picker with extension validation, per-project export-folder memory and atomic writes. Generate Captions remains explicitly unavailable until C18 rather than a silent no-op. macOS captions code is move-only cfg/import sharing.

### C16 — Settings facts/actions and first GPUI settings host slice (S6)

**Goal.** Compile the settings model/actions needed for general/project rows, skimming, shortcuts customization and version/header facts. Implement the first Linux GPUI settings host behind `SettingsHost`; do not rewrite every settings page in one chunk.
**Files.** `settings_window.rs` app model split, `settings_window/form.rs` portable row/model extraction, new Linux GPUI settings host, `shortcuts.rs`, `storage.rs` model portions.
**Seams introduced/used.** SettingsHost, TextInput, NativeControl, PlatformIo, SecretStore where provider rows require it.
**Tests.** Settings publication/reducer tests; shortcut action routing; row enable/refusal truthfulness; headless layout assertions; fake secret stores/temp profiles only. **GPU.** No. **macOS risk.** Medium. Wrap rather than replace the macOS AppKit form.

**Status (C16 first slice).** Linux uses the already-shipped v4 Settings panel rather than a duplicate GPUI copy of its pages: the shared builtins reducer/catalogue remains the source of truth, while GPUI owns only window chrome, sidebar layout and platform input. `SettingsHost` covers the keyboard machinery the model cannot own (live keymap replacement and next-key recording); macOS wraps the existing AppKit host move-only, and Linux routes recording through the shell before menu/command resolution. General/project rows come from the same backend publication, with project settings mounted on the project-scoped runtime when a project is open and retargeted back to the application runtime when the project closes. Shortcut recording/rebind/conflict/reset/import/export persists through the profile `keymap` setting, Linux primary-key equivalence is shared by recording, conflict detection and dispatch, recording is cancelled when Settings closes, skimming commands reach and republish the Linux skimming state, project files reveal through the platform file manager, and rows or extension hosting Linux cannot honour are explicit hidden/refused states rather than silent switches.

### C17 — Error Log, acknowledged notifications and Background Tasks (S9/S12 support)

**Goal.** Compile error log persistence/window, diagnostics routes, freedesktop agent notifications and background tasks/import sequence menu routes.
**Files.** `error_log.rs`, `tasks_window.rs`, `notifications.rs` split, Linux notification adapter using `notify-rust` directly or an extended GPUI transport with acknowledgement, `surface_routes.rs` routes.
**Seams used.** Notifications, ShellWindow, AlertHost, PlatformIo.
**Tests.** Notification service policy tests plus adapter fake tests; `Sent` recorded only after transport acknowledgement; activation response routes to correct window/thread; persistent diagnostics temp-profile tests; background task projection tests. **GPU.** No. **macOS risk.** Low if UNUserNotificationCenter code remains cfg-macos.

**C17 status.** Linux has the persistent Error Log utility window and diagnostics bundle route, the portable notifications policy with a fakeable acknowledged freedesktop adapter and window-aware activation, the durable export-queue Background Tasks projection, and Import Image Sequence/Import Folder routes through the Linux shared importer. Background Tasks truthfully shows export-queue work only; pro-media generation rows remain absent until that service exists on Linux, and sequence imports use the shared importer's numbered-run detection rather than the macOS sequence sheet.

### C18 — Transcription runtime and Generate Captions (S8)

**Goal.** Compile the transcription model store/runtime integration, Generate Captions flow and agent speech tools on Linux after the captions panel exists. Treat the Linux `transcribe` runtime as an explicit capability: if no runtime/model is installed, UI and agent calls return the existing model-missing/unavailable failure rather than pretending transcription exists. Do not bundle or download a real model in tests.
**Files.** `transcription.rs`, `captions_generate.rs`, `agent_speech.rs`, speech-model settings/background-task portions, Linux runtime discovery/packaging glue outside contributor-owned release/CI lanes.
**Seams used.** SettingsHost, SheetHost, AlertHost, Notifications/background tasks, PlatformIo where model files or media paths are chosen.
**Tests.** Pure target-selection and word-mapping fixtures already in the captions/generation path; model-language selection unit tests; cancellation and missing-model/missing-runtime refusal tests; background task row projection; no real speech model or user profile. **GPU.** No. **macOS risk.** Medium because transcription is process/thread/runtime adjacent. Keep macOS runtime discovery and model behavior move-only.

**Status note (branch `linux/c18-transcription`).** Linux compiles the shared transcription model store, Generate Captions flow and agent speech tools with macOS behavior move-only. The `transcribe` runtime is an explicit capability: discovery probes `PM_TRANSCRIBE_RUNTIME`, a side-by-side `transcribe` directory and the native package's `lib/powermove/transcribe` payload, each requiring `contract.json` and `libtranscribe.so`; no bundled Linux runtime exists yet, so absence is a truthful unavailable capability in the Captions panel, Settings › Transcription rows (model management stays visible, language use disables) and both agent speech tools (`not_available_in_this_build`), never a silent no-op. Generate Captions mirrors the macOS flow end to end: the SheetHost model sheet offers the store's word-timing models recommended-first, a finished download continues the generation, cancellation leaves downloads running, the Background Tasks row reports progress with Cancel, completion notifies through the C17 presenter, and the kernel caption-layer write is the same single-undo `cues_command` transaction, pinned to the composition its clips were read from and settled in Background Tasks and the completion notification only when the kernel answers. Linux media originals resolve through the kernel media entries into the shared `media-cache/objects` content-addressed keys. Tests use a path-keyed fake transcript for the end-to-end kernel write, serialized against the refusal tests; no real runtime, model or profile participates. A real Linux runtime needs packaging work outside this chunk (contributor lanes): transcribe.cpp/whisper.cpp built as `libtranscribe.so` against the pinned `contract.json` ABI/version, its ggml backend libraries, shipped under `lib/powermove/transcribe` in the native package.

### C19 — Agent consent, attachments and geometry-only region selection (S10 first half)

**Goal.** Compile agent attachment/preview/consent/pause flows on Linux, including geometry-only region selection. Do not implement frame capture/readback here.
**Files.** `agent_coedit.rs`, `agent_clients.rs`, `agent_speech.rs` where applicable, geometry portions of `region_attach.rs`, Linux region-pick substitute, consent windows in `builtins.rs`.
**Seams used.** AlertHost, SheetHost, TextInput, SecretStore, Notifications, ShellWindow, AccessibilityAnnouncer.
**Tests.** Fake agent runtime/account tests; consent reducers; attachment model tests; region geometry unit tests; no screen recording, real keyring or input injection. **GPU.** Preview thumbnails partly, offscreen only. **macOS risk.** Medium because agent flows are security-sensitive. No broadened access or changed consent behavior.

**Status.** Linux now routes the shared Agent panel platform requests for attachments, attachment previews, deletion and full-access consent through AlertHost/PlatformIo; consent remains explicit and revocation-sensitive in the shared reducers. The composer's Add/Access/model/thread menus answer their authored values on Linux, and full-access consent is modal to the floating Agent window when one is open. Region selection is a viewer-local geometry attachment only: it carries composition geometry/layer context and truthfully reports that pixels are unavailable until C22. Runtime-independent undo/speech paging helpers compile on Linux; transcription and caption generation remain unavailable until C18.

### C20 — ViewerSurface output controls and fuller runtime operations (S5 first half)

**Goal.** Expand the C09 runtime into the real output-control path: output mode selection where supported, safe areas/guides overlay, LUT/CDL interactions, composition flowchart shell integration. Unsupported macOS viewer operations stay explicit capability gaps.
**Files.** `viewer2.rs` split into portable model plus platform presenter, `playback.rs`/`playhead.rs` presentation split, overlay compositor integration, `colour.rs` output portions, engine runtime adapters.
**Seams used.** EngineHost/ViewerRuntime, ViewerSurface, PlatformIo, NativeMenu, ShellWindow.
**Tests.** OutputMode parse/mastering tests; overlay geometry tests; PlaybackQuality policy tests; offscreen wgpu frame comparisons with tolerance; direct command dispatch for safe areas/guides/output; capability bits exactly match implemented operations. **GPU.** Yes. **macOS risk.** High enough to isolate: do not change Metal layer presentation in this chunk.

**Status.** Linux owns an app-side `ViewerSurface` for output policy, static overlay lines and the latest presented texture/metadata; the runtime receives only its thread-safe sink handle. The portable viewer model is shared with the macOS presenter as a move-only extraction. Linux exposes and checks its truthful sRGB SDR output, routes safe areas, guides, rulers, grid, channels and output commands through the command matrix/View menu, and explicitly refuses HDR output while its capability bit stays false. Viewer LUT/CDL actions use the C14 colour-panel document operations. Popout retargeting, scopes, HDR output, display-link pacing and settled-frame capture remain disabled capability gaps. The composition flowchart is not a viewer-adjacent surface: it belongs to the ShellWindow/popover seam and remains outside C20.

### C21 — Popout viewer and visibility lifecycle (rest of S5)

**Goal.** Implement Linux popout viewer windows and visibility lifecycle through `ViewerSurface`; compile popout-related menu/window behavior.
**Files.** `viewer2.rs` popout split, Linux secondary window host, lifecycle/visibility portions of `session.rs`.
**Seams used.** ViewerSurface, ShellWindow.
**Tests.** Offscreen render into main and popout surfaces; visibility reducers; close ordering; no input injection. **GPU.** Yes. **macOS risk.** Medium-high. Keep macOS popout construction unchanged except seam adaptation.

**Status.** Linux implements the popout as a presentation-only GPUI secondary window behind the ShellWindow seam. One caller-driven runtime frame fans out through `ViewerSurfaceFanout` into the main and popout `ViewerSurface` sinks, so there is no duplicate decode/render pass; the popout mirrors output mode/channels and the macOS popout's safe-area/guide overlay set, without editing selection gizmos. View ▸ Popout Viewer availability/check state and direct `viewer.popout` dispatch are implemented, while unrelated viewer capability gaps stay explicit refusals. Linux visibility is inferred from paint activity because GPUI exposes no truthful cross-backend minimized/occluded bit: playback-tick inactivity stops runtime frame requests through `set_shown(false)` and surface delivery, and the first paint after visibility resumes them. Popout close removes its sink and marks the surface closed before window teardown; project/quit close paths use the same ordering. Popout geometry rides in the A5x per-project record as optional `popout_geometry` (position only where the platform exposes it; Wayland stores size/fullscreen/maximized honestly). macOS popout construction and call sites are unchanged.

### C22 — Readback contract and capture-dependent agent attachments (rest of S10)

**Goal.** Split capture from geometry: introduce an explicit settled-frame/readback contract, implement it on Linux, then compile capture-dependent agent attachment preview/region capture flows.
**Files.** Engine readback/snapshot portions of runtime, capture portions of `region_attach.rs`, attachment preview rendering, consent interactions.
**Seams used.** ViewerSurface snapshot/readback capability, EngineHost/ViewerRuntime, AlertHost.
**Tests.** Offscreen settled-frame readback fixtures; capture reducer tests; refusal when readback capability is absent; no screen-recording access expansion. **GPU.** Yes. **macOS risk.** Medium. Preserve macOS capture timing/ownership semantics.

**Status.** Linux implements the platform-neutral `SettledFrameRequest`/`SettledFrame` contract on `ViewerRuntime`: an exact final-output composition frame is rendered offscreen at the requested time/size on a capture-owned renderer, pending extension/media/compatibility/shader/watchdog/stand-in states are awaited only until the caller's timeout, and the display-encoded sRGB RGBA8 texels are copied GPU → CPU in a tightly packed premultiplied format. Hidden, retired or GPU-less runtimes and frames with layer/render failures refuse with their reason; no placeholder or silently black substitute is attached. The capture renderer disables preview layer isolation and Media Offline cards, keeps decode and GPU readback waits inside the caller's deadline, refreshes still-resolving media paths for the captured document revision, and rechecks visibility/retirement before accepting pixels. The Linux capability bit is now true, while runtimes without the operation keep the trait's truthful default refusal. Region selection uses that contract rather than the C19 geometry JSON: it captures at the bounded composition readback size, intersects drags with the visible viewer picture while preserving the whole-frame click, crops the selected composition-space region by rounding both scaled edges, composites transparent pixels over black as the desktop readback does, and attaches a real PNG plus thumbnail/spatial `targetContext` to the same thread-targeted Agent payload. C19's document-currency fences and full-access consent reducers are unchanged. Offscreen tests cover known solid-composition pixels with tolerance and a region crop, hidden/timeout/default-capability refusal, PNG crop/resize encoding, and an end-to-end offscreen-runtime → PNG attachment → Agent panel reducer/store path. This is strictly the editor's own composition readback; no desktop/screen-recording or capture-crate access was added.

### C23 — Extension-free render/delivery preflight before cutover

**Goal.** Define and implement the shared rule for projects whose stored extension data cannot execute on Linux. Preserve project extension bundle/document data on load/save; inspect the bundle data available at open (`apps/native/crates/app/src/session.rs:3402-3410`) and document dependency information; mark preview degraded when required extension behavior is absent; and refuse rendered delivery when the result would omit required extension effects. This is not WebKit hosting and does not implement M7.
**Files.** Extension-capability seam, session open/save preservation points, shared export preflight module used by controller export, queued export and CLI/headless delivery, product copy for degraded/refused states.
**Seams used.** Extension capability gate, EngineHost/ViewerRuntime metadata as needed.
**Tests.** Fixture projects with extension entries survive load/save byte-semantic round trips; preflight fixtures cover immediate, queued and CLI export paths; degraded preview is reported; rendered delivery is refused rather than silently wrong. No WebKit host required. **GPU.** Render fixtures may use offscreen rendering, but preflight logic itself does not. **macOS risk.** Low-medium. The rule must be inert where extension hosting is available.

**C23 status.** The shared platform-neutral preflight lives in `seams/extensions.rs` (`preflight`/`preview_preflight`/`delivery_preflight`, pure model walking, no GPUI): it derives missing extension-provided effects, transitions and generator layers from builtin-definition membership, treats persisted `missing` placeholders as explicit rather than silent, skips only the statically-off effects the renderer's own routing skips (plain `on: false`), and scans the whole composition rather than the render range because the renderer's capability check is composition-wide — an out-of-range reference must refuse, or the failure would only move inside the render worker. Extension bundle data round-trips were already kernel behavior (`document.rs` seeds `SavePlan.extra` from the opened envelope); `project_io::main_delta_tests::extension_bundle_records_round_trip_load_and_save_semantically` proves the byte-semantic round trip, so no Linux open/save rewrite was needed. The kernel `Snapshot` now carries the opened file's immutable extension records, so a portable `.pmv` export — which renders no frames and is never refused — reseeds them into the copy through `SavePlan::set_export_extension_bundle` instead of dropping them with the source envelope. On Linux the degraded-preview notice surfaces in the hosted workspace status line (and the simple editor's notice banner), and immediate, queued (including frozen retries) and CLI/headless delivery all refuse through the same preflight. On macOS the only call site is the export coordinator's delivery worker, where hosting is available and the preflight is inert by construction (`debug_assert!(clean)`), so macOS behavior is unchanged.

### C24 — Export convergence and Linux queue compatibility (S12)

**Goal.** Before controller cutover, compile the shared export coordinator against the real controller compile closure while reusing the Linux delivery backend and preserving queued Linux jobs. `Controller::new` installs `export_coordinator::tasks` (`apps/native/crates/app/src/session.rs:1624`); the shared `EngineJob` carries macOS job activity/raster overrides (`apps/native/crates/app/src/export_coordinator.rs:945-953`), while the current Linux queue stores pinned media/byte-preserving paths (`apps/native/crates/app/src/linux/export.rs:53-89`) and the shared restore expects `originals`/`proxies`/`resources` (`export_coordinator.rs:1594-1607`). Retain the Linux queue decoder or add a compatibility reader that migrates/restores existing records; never make a previously queued job unrenderable because of the cutover.
**Files.** `export_coordinator.rs` split/adapters, `linux/export.rs` delivery backend and queue decoder, controller compile closure export glue, the CLI delivery entry at `apps/native/crates/app/src/linux/engine.rs:208-215` and queued delivery at `apps/native/crates/app/src/linux/export.rs:688-700`.
**Seams used.** PlatformIo, ShellWindow, Notifications, EngineHost/ViewerRuntime, extension preflight.
**Tests.** Restore a queue fixture written by the current Linux app and prove it renders or fails with the same user-visible reason; shared frozen-job round trip; immediate, queued and CLI export all pass through the same extension preflight; activity projection tests. **GPU.** Yes for render fixtures. **macOS risk.** Medium-high. Do not alter macOS job activity semantics.

**C24 status.** The shared export coordinator is inside the `linux-compile-shell` closure with its portable job state, frozen-record restore, queue compatibility migration and Background Tasks activity projection compiled on Linux. Engine-service job handles, engine execution, raster overrides, Controller glue and AppKit-facing presentation remain macOS-cfg'd; the toolbar projection is platform-neutral data and `session.rs` converts it to `pm_shell::ExportActivity` only at the macOS host boundary. The shipping Linux backend and queue decoder remain in `linux/export.rs`. A captured current-format queue fixture is restored by that decoder: the exact record keeps its prior “Work area is not set” delivery reason, while the same captured format with a work area renders offscreen. `Frozen::restore` accepts the Linux record through an idempotent compatibility migration that maps pinned files to originals and preserves Unix path bytes for originals and destinations. Immediate, queued/frozen-retry and CLI delivery continue to call the shared `seams/extensions.rs` delivery preflight.

### C25 — Remaining panels, split per panel (S11)

**Goal.** Compile Takes, Notes, Perf, Mixer, Shader Lab and Panel Library as separate landable subchunks, smallest first. Each subchunk is its own commit but can be one agent slice inside this sequence item.
**Files.** `takes_panel.rs`, `notes_panel.rs`, `perf_panel.rs`, `mixer_panel.rs`, `shader_panel.rs`, `panel_library.rs`, `panel_library_preview.rs`, required `builtins.rs`/v4 glue.
**Seams used.** TextInput, NativeControl/Menu, SheetHost, PlatformIo, ViewerSurface for shader/preview panels.
**Tests.** Panel reducer/publication tests; command dispatch; headless layout/scene tests; Shader Lab compile/validation without typing; perf panel uses synthetic measurements. **GPU.** Shader Lab/previews yes; others no. **macOS risk.** Medium in `builtins.rs` glue.

**Status note (2026-12-09, branch `linux/c25a-panels`).** C25a mounts Notes, Performance, Takes and Mixer in the Linux workspace in one commit per panel. Notes and Takes use their kernel-backed stores; Performance reports measured Linux facts and marks unreported counters unavailable; Mixer evaluates strips through the kernel, writes gain/mute/keyframe edits as kernel transactions, routes solo to the Linux monitor path, samples real CPAL meters and previews fader drags through the playing mix. Shader Lab and Panel Library remain outside C25a as GPU work. macOS panel edits are controller-seam extraction and cfg gating, with call sites otherwise unchanged.

**Status note (2026-12-09, branch `linux/c25b-panels`).** C25b mounts Shader Lab and the Panel Library in the Linux workspace in one commit per panel. Shader Lab extracts `shader_panel.rs` behind a `ShaderPanelController` trait: source edits run through the pm-services shader editor surface over the C05 TextInput seam, Compile checks the engine's own GLSL pipeline with diagnostics mapped to author lines, preview frames render offscreen through the render runtime, and `shader.compile`/`shader.preset:<n>` route through the workspace command bridge; the preset write crosses a `shader_transact` seam that macOS delegates to the existing `captions_apply` gesture path. The Panel Library splits `panel_library.rs` into a shared reducer/render core (`cards_for`, shelf filtering, grid geometry) and per-platform hosts; Linux renders covers offscreen through the headless gpui Linux renderer into the same PNG cover cache, the remembered-titles cache is shared as `panel_titles.rs`, and extension-provided panels are listed with C23's unavailable reason rather than missing. `panelLibrary` dispatches through the workspace command bridge. macOS library edits are move-only apart from routing titles through the extracted module.

### C26 — Real-controller compile closure behind the internal Linux target

**Goal.** Make the real `session::Controller` type-check and link on Linux behind the internal target while the legacy shell remains the shipping path. This is deliberately separate from behavior cutover because the closure includes extension state, pro-media, first-run types, viewer/runtime objects and every remaining `crate::` reference. Build the gated binary, not merely `cargo check`, so link-time platform symbols are caught. Extension modules remain gated off; pro-media compiles only far enough to preserve state and report unimplemented generation until M3 unless M3 is pulled earlier.
**Files.** `desktop_modules.rs` cfg split, `session.rs` final import/type cleanup, extension gate stubs, `pro_media` dependency/cfg preparation, first-run type extraction, compile-failure inventory fixed at seam boundaries.
**Seams used.** All core seams; no new user feature.
**Tests.** Linux compile and gated-binary link pass; module-reference inventory proves no macOS-only type remains in the Linux closure; extension entries in a fixture project survive load/save; legacy isolated-profile smoke passes unchanged. **GPU.** No new behavior. **macOS risk.** Medium-high because shared imports/types move. Keep macOS behavior move-only.

**Status note (2026-12-09, branch `linux/c26-closure`).** C26d closes the real-controller compile prefix for the shared `session::Controller` product implementation on Linux in the non-shipping `linux-compile-shell` target. The controller's engine and viewer remain behind `EngineHost`/`ViewerRuntime`; its builtins host runs the shared panel runtime and mounts timeline, surface and gizmo views through the shell bridge; the controller owns Linux popout creation/retargeting; the entry registry supports cross-window waiting; and playback status uses the runtime's presented-frame counter. Generated panels mount through the shared workspace publication path, project library/Home is presented by the controller and opens projects through the kernel library worker, pages including the Store navigate through the controller, the non-account first-run flow is driven in the shared Welcome surface, and media refresh polls source files through the engine-service sequence watch before republishing refreshed media. The Store page truthfully reports browsing, installation and publishing as unavailable on Linux; account/cloud onboarding steps and transcription downloads are likewise explicit unavailable steps, not silent successes. Extension execution remains capability-gated off while inert entries round-trip through the controller path; pro-media compiles as state plus an explicit unavailable-generation answer; render-cache/background rendering and studio/native window lifecycle objects remain M3/M4/M10 work and are enumerated truthfully by `compile_shell::remaining_prefix_boundaries`. The default Linux build has no feature enabled and remains the legacy shipping path.

### C27 — Controller cutover and retirement of `linux::Editor` (A5x/core)

**Goal.** Replace the legacy shipping editor with the real converged `session::Controller` on Linux. Linux project windows are constructed through the same factory pattern as macOS. Delete or demote legacy `Editor` code after the converged path passes the parity matrix. Because C07 already moved routing behind a controller-facing interface, this chunk is not also a window-router redesign.
**Files.** `main.rs`/`linux/entry.rs`, `linux.rs` and `linux/workspace.rs` retirement, final `Integration` implementation selection; removal of the internal non-shipping gate.
**Seams used.** All core seams.
**Tests.** Linux parity matrix: open new/library/file project; edit layer/timeline; import media; captions; export immediate/queued/CLI as applicable; close-save/don't-save/cancel; quit with blocked close; second-instance handoff. All driven by command dispatch/kernel assertions and the isolated-profile smoke. **GPU.** Yes. **macOS risk.** Highest structural risk. Mitigate by making this primarily deletion/cfg flips after all call sites already use shared APIs. Do not combine with a feature chunk.

**C27 parity status.** The rows below are `compile_shell::tests::parity_*` tests driven through the real `session::Controller` under `linux-compile-shell`. “Fixed here” means C27a added or corrected compile-shell controller routing; it does not mean the row was already passing before that slice. Later rows name the slice that closed them or the precise remaining owner.

| Parity row | C27 status |
|---|---|
| Open new project | Fixed here: `newProject` command dispatch now opens a new project through the real controller |
| Open from library | Pass |
| Open file project | Fixed here: `open` command dispatch now uses the platform project picker and the controller replacement/open path |
| Edit a layer: add, move, delete, undo and redo | Fixed here: ordinary layer creation and selection-based layer commands now route through controller-owned kernel transactions |
| Timeline edit: trim, split and move | Fixed here: selection-based trim/split/move commands now route through controller-owned kernel transactions instead of depending on the timeline surface's asynchronous client |
| Import image and video media | Fixed here: the import command now opens a file-only platform picker and admits selected media serially in the project that opened the picker; picker replies are drained on the GPUI scheduler rather than awaited from a foreign-thread-fed channel |
| Captions: add | Pass in C27b: caption commands route through the shared captions controller state and compile-shell kernel transaction path |
| Captions: import SRT | Pass in C27b: the Linux platform picker admits caption files and SRT import routes through the shared captions controller state into the kernel |
| Export immediate | Pass in C27c: `export.begin` runs through the shared export coordinator into engine-service job admission on Linux, with the destination picker answered through the Linux platform pick seam and progress/completion in the shared Background Tasks owner; adapter-free tests use a protocol-faithful fake export engine child |
| Export queued | Pass in C27c: `export.queue.add` freezes/restores through the durable render queue and `renderPending` admits the next job through the same engine-service path; cross-thread queue/runtime completions are polled on GPUI executor timers so no foreign thread wakes a GPUI task |
| Disk render cache | Pass in C27c: the real `render_frames.rs` compiles in the closure against the merged engine-service disk render cache (`EngineHost::render_cache`), storage follows ProMedia Settings › Storage through `sync_render_storage`, Keep/Delete Rendered and Render Selection route through the compile-shell viewer action surface, timeline render bars consume `render_frames::bars`/`watch`, and background fills are hosted through the compile closure's truthful no-extension raster overrides |
| CLI export where applicable | Pass: the CLI export seam is controller-independent in the compile closure |
| Close with save, don't save and cancel | Fixed here: `closeProject` and the menu's `closeTab` now route into the real controller close-intent path, and Save, Don't Save and Cancel all pass through command dispatch |
| Quit with a blocked close | Fixed here: `quit` and the menu's `pmQuit:` action now enter the real controller close-intent path and a Cancel answer keeps the session open |
| Coordinated quit after the final successful close | Pass in C27c: `lifecycle_linux.rs` owns a portable quit coordinator with no AppKit object — `begin_quit` asks every controller to close through its ordinary close-intent path, a cancellation or failed close cancels the quit, and the last successful close of any intent quits the application through GPUI |
| Second-instance handoff | Pass in C27d for shipping launches: the default `powermove-native` entry is `linux_compile::entry::run`; a same-profile second launch reuses `linux::instance` only as the socket/argv transport and `linux_compile::entry::route_forwarded_request` opens or focuses real controller windows before the second process exits 0 |

**C27d capability inventory.** The legacy `linux/**` editor was walked file by file before the shipping flip. “Carried” means the behavior is reachable in the real controller; “covered” means the behavior was already in shared controller/kernel/builtins code; “refused” means the user is told the capability is unavailable rather than receiving a silent no-op; “deferred” names an owner outside this cutover. The legacy tree still compiles in this slice only so the deletion task (C27e) can remove it in one reviewable step.

| Legacy capability (`linux/**` source) | C27d disposition |
|---|---|
| Startup, profile isolation, first project/file open, `panels:ready`, SIGTERM (`entry.rs`, `project.rs`) | Carried in `linux_compile/entry.rs`; `--profile` still supplies the kernel/journal/library roots and the shell logs `shell command=panels:ready` after panels mount. |
| Same-profile second-instance forwarding (`entry.rs`, `instance.rs`) | Carried. `linux::instance` remains only the transport/locking implementation; routing opens, focuses or adopts projects in controller windows through `linux_compile/entry.rs`. |
| Window restoration, session records, activation, close interception (`session_store.rs`, `routing.rs`, `workspace.rs`) | Carried in the controller entry/lifecycle. Geometry is clamped through the legacy session-store evidence, close requests enter controller close intents, and window registration is controller-backed. Legacy routing/workspace are retired as product owners but not yet deleted. |
| Home/project library and project opening (`home.rs`, `project.rs`) | Covered/carried by controller pages plus kernel library session calls; project rows open in real controller windows. |
| Recovery prompt and open-file recovery (`recovery_prompt.rs`) | Carried in the controller open path. Recovery decisions use the product kernel decision flow and the real Linux alert host; only the synchronous compile fixture helper keeps fixture-only cancellation semantics. |
| Modal sheets and alerts (`sheet.rs`, `alert.rs`) | Carried as Linux implementations of the portable `SheetHost`/`AlertHost` seams. Compile-only forwarding methods now reach those presenters instead of answering cancellation. |
| Provider-key prompt (`key_prompt.rs`) | Carried in the compile shell as the same secure GPUI prompt. Settings provider-key operations route to it, using the agent account workers/Secret Service path and zeroizing field behavior. |
| Composition, image-sequence and editing sheets (`c11.rs`, `c12a.rs`, `c12b.rs`) | Composition settings/new composition and Interpret Footage are carried in `linux_compile/composition_sheet.rs` and `linux_compile/interpret_sheet.rs`; media-sequence admission is carried in the shared compile import path. Pre-compose, Keyframe Value/Velocity/Scale, Speed/Duration and Expression sheets are carried in `linux_compile/editing_sheets.rs` over the same shared drafts, validation, Restore fencing and layer-plan writes. |
| Built-in project/timeline/effects/viewer panels (`panels.rs`, `panel_view.rs`) | Covered by the real `pm-builtins` runtime mounted in `builtins_linux.rs`, with native timeline/gizmo leases and shared surface views. |
| On-canvas text editing (`canvas_text.rs`, `viewer.rs` text hooks) | Carried. The compile gizmo host creates the ported hidden GPUI canvas input in `linux_compile/canvas_text.rs`: keyboard focus, IME composition, selection, local undo, clipboard keys, commit/cancel focus handoff and upright document-vertical keys reach the shared `text_edit` gesture for text-tool edits and `text.editSelected`. |
| Layer/keyframe copy, cut and paste (`linux.rs` clipboard paths) | Carried in `linux_compile/clipboard.rs`. Copies write bounded structured metadata to the system clipboard; the rich payload is used in memory only for the exact write this process still owns, and cross-process pastes read/decode metadata asynchronously without blocking the UI or following a replaced document. Menu availability is ownership/generation checked and probed rather than a silent no-op. |
| Project panel import, replacement, folder import, drops and image sequences (`panels.rs`, `c11.rs`) | Carried in compile `media_import.rs`/`media_sequence.rs`: portal file/folder picks, replacement import, drag/drop leases and sequence planning reach the real import pipeline. |
| Project panel composition open/settings/new, delete confirmation, add-to-timeline and new-comp-from-asset (`panels.rs`, `c11.rs`) | Carried through `project.effect` routing in `builtins_linux.rs`, with stale publication stamps refused. |
| Renditions/proxies and media-storage settings (`panels.rs`, `settings.rs`, `render_cache.rs`) | Carried through the controller-owned `pro_media` service: create/rebuild/delete/attach/play-original rendition commands, media preference writes, location/reveal/clear actions, and render-cache storage synchronization. |
| Interpret Footage (`c12a.rs`) | Carried in `linux_compile/interpret_sheet.rs`; file metadata is probed off-thread and Apply writes one kernel Interpret Footage transaction. |
| Captions and caption tasks (`captions.rs`, `caption_tasks.rs`) | Covered/carried by the shared captions controller state and Linux pickers closed in C27b. |
| Export, render queue, disk render cache and background tasks (`export.rs`, `render_cache.rs`, `render_commands.rs`, `render_tasks.rs`) | Covered/carried in the shared export coordinator, `render_frames.rs`, durable render queue and `tasks_window.rs` closed in C27c; Linux destination picking/reveal uses platform seams. |
| MCP host and agent tool fence (`mcp_host.rs`) | Covered/carried by the controller MCP host attachment/follow path in the compile entry. |
| Error Log window and diagnostics save (`errorLog` dispatch in `linux.rs`) | Covered/carried by the portable `error_log` window from the compile controller; Linux diagnostics saving uses the PlatformIo save picker and records picker/write failures in the log. |
| Settings window, sidebar, shortcut recording and keymap import/export (`settings.rs`, `key_prompt.rs` callers) | Carried as a controller-owned Settings sheet in `linux_compile/application_panels.rs` plus `linux_compile/settings.rs`. The shared Settings panel still owns its rows; Linux owns the sheet, section sidebar, project header facts, media settings writes, live keymap, shortcut capture and portal import/export picks. |
| Skimming preferences (`settings.rs` Timeline row) | Carried in the real controller. Skimming and audio-skimming state persists in the profile, reaches the Linux viewer runtime and timeline delegate, and is exposed in command check state. |
| Agent runtime/account environment (`agents.rs`) | Carried into the real builtins runtime with the Linux Secret Service or explicit development fake/refused keychain mode. Agent panel runs use the shared `pm-builtins`/`pm-agents` runtime. |
| Other Agent Apps registration (`agent_clients.rs`) | Carried in `linux_compile/agent_clients.rs` while reusing the legacy module's registration and atomic consent-file primitives. Settings rows inspect client state, copy manual setup JSON, and add/remove Powermove entries only after explicit controller-hosted confirmation. Headless tests do not inspect real provider configuration homes. |
| Agent panel host operations, launcher and chooser menus (`agent_ops.rs`, `panels.rs` agent-menu rows) | Carried for thread deletion consent, full-access consent, attachment picking/input, provider settings navigation, dock open/pin/close/blur, safe opening/reveal of reply media, launcher activation, pause/stop, and shell context-menu answers to `agentMenu`/`contextMenu` requests. Attachment preview and viewer-region capture truthfully refuse here: preview needs a floating native preview surface and region capture needs the viewer readback lane. `agent.visual` already refused in the legacy Linux editor and keeps that refusal. Agent turn undo/steering were macOS-only in the legacy Linux parity surface; the compile controller answers those commands with an explicit unavailable status rather than a silent no-op. |
| Viewer and popout presentation (`viewer.rs`, `popout.rs`) | Covered/carried by `viewer2_linux.rs` plus controller popout rebuild/retargeting and the engine-service Linux viewer surface. HDR/scopes frame-tap work remains outside this flip. |
| Scopes/analysis panel (shared panel plus viewer frame tap) | Deliberately deferred. The panel can compile, but the accepted-frame tap needed to feed truthful analysis belongs to the paused HDR/viewer lane; mounting a dead panel would violate the no-fake-capability rule. |
| Notes, Takes, Mixer, Shader and Performance native panels (`native_panels.rs`) | Carried through their real compile-closure panel controllers. |
| First-run account/cloud, extension execution/installation, Store network browsing/publishing, native studio panes | Deferred product/platform decisions, not silently dropped. The UI truthfully reports unavailable; inert project records and metadata are preserved. |
| Keyboard/pointer acceptance runner (`acceptance.rs`) | Dropped as acceptance-only test scaffolding. The smoke and compile-shell tests use command dispatch, GPUI tests and non-interactive process checks, not input injection. |
| `POWERMOVE_LINUX_SIMPLE_EDITOR` | Dropped as a development harness. It is not a second shipping product architecture. |

**Cutover note (C27d).** `linux-compile-shell` is now a default Linux feature rather than a second compile mode: a plain `cargo build -p pm-native-app` produces the real-controller binary. Keeping it as a feature name preserves the compile-closure test cfg while avoiding a divergent non-shipping build. The legacy editor remains compiled only because C27e owns its deletion; `main()` no longer selects it in the default shipping configuration.

### C28 — GPU media/caching/scopes sequence (M5, M3, M4, M10, M6)

**Goal.** Re-express the engine-heavy plan as compile-through-seams work after the editor cutover: scopes frame tap/panel (M5), proxy/optimized media (M3), disk render cache/background render (M4), Studio3D (M10), then HDR investigation/implementation (M6).
**Files.** `viewer2`/engine-service output readback, `pro_media.rs`, `render_frames.rs`, `storage.rs`, `pm-scene3d`/studio modules, scopes shell module.
**Tests.** Offscreen frame taps, cache/projection tests, background-render job assertions, storage accounting tests, HDR capability truthfulness tests. No input injection. **GPU.** Yes. Only one GPU-heavy chunk runs with at most one other agent, per the plan. **macOS risk.** Medium-high; isolate engine behavior from presentation changes and keep existing macOS output path stable.

M6 HDR output status: see [Linux HDR output capability](linux-hdr.md). The capability probe, output-mastering plumbing, SDR output-tone selection, PQ/HLG encode math, and offscreen colorimetry tests are implemented. Live HDR presentation remains disabled because GPUI/wgpu has no truthful HDR surface path and the probed machine reports SDR outputs.

### Items intentionally not committed by this sequence

- **M7 extension host/WebKit** remains blocked on webview technology and containment. C23 only preserves data and prevents silently wrong preview/render/delivery; it is not extension execution.
- **M8 store**, **M9 cloud account**, **M2 onboarding/account**, **M11 updater**, **T1 telemetry/crash reporting**, and **M12 full accessibility** require product/security/privacy decisions or upstream work. SecretStore/Notifications prepared here do not authorize those features.
- **A5x pointer/warp leftovers** such as infinite-drag raw motion and pointer-button state are not committed here; they need GPUI/compositor evidence. The named clipboard, off-thread-read, tab-group and window-geometry parts are distributed into C04, C07 and C13 rather than deferred as a separate chunk.



### A5x status — input, clipboard and window leftovers

Clipboard availability for Paste is cached and refreshed through GPUI's asynchronous Linux clipboard read with a five-second bound and a short refresh throttle. Menu rendering no longer performs the synchronous clipboard-item probe, and X11 ownership is a process-local ownership flag rather than an X round trip. Payload paste reads remain asynchronous; JSON decoding and project-media reconstruction run on a background executor, with document/composition retargeting cancelling the result.

Structured layer and keyframe copies travel across Powermove processes in GPUI clipboard-string metadata. On both Wayland and X11, GPUI publishes that metadata under the private `application/x-gpui-clipboard-metadata` MIME type alongside the plain-text clipboard string; GPUI's portable clipboard API does not expose arbitrary separate MIME entries, so the structured payload is a versioned JSON envelope inside that sideband rather than a parallel clipboard format. The envelope is bounded to 8 MiB and rejects malformed JSON, the wrong format/version/kind, non-finite keyframe times and excessive keyframe counts. Only memory-backed media bytes are carried inline; file and project media remain references that are re-read and validated during decode. A foreign clipboard write loses process-local ownership/generation and the paste rereads the current clipboard, so stale structured data cannot paste after another application replaces the clipboard.

Per-project Linux window geometry now persists normal size, fullscreen and maximized state. Restore clamps frames to currently connected displays and discards invalid, off-screen or uselessly tiny geometry before opening the window. Native OS window tab groups are not implemented: the Linux GPUI platform leaves `tabbed_windows`, tab-bar visibility and tabbing identifiers at the portable API's unsupported defaults, and X11/Wayland expose no macOS-style window tab group contract. Linux therefore reports tab commands truthfully unavailable rather than simulating OS tabs.

## 4. Risks and open questions

1. **Compile closure vs small chunks.** `session.rs` imports much of the desktop surface. The internal Linux compile target can drift into a parallel product shell if it grows runtime delegation rather than compiling real modules. Mitigation: it is non-shipping, appears early at C08, uses named accessors/commands rather than mutable `linux::Editor` delegation, builds a gated binary at C26, and is removed at the C27 cutover.
2. **macOS cannot be compile-checked here today.** The target check fails in `objc2-exception-helper` before app type-checking because Linux `cc` rejects Apple flags. This is the largest verification limitation. Mitigation: move-only extraction, cfg-macos isolation, review, and eventually a working cross toolchain or macOS CI/agent outside this design. Until then macOS compile status is explicitly unverified, never implied.
3. **Sheet host fidelity.** AppKit sheets provide focus order, key equivalents, validation-reserved layout, colour wells, popup behavior, continuous edits and end-editing commits. A GPUI host can match behavior but is a real implementation, not a skin. Mitigation: C01-C03 sequence model, contract and one form before the sheet-heavy S2 chunk; tests distinguish `Changed` from `Committed` and use direct model events.
4. **Text editing parity.** Native macOS text has system IME/undo/accessibility behavior. GPUI Linux text may not match all of it. The seam must expose capability gaps honestly; composer and captions are the riskiest consumers.
5. **Viewer presentation and runtime threading.** macOS uses Metal layers/display-linked output; Linux uses wgpu textures inside GPUI. Frame pacing, color management, popouts and readback semantics may differ, and engine-worker presentation must never call main-thread GPUI objects directly. SDR correctness comes before HDR; unsupported output modes and non-atomic viewer replacement must be explicit capability gaps rather than silent fallbacks.
6. **GPUI sheet performance.** Large forms (Settings, shortcuts) can create many entities/widgets. The sheet host should reuse control implementations and measure layout/render cost in headless/offscreen tests before the GPUI settings rewrite is expanded.
7. **File drop lifetime.** Linux file-manager drops usually reference stable paths, unlike macOS promised-file drops. Copying every drop would be wasteful; not copying materialized payload drops would lose data. The lease design must distinguish producers.
8. **Notifications differ by platform.** XDG has no exact UNUserNotificationCenter authorization/sound/tag semantics, and the current GPUI helper does not return delivery acknowledgement. The adapter must use or extend an acknowledging transport; product copy must not promise macOS-only behavior.
9. **Settings rewrite size.** Settings chrome is thousands of lines and AppKit-load-bearing. Treat it as a staged rewrite behind `SettingsHost`; do not let it block the entire convergence, and do not rewrite macOS settings before Linux parity evidence exists.
10. **Extension/WebKit exclusion.** M7 is out. C23 makes degradation explicit and prevents silently wrong immediate, queued or CLI rendered delivery, but projects using extension effects/panels still cannot be fully rendered or exported on Linux until M7. Product wording for degraded preview/refusal remains an open question; stored extension entries must survive round trips.
11. **Contributor lanes.** Flatpak/CI, decoder/media internals, kernel command-layer tests and capture/screencast code are excluded. Convergence work must route around them or ask the owning lane rather than editing them.
12. **No-input-injection verification.** Some interactive behaviors (focus restoration, menu key equivalents, drag cancellation) cannot be proven by real input in the automated Linux environment assumed here. The accepted evidence is state-machine/command/API-level tests plus the isolated-profile non-interactive smoke; remaining manual QA is outside these chunks and must be explicitly scheduled.

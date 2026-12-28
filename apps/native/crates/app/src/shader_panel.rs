//! Window ▸ Panels ▸ Shader (S096, Shader Lab) over pm-services
//! `surfaces::shader`: the source of the selected shader layer (else the
//! first in the composition) in a native code editor. Typing writes the
//! layer live, 420 ms after a pause, as one `Edit Shader` gesture per focus,
//! so the viewer shows each change and Undo steps by gesture. Compile
//! (⌘Return) checks the source with the engine's own GLSL pipeline and shows
//! the uniform count or the first error; Presets replace the source as one
//! `Shader Preset` step. The renderer keeps the last good program meanwhile.
use gpui::{prelude::*, *};
use pm_kernel::{Call, Caller, GestureCall, Reply, Request, WriteBody};
use pm_services::surfaces::{
    DocumentStamp,
    shader::{CompileInput, Compiled, Diagnostic, Editor, Layer, selected_shader},
};
use pm_shell::MenuEntry;
#[cfg(target_os = "macos")]
use pm_shell::text::{TextEvent, TextField, TextKind};
#[cfg(target_os = "linux")]
use pm_shell::text_input::{TextEvent, TextInputKind, TextInputView as TextField};
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

const TICK: Duration = Duration::from_millis(100);

/// The engine's verdict on shader-layer source: the GLSL the compositor
/// draws (`PM.SHADER_HEADER` + code), its diagnostics in the author's lines,
/// and the `@param` uniforms the inspector binds.
pub struct EngineCompiler;
impl EngineCompiler {
    pub fn compile(&mut self, input: &CompileInput) -> pm_services::Result<Compiled> {
        use pm_render::shader_layers::{
            parse_uniforms, shader_layer_program,
            translate::{Verdict, verdict},
        };
        let (source, offset) = shader_layer_program(&input.code);
        let diagnostics = match verdict(&source, offset).1 {
            Verdict::Ready(_) => vec![],
            Verdict::Refused(failure) | Verdict::NeedsFallback(failure) => {
                let mut list: Vec<Diagnostic> = failure
                    .diagnostics
                    .iter()
                    .map(|d| Diagnostic {
                        message: d.message.clone(),
                        line: d.line.filter(|l| *l > 0),
                        column: None,
                    })
                    .collect();
                if list.is_empty() {
                    list.push(Diagnostic {
                        message: failure.message.clone(),
                        line: None,
                        column: None,
                    });
                }
                list
            }
        };
        let uniforms: Vec<Value> = parse_uniforms(&input.code)
            .iter()
            .map(|u| json!({"name":u.name,"type":u.ty.name()}))
            .collect();
        Ok(Compiled {
            diagnostics,
            uniform_definitions: json!(uniforms),
        })
    }
}
/// The status bar's line for a compile result.
pub fn status_line(result: &Compiled) -> (bool, String) {
    match result.diagnostics.first() {
        None => {
            let n = result.uniform_definitions.as_array().map_or(0, Vec::len);
            let unit = if n == 1 { "uniform" } else { "uniforms" };
            (true, format!("Compiled · {n} {unit}"))
        }
        Some(d) => {
            let first = d
                .message
                .lines()
                .next()
                .unwrap_or("The shader does not compile.");
            (
                false,
                match d.line {
                    Some(line) => format!("Line {line}: {first}"),
                    None => first.to_owned(),
                },
            )
        }
    }
}

struct Open {
    layer: String,
    editor: Editor,
    field: Entity<TextField>,
    _events: Subscription,
    /// The kernel gesture this focus writes through.
    gesture: Option<u64>,
}
#[derive(Default)]
pub struct State {
    open: Option<Open>,
    status: Option<(bool, String)>,
    compiling: Option<Instant>,
    painted: Option<Instant>,
    running: bool,
    epoch: Option<Instant>,
    /// The open composition's shader layers at (document, revision).
    layers: Option<((u64, u64), Vec<Layer>)>,
}
impl State {
    fn now(&mut self) -> u64 {
        self.epoch
            .get_or_insert_with(Instant::now)
            .elapsed()
            .as_millis() as u64
    }
}

pub(crate) trait ShaderPanelController: Sized + 'static {
    fn shader_kernel(&self) -> pm_kernel::KernelHandle;
    fn shader_project(&self) -> Option<String>;
    fn shader_published(&self) -> Option<Arc<pm_kernel::Published>>;
    fn shader_time(&self) -> f64;
    fn shader_tokens(&self) -> pm_design::Tokens;
    fn shader_state(&mut self) -> &mut State;
    fn shader_message(&mut self, message: String, cx: &mut Context<Self>);
    fn shader_context_menu(&self, entries: &[MenuEntry], x: f32, y: f32, cx: &mut Context<Self>);
    /// One edit as one Undo step; `then` runs once the kernel applied it.
    fn shader_transact(
        &mut self,
        label: &str,
        commands: Vec<pm_kernel::Command>,
        then: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    );

    fn shader_stamp(&self) -> Option<DocumentStamp> {
        let p = self.shader_published()?;
        Some(DocumentStamp {
            project: p.project.clone(),
            session: p.snapshot.doc_id,
            revision: p.revision(),
        })
    }
    /// The open composition's shader layers, read once per revision.
    fn shader_layers(&mut self) -> Vec<Layer> {
        let Some(p) = self.shader_published() else {
            return vec![];
        };
        let stamp = (p.snapshot.doc_id, p.revision());
        if let Some((at, layers)) = &self.shader_state().layers
            && *at == stamp
        {
            return layers.clone();
        }
        let layers = read_shader_layers(&p);
        self.shader_state().layers = Some((stamp, layers.clone()));
        layers
    }
    /// Keeps the editor on the shown layer and takes publications into it.
    fn shader_sync(&mut self, layer: Option<&Layer>, window: &mut Window, cx: &mut Context<Self>) {
        let stamp = self.shader_stamp();
        let same = self.shader_state().open.as_ref().map(|o| o.layer.as_str())
            == layer.map(|l| l.id.as_str());
        if same {
            let mut refresh = None;
            if let (Some(layer), Some(stamp)) = (layer, stamp) {
                let state = self.shader_state();
                if let Some(open) = &mut state.open {
                    let before = open.editor.draft.clone();
                    let _ = open.editor.publication(stamp, layer);
                    if open.editor.draft != before {
                        refresh = Some((open.field.clone(), open.editor.draft.clone()));
                    }
                }
            }
            if let Some((field, draft)) = refresh {
                field.update(cx, |f, cx| f.set_value(&draft, cx));
            }
            return;
        }
        self.shader_finish(cx);
        {
            let state = self.shader_state();
            state.open = None;
            state.status = None;
        }
        let (Some(layer), Some(stamp)) = (layer, stamp) else {
            return;
        };
        let tokens = self.shader_tokens();
        let code = layer.code.clone();
        let field = cx.new(|cx| {
            #[cfg(target_os = "macos")]
            {
                let mut f = TextField::new(
                    TextKind::Multiline,
                    "Shader source code",
                    &code,
                    tokens,
                    window,
                    cx,
                );
                f.code_editor(pm_design::MONO_FONT);
                f
            }
            #[cfg(target_os = "linux")]
            {
                let _ = window;
                TextField::with_kind(
                    TextInputKind::Multiline,
                    "Shader source code",
                    code,
                    tokens,
                    cx,
                )
            }
        });
        let events = cx.subscribe(&field, |v, _, event: &TextEvent, cx| match event {
            TextEvent::Changed(code) => {
                let now = v.shader_state().now();
                let locked = {
                    let state = v.shader_state();
                    match &mut state.open {
                        Some(open) => {
                            open.editor.focus();
                            open.editor.input(code.clone(), now).is_err() && open.editor.locked
                        }
                        None => false,
                    }
                };
                if locked {
                    v.shader_state().status =
                        Some((false, "Unlock the layer to edit its shader.".into()));
                }
                v.shader_start(cx);
            }
            TextEvent::Committed(_) | TextEvent::Cancelled => v.shader_blur(cx),
            // Linux's TextInput reports focus loss as Blurred; when the draft
            // is back at its written text no Committed precedes it, and the
            // gesture would stay open. macOS keeps its own commit/cancel pair.
            #[cfg(target_os = "linux")]
            TextEvent::Blurred => v.shader_blur(cx),
            _ => {}
        });
        self.shader_state().open = Some(Open {
            layer: layer.id.clone(),
            editor: Editor::new(stamp, layer.id.clone(), layer.code.clone(), layer.locked),
            field,
            _events: events,
            gesture: None,
        });
        self.shader_compile(cx);
    }
    /// Pending typing, flushed after the pause; the final write ends the gesture.
    fn shader_flush(&mut self, force: bool, cx: &mut Context<Self>) {
        let now = self.shader_state().now();
        let write = {
            let state = self.shader_state();
            match &mut state.open {
                Some(open) => open.editor.flush(now, force),
                None => None,
            }
        };
        if let Some(write) = write {
            self.shader_send(write, cx);
        }
    }
    /// One write through the focus's gesture; the editor hears the real ack.
    fn shader_send(&mut self, write: pm_services::surfaces::shader::Write, cx: &mut Context<Self>) {
        let Some(gesture) = self.shader_state().open.as_ref().map(|o| o.gesture) else {
            return;
        };
        let Some(project) = self.shader_project() else {
            return;
        };
        let kernel = self.shader_kernel();
        let time = self.shader_time();
        cx.spawn(async move |this, cx| {
            let call = |call: Call| kernel.call(&project, Request::new(Caller::native(), call));
            let mut gesture = gesture;
            let mut result: Result<(), String> = Ok(());
            if let Some(command) = &write.command {
                if gesture.is_none() {
                    match call(
                        GestureCall::Begin {
                            label: "Edit Shader".into(),
                        }
                        .into(),
                    )
                    .await
                    {
                        Some(Ok(ack)) => match ack.reply {
                            Reply::Gesture(id) => gesture = Some(id),
                            Reply::Throw(e) => result = Err(e.to_string()),
                            _ => result = Err("The edit wasn't accepted".into()),
                        },
                        _ => result = Err("The edit wasn't accepted".into()),
                    }
                }
                if let (Ok(()), Some(id)) = (&result, gesture) {
                    let patch = pm_model::json::parse(&command["patch"].to_string())
                        .ok()
                        .and_then(|p| match p {
                            pm_model::Value::Object(map) => Some(map),
                            _ => None,
                        })
                        .unwrap_or_default();
                    let step = pm_kernel::ContentCommand::Set {
                        layer_id: write.layer_id.clone(),
                        patch,
                        time,
                    };
                    let body = WriteBody::Commands(vec![step.into()]);
                    match call(
                        GestureCall::Step {
                            gesture: id,
                            body,
                            replace: true,
                        }
                        .into(),
                    )
                    .await
                    {
                        Some(Ok(ack)) if !matches!(ack.reply, Reply::Throw(_)) => {}
                        Some(Ok(ack)) => {
                            if let Reply::Throw(e) = ack.reply {
                                result = Err(e.to_string());
                            }
                        }
                        _ => result = Err("The edit wasn't accepted".into()),
                    }
                }
            }
            if write.finish_gesture
                && let Some(id) = gesture.take()
            {
                let _ = call(GestureCall::Commit { gesture: id }.into()).await;
            }
            let _ = this.update(cx, |v, cx| {
                let stamp = v.shader_stamp();
                if let Some(open) = &mut v.shader_state().open {
                    open.gesture = gesture;
                    let answer = match (result, stamp) {
                        (Ok(()), Some(stamp)) => Ok(stamp),
                        (Err(e), _) => Err(e),
                        (Ok(()), None) => Err("The project closed".into()),
                    };
                    open.editor.acknowledged(write.ticket, answer);
                }
                // The status follows the source once typing pauses.
                let ready = v
                    .shader_state()
                    .open
                    .as_ref()
                    .is_some_and(|o| o.editor.compile().is_ok());
                if ready {
                    v.shader_compile(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }
    fn shader_blur(&mut self, cx: &mut Context<Self>) {
        let now = self.shader_state().now();
        let write = {
            let state = self.shader_state();
            match &mut state.open {
                Some(open) => open.editor.blur(now),
                None => None,
            }
        };
        if let Some(write) = write {
            self.shader_send(write, cx);
        }
    }
    /// Ends the open editor's gesture (its layer is leaving the panel).
    fn shader_finish(&mut self, cx: &mut Context<Self>) {
        self.shader_blur(cx);
    }
    /// ⌘Return / Compile: the engine's check of the written source.
    fn shader_compile(&mut self, cx: &mut Context<Self>) {
        self.shader_flush(true, cx);
        let input = {
            let state = self.shader_state();
            state.open.as_ref().map(|open| open.editor.compile())
        };
        let Some(input) = input else {
            return;
        };
        let Ok(input) = input else {
            // Still writing: compile once the write lands.
            let entity = cx.entity();
            cx.spawn(async move |_, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(150))
                    .await;
                entity.update(cx, |v, cx| v.shader_compile(cx));
            })
            .detach();
            return;
        };
        self.shader_state().compiling = Some(Instant::now());
        let layer = input.layer_id.clone();
        let job = cx
            .background_executor()
            .spawn(async move { EngineCompiler.compile(&input) });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |v, cx| {
                v.shader_state().compiling = None;
                if v.shader_state().open.as_ref().map(|o| &o.layer) == Some(&layer) {
                    v.shader_state().status = Some(match result {
                        Ok(compiled) => status_line(&compiled),
                        Err(e) => (false, e.to_string()),
                    });
                }
                cx.notify();
            });
        })
        .detach();
    }
    fn shader_start(&mut self, cx: &mut Context<Self>) {
        if self.shader_state().running {
            return;
        }
        self.shader_state().running = true;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                let alive = this.update(cx, |v, cx| {
                    v.shader_flush(false, cx);
                    let busy = v
                        .shader_state()
                        .open
                        .as_ref()
                        .is_some_and(|o| !o.editor.can_retire());
                    let idle = v
                        .shader_state()
                        .painted
                        .is_none_or(|p| p.elapsed() > Duration::from_secs(1));
                    if !busy && idle {
                        v.shader_state().running = false;
                        return false;
                    }
                    if v.shader_state()
                        .compiling
                        .is_some_and(|c| c.elapsed() >= Duration::from_millis(500))
                    {
                        cx.notify();
                    }
                    true
                });
                if !matches!(alive, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }
    /// Presets ▸ a shipped preset: the whole source, one `Shader Preset` step.
    fn shader_preset(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(preset) = pm_render::shader_layers::builtins().presets.get(index) else {
            return;
        };
        let preset_code = preset.code.clone();
        let Some((locked, busy, layer_id)) = ({
            let state = self.shader_state();
            state.open.as_ref().map(|open| {
                (
                    open.editor.locked,
                    open.gesture.is_some() || !open.editor.can_retire(),
                    open.layer.clone(),
                )
            })
        }) else {
            return;
        };
        if locked {
            return self.shader_message("Unlock the layer to edit its shader.".into(), cx);
        }
        // Typing so far is its own step, committed first; the preset is the next.
        if busy {
            self.shader_blur(cx);
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(150))
                    .await;
                let _ = this.update(cx, |v, cx| v.shader_preset(index, cx));
            })
            .detach();
            return;
        }
        let mut patch = pm_model::Map::new();
        patch.insert("code", pm_model::Value::from(preset_code.as_str()));
        let command = pm_kernel::ContentCommand::Set {
            layer_id,
            patch,
            time: self.shader_time(),
        };
        self.shader_transact(
            "Shader Preset",
            vec![command.into()],
            |v, cx| {
                // The editor opens again on the preset's source.
                v.shader_state().open = None;
                cx.notify();
            },
            cx,
        );
    }
    fn shader_command(&mut self, name: &str, cx: &mut Context<Self>) -> bool {
        match name {
            "shader.compile" => self.shader_compile(cx),
            other => match other
                .strip_prefix("shader.preset:")
                .and_then(|i| i.parse().ok())
            {
                Some(index) => self.shader_preset(index, cx),
                None => return false,
            },
        }
        true
    }
}

pub(crate) fn panel<H: ShaderPanelController>(
    v: &mut H,
    id: &str,
    bounds: pm_shell::layout::Rect,
    window: &mut Window,
    cx: &mut Context<H>,
) -> Option<AnyElement> {
    (id == "shader").then(|| render(v, bounds, window, cx))
}

fn read_shader_layers(p: &pm_kernel::Published) -> Vec<Layer> {
    let Some(root) = p.snapshot.root() else {
        return vec![];
    };
    let open = p.snapshot.open_comp();
    let Some(comp) = pm_kernel::model::comp_node(root, open.as_deref()) else {
        return vec![];
    };
    // Only shader layers are read; a large composition isn't converted.
    pm_kernel::model::list_layers(root, open.as_deref())
        .into_iter()
        .filter(|l| l.kind == "shader")
        .filter_map(|l| {
            let node = pm_kernel::model::layers_of(comp).nth(l.index)?;
            Some(Layer {
                code: node
                    .get("d")
                    .and_then(|d| d.get("code"))
                    .and_then(pm_model::Node::as_str)
                    .unwrap_or_default()
                    .into(),
                id: l.id,
                kind: "shader".into(),
                locked: l.locked,
            })
        })
        .collect()
}

#[cfg(any(
    target_os = "macos",
    target_os = "linux"
))]
impl ShaderPanelController for crate::session::Controller {
    fn shader_kernel(&self) -> pm_kernel::KernelHandle {
        self.kernel.clone()
    }

    fn shader_project(&self) -> Option<String> {
        self.session.as_ref().map(|session| session.project.clone())
    }

    fn shader_published(&self) -> Option<Arc<pm_kernel::Published>> {
        self.published.clone()
    }

    fn shader_time(&self) -> f64 {
        self.time()
    }

    fn shader_tokens(&self) -> pm_design::Tokens {
        self.host.borrow().tokens.clone()
    }

    fn shader_state(&mut self) -> &mut State {
        &mut self.shader
    }

    fn shader_message(&mut self, message: String, cx: &mut Context<Self>) {
        self.note(message, cx);
    }

    fn shader_context_menu(&self, entries: &[MenuEntry], x: f32, y: f32, _cx: &mut Context<Self>) {
        self.host.borrow().context_menu(entries, x, y);
    }

    fn shader_transact(
        &mut self,
        label: &str,
        commands: Vec<pm_kernel::Command>,
        then: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        self.captions_apply(label, commands, then, cx);
    }
}

fn render<H: ShaderPanelController>(
    v: &mut H,
    bounds: pm_shell::layout::Rect,
    window: &mut Window,
    cx: &mut Context<H>,
) -> AnyElement {
    let t = v.shader_tokens();
    let (c, m, ty) = (&t.colors, &t.metrics, &t.typography);
    let height = (bounds.h - m.header).max(0.);
    v.shader_state().painted = Some(Instant::now());
    let layers = v.shader_layers();
    let selection = v
        .shader_published()
        .as_ref()
        .map(|p| p.selection.layers().to_vec())
        .unwrap_or_default();
    let shown = selected_shader(&layers, &selection).cloned();
    v.shader_sync(shown.as_ref(), window, cx);
    let open = {
        let state = v.shader_state();
        state.open.as_ref().map(|open| {
            (
                open.field.clone(),
                open.editor.locked,
                state.status.clone(),
                state.compiling,
            )
        })
    };
    let Some((field, locked, status, compiling)) = open else {
        return pm_shell::kit::empty_state(
            &t,
            "chevron.left.forwardslash.chevron.right",
            "No Shader Layers",
            "This project does not contain any editable shader layers.",
        )
        .w_full()
        .h(px(height))
        .justify_center()
        .p(px(m.inset))
        .into_any_element();
    };
    let (ok, text) = if locked {
        (true, "Unlock the layer to edit its shader.".to_owned())
    } else if compiling.is_some_and(|c| c.elapsed() >= Duration::from_millis(500)) {
        (true, "Compiling…".to_owned())
    } else {
        status.unwrap_or((true, String::new()))
    };
    let compiling_text = text == "Compiling…";
    let symbol = (!text.is_empty() && !locked && !compiling_text).then(|| {
        pm_shell::symbol::symbol(
            if ok {
                "checkmark.circle.fill"
            } else {
                "exclamationmark.triangle.fill"
            },
            m.symbol_panel,
            pm_shell::symbol::Weight::Medium,
            if ok { c.success } else { c.danger },
            window,
        )
    });
    let presets: Vec<MenuEntry> = pm_render::shader_layers::builtins()
        .presets
        .iter()
        .enumerate()
        .map(|(i, p)| MenuEntry::item(p.name.clone(), format!("shader.preset:{i}")))
        .collect();
    let hover = c.hover;
    let button = |id: &'static str, label: &'static str| {
        div()
            .id(id)
            .role(Role::Button)
            .aria_label(label)
            .flex_none()
            .h(px(m.control))
            .px(px(t.space.lg))
            .flex()
            .items_center()
            .justify_center()
            .whitespace_nowrap()
            .rounded(px(m.control_radius))
            .bg(rgb(c.raised))
            .border_1()
            .border_color(rgb(c.separator))
            .cursor_pointer()
            .hover_style(move |s| s.bg(rgb(hover)))
            .text_size(px(ty.label))
            .font_weight(FontWeight(ty.medium_weight))
            .text_color(rgb(c.text))
            .child(label)
    };
    let bar = div()
        .flex_none()
        .h(px(m.header))
        .px(px(m.inset))
        .flex()
        .items_center()
        .gap(px(m.gap))
        .border_t_1()
        .border_color(rgb(c.separator))
        .children(symbol)
        .child(
            div()
                .id("shader-status")
                .flex_1()
                .min_w(px(0.))
                .truncate()
                .text_size(px(ty.body))
                .text_color(rgb(if locked { c.muted } else { c.text }))
                .child(text),
        )
        .child(button("shader-presets", "Presets").on_click(cx.listener(
            move |v, e: &ClickEvent, _, cx| {
                let at = e.position();
                v.shader_context_menu(&presets, f32::from(at.x), f32::from(at.y), cx);
            },
        )))
        .child(
            button("shader-compile", "Compile")
                .tooltip(pm_shell::view::tooltip(
                    &t,
                    if cfg!(target_os = "linux") {
                        format!("Compile · {}", pm_shell::menu::linux_shortcut("cmd+enter"))
                    } else {
                        "Compile · ⌘Return".to_owned()
                    },
                ))
                .on_click(cx.listener(|v, _, _, cx| v.shader_compile(cx))),
        );
    div()
        .id("shader-lab")
        .w_full()
        .h(px(height))
        .flex()
        .flex_col()
        .on_key_down(cx.listener(|v, e: &KeyDownEvent, _, cx| {
            if e.keystroke.key == "enter" && e.keystroke.modifiers.secondary() {
                v.shader_compile(cx);
                cx.stop_propagation();
            }
        }))
        .child(
            div()
                .flex_1()
                .min_h(px(0.))
                .p(px(m.inset))
                .child(
                    div()
                        .size_full()
                        .when(cfg!(target_os = "linux"), |d| {
                            d.p(px(t.space.md))
                                .rounded(px(m.control_radius))
                                .bg(rgb(c.field))
                                .border_1()
                                .border_color(rgb(c.hairline))
                        })
                        .child(field),
                ),
        )
        .child(bar)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{CompileInput, Compiler, DocumentStamp, EngineCompiler, status_line};

    fn input(code: &str) -> CompileInput {
        CompileInput {
            stamp: DocumentStamp {
                project: "p".into(),
                session: 1,
                revision: 1,
            },
            layer_id: "s".into(),
            code: code.into(),
        }
    }

    #[test]
    fn source_fed_through_the_model_is_what_compiles() {
        use pm_services::surfaces::shader::Editor;
        let stamp = DocumentStamp {
            project: "p".into(),
            session: 1,
            revision: 1,
        };
        let good = pm_render::shader_layers::builtins().presets[0].code.clone();
        let mut editor = Editor::new(stamp, "s".into(), String::new(), false);
        // No typing: the draft arrives through the model, as a host would feed it.
        editor.focus();
        editor
            .input(good.clone(), 0)
            .expect("unlocked focused input");
        let write = editor.flush(0, true).expect("a dirty draft flushes");
        assert!(
            write.command.is_some(),
            "the flush carries the layer patch command"
        );
        // The kernel round-trip acknowledges the write; only then may compile run.
        editor.acknowledged(
            write.ticket,
            Ok(DocumentStamp {
                revision: write.stamp.revision + 1,
                ..write.stamp.clone()
            }),
        );
        let compile = editor.compile().expect("clean drafts compile");
        assert_eq!(
            compile.code, good,
            "the model's draft is the compiled source"
        );
        assert_eq!(compile.layer_id, "s");
        let compiled = EngineCompiler.compile(&compile).unwrap();
        assert!(
            compiled.diagnostics.is_empty(),
            "a shipped preset compiles clean: {:?}",
            compiled.diagnostics
        );
    }

    #[test]
    fn compile_errors_map_to_author_lines() {
        // The mistake is on the author's third line; the engine's header
        // lines must not shift the report.
        let broken = "void main() {
  vec4 c = vec4(1.0);
  gl_FragColor = vec4(nope);
}";
        let compiled = EngineCompiler.compile(&input(broken)).unwrap();
        let diagnostic = compiled
            .diagnostics
            .first()
            .expect("broken source reports a diagnostic");
        assert_eq!(
            diagnostic.line,
            Some(3),
            "the error maps to the author's line: {diagnostic:?}"
        );
        let (ok, line) = status_line(&compiled);
        assert!(!ok);
        assert!(line.starts_with("Line 3: "), "{line}");
    }

    #[test]
    fn the_written_shader_renders_an_offscreen_preview_frame() {
        use pm_protocol::color::Precision;
        use pm_protocol::common::{Size, Ticks};
        use pm_render::{MapResolver, RenderRequest, Renderer};
        let Ok(mut renderer) = Renderer::headless() else {
            // No GPU adapter in this environment; the compile tests still cover validation.
            return;
        };
        let code = pm_render::shader_layers::builtins().presets[0].code.clone();
        assert!(
            EngineCompiler
                .compile(&input(&code))
                .unwrap()
                .diagnostics
                .is_empty(),
            "the previewed source first validates through the compile path"
        );
        let layer = serde_json::json!({
            "id": "s", "type": "shader", "name": "s", "from": 0, "dur": 10, "on": true, "lock": false,
            "threeD": false, "solo": false, "blend": "normal", "mblur": false, "parent": null,
            "group": null, "matteSource": null,
            "p": {
                "anchor.x": {"v": 0, "kf": [], "expr": null}, "anchor.y": {"v": 0, "kf": [], "expr": null},
                "position.x": {"v": 0, "kf": [], "expr": null}, "position.y": {"v": 0, "kf": [], "expr": null},
                "scale.x": {"v": 100, "kf": [], "expr": null}, "scale.y": {"v": 100, "kf": [], "expr": null},
                "rotation": {"v": 0, "kf": [], "expr": null}, "opacity": {"v": 100, "kf": [], "expr": null},
                "skew": {"v": 0, "kf": [], "expr": null}
            },
            "fx": [], "transitionIn": null, "transitionOut": null, "masks": [],
            "d": { "code": code, "uniforms": {} }
        });
        let document = serde_json::json!({
            "id": "P", "name": "p", "w": 64, "h": 64, "fps": 30.0, "dur": 10, "bg": "#000000",
            "backgroundFill": { "type": "none", "angle": 0, "stops": [{ "id": "s1", "color": "#000000", "position": 0 }] },
            "compId": "P-root", "compName": "p", "markers": [], "work": [0, 10], "params": {},
            "revision": 0, "edits": [], "created": 0, "shutter": 0.5, "layers": [layer], "assets": {}, "comps": {}
        });
        let document = pm_model::Document::new(
            Some(pm_model::json::parse(&document.to_string()).unwrap()),
            1,
        );
        let mut request = RenderRequest::sized(Size::new(64, 64), Precision::Float16);
        request.background = false;
        let ticks = Ticks::new(pm_time::TICKS_PER_SECOND as i64).unwrap();
        let first = renderer
            .render(
                &document,
                "P-root",
                ticks,
                &request,
                &MapResolver::default(),
            )
            .expect("the shader composition renders");
        assert!(
            first.failures.is_empty(),
            "no layer failure in the preview frame: {:?}",
            first.failures
        );
        let first = renderer.read_rgba(&first).expect("frame readback");
        let second = renderer
            .render(
                &document,
                "P-root",
                ticks,
                &request,
                &MapResolver::default(),
            )
            .expect("the comparison frame renders");
        let second = renderer.read_rgba(&second).expect("comparison readback");
        assert_eq!(first.len(), second.len(), "same frame geometry");
        // The same source renders the same frame, within float quantization.
        let tolerance = 2.0 / 255.0;
        let differing = first
            .iter()
            .zip(second.iter())
            .filter(|(a, b)| (*a - *b).abs() > tolerance)
            .count();
        assert!(
            differing == 0,
            "preview frames agree within tolerance ({differing} differing samples)"
        );
        assert!(
            first.iter().any(|c| *c > 0.01),
            "the preset shader draws a non-black frame"
        );
    }

    #[test]
    fn the_engine_checks_shader_source_and_counts_its_uniforms() {
        let good = pm_render::shader_layers::builtins().presets[0].code.clone();
        let input = |code: &str| CompileInput {
            stamp: DocumentStamp {
                project: "p".into(),
                session: 1,
                revision: 1,
            },
            layer_id: "s".into(),
            code: code.into(),
        };
        let compiled = EngineCompiler.compile(&input(&good)).unwrap();
        let (ok, line) = status_line(&compiled);
        assert!(ok, "{line}");
        assert!(line.starts_with("Compiled · "), "{line}");
        let broken = EngineCompiler
            .compile(&input("void main() {\n  gl_FragColor = vec4(1.0)\n}"))
            .unwrap();
        let (ok, line) = status_line(&broken);
        assert!(!ok);
        assert!(!line.is_empty());
    }
}

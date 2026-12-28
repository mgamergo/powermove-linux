// Shared shell styling and built-in chrome for the macOS and Linux controllers.
impl Host {
    pub(crate) fn live_panel_header_plans(&self) -> pm_builtins::HeaderPlans {
        self.runtime
            .as_ref()
            .zip(self.generations.get("panel-header"))
            .map(|(runtime, generation)| runtime.panel_header_plans(*generation))
            .unwrap_or_default()
    }
}
impl Controller {
    fn apply_timeline_publication(
        &mut self,
        runtime: &pm_builtins::Builtins,
        p: &pm_builtins::Publication,
        cx: &mut Context<Self>,
    ) {
        if p.panel == "timeline" && runtime.is_panel_generation("timeline", p.generation) {
            let meta = timeline_style_metadata(&p.surface);
            let styles = pm_panel_timeline::render::read_clip_styles(&meta["clipStyles"]);
            let timecode = pm_panel_timeline::render::TimecodeStyle::read(&meta["timecodeStyle"]);
            let scope = meta["document"]
                .as_str()
                .and_then(|s| s.parse::<u64>().ok())
                .map(|doc| (doc, meta["composition"].as_str().map(str::to_owned)));
            if *self.builtins.clip_styles != styles || self.builtins.timeline_style_scope != scope {
                self.builtins.clip_styles = Arc::new(styles);
                self.builtins.timeline_style_scope = scope;
                if let Some(timeline) = &self.builtins.timeline {
                    let styles = self.builtins.clip_styles.clone();
                    let scope = self.builtins.timeline_style_scope.clone();
                    timeline.update(cx, |t, cx| t.set_clip_styles(styles, scope, cx));
                }
            }
            if self.builtins.timecode_style != timecode {
                self.builtins.timecode_style = timecode;
                if let Some(wake) = &self.playback_wake {
                    let _ = wake.try_send(());
                }
            }
        }
    }
    fn status_bar_action(&mut self, input: &Value, window: &mut Window, cx: &mut Context<Self>) {
        match input["kind"].as_str() {
            Some("workspace") => {
                if let Ok(shell) = self.shell_entity() {
                    let at = input["x"]
                        .as_f64()
                        .zip(input["y"].as_f64())
                        .filter(|(x, y)| x.is_finite() && y.is_finite())
                        .and_then(|(x, y)| {
                            self.builtins
                                .views
                                .get("status-bar")
                                .map(|view| view.read(cx).window_point(x as f32, y as f32))
                        })
                        .unwrap_or_else(|| window.mouse_position());
                    shell.read(cx).status_workspace_menu(at);
                }
            }
            Some("offline") => self.show_offline_media(cx),
            Some("command") => {
                if let Some(command) = input["command"].as_str() {
                    self.host.borrow().send_command(command, vec![]);
                }
            }
            _ => {}
        }
    }
    pub(crate) fn status_bar_surface(
        &mut self,
        mut state: Value,
        _bounds: pm_shell::layout::Rect,
        workspace_focus: &FocusHandle,
        mounts: pm_shell::integration::ChromeMounts,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let id = "status-bar";
        let runtime = self.builtins.runtime.clone()?;
        let mount_stamp = json!({
            "leading": state["leadingMount"],
            "trailing": state["trailingMount"],
            "componentState": state["componentState"],
            "slots": state["slots"],
        });
        let forked = runtime.status_bar_is_forked();
        let protected_alert = forked
            .then(|| state["offline"].as_str())
            .flatten()
            .filter(|text| !text.is_empty())
            .map(str::to_owned);
        // Recovery remains native even if a fork removes every authored node.
        // The default fork source suppresses its duplicate alert in this case.
        state["protectedOffline"] = json!(protected_alert.is_some());
        let use_native_style = state["nativeStyleOverride"] == true && !forked;
        runtime.update_status_bar(state);
        // Native style overrides retain their exact look in the stock bar.
        // On Linux the stock bar is drawn directly by the shell so its glyph
        // chevron, hover state and panel-inset alignment stay native GPUI; a
        // forked status-bar extension still draws its own surface.
        if use_native_style || (cfg!(target_os = "linux") && !forked) {
            return None;
        }
        let generation = *self.builtins.generations.get(id)?;
        if !self.builtins.ready.contains(id) || !runtime.status_bar_healthy(generation) {
            return None;
        }
        let tokens = self.host.borrow().tokens.clone();
        let controls = self.builtins.controls.clone();
        // The shell has already resolved and attached these slot views while
        // collecting the native fallback zones. Their authored placeholders
        // retain the same live entities (and interaction state).
        #[cfg(target_os = "macos")]
        let mut mounts = mounts;
        #[cfg(target_os = "macos")]
        for slot in ["statusBar.left", "statusBar.center", "statusBar.right"] {
            let views: Vec<_> = self
                .builtins
                .slots
                .iter()
                .filter(|(key, _)| {
                    key.split_once(pm_builtins::SLOT_PREFIX)
                        .is_some_and(|(_, name)| name == slot)
                })
                .map(|(_, view)| view.clone())
                .collect();
            if !views.is_empty() {
                let gap = tokens.metrics.gap;
                mounts.insert(
                    slot.into(),
                    Rc::new(move || {
                        div()
                            .flex()
                            .items_center()
                            .gap(px(gap))
                            .min_w(px(0.))
                            .overflow_hidden()
                            .children(
                                views
                                    .iter()
                                    .cloned()
                                    .map(|view| div().min_w(px(0.)).overflow_hidden().child(view)),
                            )
                            .into_any_element()
                    }),
                );
            }
        }
        if let Some(publication) = self.builtins.pending.remove(id)
            && publication.generation == generation
        {
            let natives = self.builtins.natives.clone();
            let view = cx.new(|cx| {
                SurfaceView::new_with_controls(
                    runtime.clone(),
                    publication,
                    tokens.clone(),
                    controls.clone(),
                    natives,
                    window,
                    cx,
                )
            });
            self.builtins.views.insert(id.into(), view);
        }
        let view = self.builtins.views.get(id)?.clone();
        let publication = &view.read(cx).publication;
        if publication.generation != generation
            || !publication.surface.nodes().values().any(|node| {
                !node.text.is_empty()
                    || node
                        .props
                        .get("attr")
                        .and_then(|attr| attr.get("symbol"))
                        .is_some()
                    || node
                        .props
                        .get("id")
                        .and_then(Value::as_str)
                        .is_some_and(|id| mounts.contains_key(id))
                    || matches!(
                        node.r#type.as_str(),
                        "img" | "path" | "canvas" | "frame" | "button"
                    )
            })
        {
            return None;
        }
        view.update(cx, |v, cx| {
            v.attach(window, cx);
            v.bind_chrome_focus("status-workspace", workspace_focus.clone());
            v.set_chrome_mounts(mounts, mount_stamp, cx);
            if *v.tokens() != tokens || v.controls() != &controls {
                v.retheme_with_controls(tokens, controls, cx);
            }
        });
        if let Some(alert) = protected_alert {
            let tokens = self.host.borrow().tokens.clone();
            return Some(
                div()
                    .size_full()
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .h_full()
                            .overflow_hidden()
                            .child(view),
                    )
                    .child(
                        div()
                            .id("protected-status-recovery")
                            .accessibility_id("shell.status.recovery")
                            .role(Role::Button)
                            .aria_label(alert.clone())
                            .tab_index(0)
                            .flex_none()
                            .h(px(tokens.metrics.hit))
                            .px(px(tokens.metrics.gap))
                            .flex()
                            .items_center()
                            .rounded(px(tokens.metrics.control_radius))
                            .text_size(px(tokens.typography.minimum))
                            .text_color(rgb(tokens.colors.danger))
                            .hover_style(|s| s.bg(rgb(tokens.colors.hover)))
                            .on_click(cx.listener(|this, _, _, cx| this.show_offline_media(cx)))
                            .child(alert),
                    )
                    .into_any_element(),
            );
        }
        Some(view.into_any_element())
    }

    /// Workspace edits are not project/selection/time subscription changes.
    /// Refresh the mounted JS projection explicitly and retheme the existing
    /// native slots; neither operation should require replacing the panel.
    pub(crate) fn refresh_live_timeline_chrome(&mut self, cx: &mut Context<Self>) {
        let tokens = self.timeline_panel_tokens();
        if let Some(timeline) = &self.builtins.timeline {
            timeline.update(cx, |t, cx| t.set_tokens(tokens.clone(), cx));
            if let Some(runtime) = &self.builtins.runtime {
                runtime.update_timeline_outline(timeline.read(cx).model(), true);
            }
        }
        let controls = Self::apply_timeline_chrome_to_controls(
            &self.builtins.controls,
            &self.builtins.timeline_chrome,
        );
        if let Some(view) = self.builtins.views.get("timeline") {
            view.update(cx, |v, cx| {
                if *v.tokens() != tokens || *v.controls() != controls {
                    v.retheme_with_controls(tokens, controls, cx);
                }
            });
        }
        if let Some(wake) = &self.playback_wake {
            let _ = wake.try_send(());
        }
    }

    fn timeline_panel_tokens(&self) -> pm_design::Tokens {
        let mut t = self.host.borrow().tokens.panel("timeline");
        if let Some(p) = &self.published {
            // The stored workspace with the extensions' `timeline.chrome`
            // over it: one decode for both.
            let workspace = self
                .builtins
                .runtime
                .as_ref()
                .map(|rt| rt.timeline_published(p.clone()).workspace.clone())
                .unwrap_or_else(|| p.workspace.clone());
            t = timeline_chrome(t, &workspace);
        }
        {
            let tl = &self.builtins.timeline_chrome;
            if let Some(rh) = tl.row_height {
                t.metrics.track_row = rh.clamp(16.0, 120.0) as f32;
            }
            // Detailed track headers are two lines: their rows have the room.
            if tl.track_headers.as_deref() == Some("detailed") {
                t.metrics.track_row = t.metrics.track_row.max(48.);
            }
            if let Some(cr) = tl.clip_radius {
                t.metrics.clip_radius = cr.clamp(0.0, 24.0) as f32;
            }
            if tl.show_headers == Some(false) {
                t.metrics.layer_column = 0.0;
            } else if let Some(gw) = tl.gutter_width {
                t.metrics.layer_column = gw.clamp(0.0, 640.0) as f32;
            }
            if let Some(ru) = tl.ruler_height {
                t.metrics.ruler = ru.clamp(16.0, 64.0) as f32;
            }
            if let Some(kf) = tl.keyframe_size {
                t.metrics.keyframe = kf.clamp(4.0, 24.0) as f32;
            }
        }
        if self.published.as_ref().is_some_and(|p| {
            self.builtins
                .timeline_style_scope
                .as_ref()
                .is_some_and(|(doc, _)| *doc == p.snapshot.doc_id)
        }) && let Some(size) = self.builtins.timecode_style.size
        {
            t.typography.timecode = size;
            t.metrics.ruler = t
                .metrics
                .ruler
                .max((size * t.typography.dense_leading).ceil());
        }
        t
    }

    fn shell_entity(&self) -> Result<Entity<pm_shell::view::Editor>, String> {
        self.shell
            .as_ref()
            .and_then(|s| s.upgrade())
            .ok_or_else(|| "Shell editor is unavailable".to_owned())
    }

    fn apply_timeline_chrome_to_controls(
        base: &pm_design::ControlStyleRegistry,
        tl: &pm_shell::control_plane::TimelineChromeOverride,
    ) -> pm_design::ControlStyleRegistry {
        let mut out = base.clone();
        let hide = |reg: &mut pm_design::ControlStyleRegistry, target: &str| {
            reg.controls.entry(target.to_owned()).or_default().hidden = Some(true);
        };
        if tl.show_transport == Some(false) {
            hide(&mut out, "timeline:play");
        }
        if tl.show_timecode == Some(false) {
            hide(&mut out, "timeline:time");
        }
        if tl.show_graph_toggle == Some(false) {
            hide(&mut out, "timeline:graph");
            hide(&mut out, "timeline:graph-options");
        }
        if tl.show_mode_switch == Some(false) {
            hide(&mut out, "timeline:mode");
        }
        if tl.show_comp_tabs == Some(false) {
            hide(&mut out, "timeline:tabs");
        }
        if tl.show_empty_prompt == Some(false) {
            hide(&mut out, "timeline:empty");
        }
        let hide_header_col =
            tl.show_headers == Some(false) || tl.gutter_width.is_some_and(|w| w <= 0.5);
        if hide_header_col || (tl.show_transport == Some(false) && tl.show_timecode == Some(false))
        {
            hide(&mut out, "timeline:head");
            hide(&mut out, "timeline:time");
            hide(&mut out, "timeline:play");
        }
        if hide_header_col {
            hide(&mut out, "timeline:graph");
            hide(&mut out, "timeline:graph-options");
            hide(&mut out, "timeline:outline");
            hide(&mut out, "timeline:tracks");
            hide(&mut out, "timeline:column-headers");
        }
        out
    }

    pub(crate) fn sync_surface_control_styles(
        &mut self,
        tokens: &pm_design::Tokens,
        controls: &pm_design::ControlStyleRegistry,
        cx: &mut App,
    ) {
        self.builtins.controls = controls.clone();
        let tl = self.builtins.timeline_chrome.clone();
        let show_footer = tl.show_footer.unwrap_or(true);
        let show_zoom = tl.show_zoom_slider.unwrap_or(true);
        let timeline_tokens = self.timeline_panel_tokens();
        let timeline_controls = Self::apply_timeline_chrome_to_controls(controls, &tl);
        let band = column_header_band(&tl.to_camel_json());
        if let Some(timeline) = &self.builtins.timeline {
            timeline.update(cx, |ts, cx| {
                ts.header_band = band;
                ts.set_tokens(timeline_tokens.clone(), cx);
                ts.set_control_styles(timeline_controls.clone(), cx);
                ts.set_footer_visibility(show_footer, show_zoom, cx);
            });
        }
        if let Some(wake) = &self.playback_wake {
            let _ = wake.try_send(());
        }
        for (id, view) in &self.builtins.views {
            let (view_tokens, view_controls) = if id == "timeline" {
                (timeline_tokens.clone(), &timeline_controls)
            } else {
                (tokens.panel(id), controls)
            };
            let hidden = self.builtins.hidden_panel_headers.contains(id);
            #[cfg(target_os = "macos")]
            let hidden =
                hidden || pm_shell::view::panel_header_hidden(&self.extensions.v4_header_mods, id);
            view.update(cx, |v, cx| {
                if *v.tokens() != view_tokens || v.controls() != view_controls {
                    v.retheme_with_controls(view_tokens, view_controls.clone(), cx);
                }
                v.set_header_hidden_deferred(hidden, cx);
            });
        }
        #[cfg(target_os = "macos")]
        for view in self.builtins.slots.values() {
            view.update(cx, |v, cx| {
                if v.tokens() != tokens || v.controls() != controls {
                    v.retheme_with_controls(tokens.clone(), controls.clone(), cx);
                }
            });
        }
    }

    pub(crate) fn sync_hydrated_shell(
        &mut self,
        next_tokens: pm_design::Tokens,
        next_controls: pm_design::ControlStyleRegistry,
        next_timeline_chrome: pm_shell::control_plane::TimelineChromeOverride,
        next_interface_mods: Value,
        next_hidden_panel_headers: std::collections::BTreeSet<String>,
        cx: &mut Context<Self>,
    ) {
        // The timeline's columns and their headers show from this window
        // (the panel reads the rest of its chrome from these tokens).
        if let Some(runtime) = &self.builtins.runtime {
            let mut window = serde_json::Map::new();
            if let Some(columns) = &next_timeline_chrome.effective_columns() {
                window.insert("columns".into(), json!(columns));
                window.insert(
                    "showColumnHeaders".into(),
                    json!(next_timeline_chrome.show_column_headers.unwrap_or(false)),
                );
            }
            if let Some(grid) = &next_timeline_chrome.beat_grid {
                window.insert("beatGrid".into(), json!(grid));
            }
            if next_timeline_chrome.linked_audio == Some(true) {
                window.insert("linkedAudio".into(), json!(true));
            }
            if next_timeline_chrome.ruler_timecode == Some(true) {
                window.insert("rulerTimecode".into(), json!(true));
            }
            if let Some(style) = &next_timeline_chrome.track_headers {
                window.insert("trackHeaders".into(), json!(style));
            }
            runtime.set_window_timeline_chrome(&Value::Object(window));
        }
        self.builtins.timeline_chrome = next_timeline_chrome;
        self.builtins.interface_mods = next_interface_mods;
        self.builtins.hidden_panel_headers = next_hidden_panel_headers;
        self.host.borrow_mut().tokens = next_tokens.clone();
        #[cfg(target_os = "macos")]
        self.sync_extension_control_styles(&next_controls);
        self.sync_surface_control_styles(&next_tokens, &next_controls, cx);
        #[cfg(target_os = "macos")]
        self.sync_extension_custom_css();
        self.update_builtins(cx);
        cx.notify();
    }

    pub(crate) fn sync_shell_after_control_plane(
        &mut self,
        shell: &Entity<pm_shell::view::Editor>,
        cx: &mut Context<Self>,
    ) {
        let (
            next_tokens,
            next_controls,
            next_timeline_chrome,
            next_interface_mods,
            next_hidden_panel_headers,
        ) = shell.read_with(cx, |editor, _| {
            (
                editor.tokens.clone(),
                editor.controls.clone(),
                editor.chrome.timeline.clone(),
                editor.interface_mods_fact(),
                editor.hidden_panel_headers(),
            )
        });
        let desired_timeline = if next_timeline_chrome.is_empty() {
            Value::Null
        } else {
            next_timeline_chrome.to_camel_json()
        };
        if self.session.is_some() {
            let _ = crate::panel_bridge::write_kernel_timeline_chrome(self, &desired_timeline, cx);
        }
        self.sync_hydrated_shell(
            next_tokens,
            next_controls,
            next_timeline_chrome,
            next_interface_mods,
            next_hidden_panel_headers,
            cx,
        );
    }
}

/// Read the timeline root's appearance description from its published surface.
pub(crate) fn timeline_style_metadata(surface: &pm_surface::Surface) -> &Value {
    surface
        .nodes()
        .values()
        .find(|n| n.props.get("id").and_then(Value::as_str) == Some("timeline"))
        .and_then(|n| n.props.get("metadata"))
        .unwrap_or(&Value::Null)
}

/// v1's timeline `gutterWidth` default (`api-helpers.ts`).
const V1_DEFAULT_GUTTER: f64 = 224.;

/// The timeline chrome (`workspace.chrome.timeline`, which v1–3 extensions
/// set through `workspace.mutate`, with v4 `timeline.chrome` contributions
/// shown over it by `Builtins::timeline_published`) as the timeline's
/// metrics, within v1's ranges: row height, layer column (gutter) width,
/// ruler height and keyframe size.
pub fn timeline_chrome(mut t: pm_design::Tokens, workspace: &pm_model::Value) -> pm_design::Tokens {
    let chrome = workspace
        .get("chrome")
        .and_then(|c| c.get("timeline"))
        .map(|c| pm_model::json::to_serde(c).unwrap_or(Value::Null))
        .unwrap_or(Value::Null);
    // Main rounds the three lengths and keeps fractional key and corner sizes.
    let field = |key: &str, low: f64, high: f64, round: bool| {
        chrome[key]
            .as_f64()
            .filter(|v| v.is_finite())
            .map(|v| if round { v.round() } else { v }.clamp(low, high))
    };
    let m = &mut t.metrics;
    for (target, value) in [
        (&mut m.track_row, field("rowHeight", 22., 48., true)),
        // v1 wrote its default (224) into every workspace; only another value
        // is a person's choice. `showHeaders: false` or `gutterWidth: 0` hides
        // the track/layer header column completely (0 px).
        (
            &mut m.layer_column,
            if chrome["showHeaders"] == Value::Bool(false)
                || chrome["showTrackHeaders"] == Value::Bool(false)
            {
                Some(0.)
            } else {
                field("gutterWidth", 0., 640., true).filter(|w| *w != V1_DEFAULT_GUTTER)
            },
        ),
        (&mut m.ruler, field("rulerHeight", 20., 42., true)),
        (&mut m.keyframe, field("keyframeSize", 4., 12., false)),
        // Main draws clip bars with at most a 5-point corner.
        (
            &mut m.clip_radius,
            field("clipRadius", 0., 12., false).map(|r| r.min(5.)),
        ),
    ] {
        if let Some(value) = value {
            *target = value as f32;
        }
    }
    // Clip bars take their fill from the label swatch of their layer kind;
    // `clipColors` recolours a kind's swatch in the timeline's own tokens.
    if chrome["clipColorMode"] != "label"
        && let Some(map) = chrome["clipColors"].as_object()
    {
        for (kind, colour) in map {
            let Some(rgb) = colour
                .as_str()
                .and_then(pm_shell::control_plane::parse_hex_colour)
            else {
                continue;
            };
            let l = &mut t.colors.labels;
            let swatch = match pm_panel_timeline::render::Label::for_kind(kind).name() {
                "blue" => &mut l.blue,
                "violet" => &mut l.violet,
                "orange" => &mut l.orange,
                "red" => &mut l.red,
                "yellow" => &mut l.yellow,
                "green" => &mut l.green,
                "teal" => &mut l.teal,
                _ => &mut l.gray,
            };
            *swatch = rgb;
        }
    }
    if let Some(size) = field("timecodeSize", 9., 48., false) {
        t.typography.timecode = size as f32;
        t.metrics.ruler = t
            .metrics
            .ruler
            .max((t.typography.timecode * t.typography.dense_leading).ceil());
    }
    // A reversed surface order swaps the track and gutter fills (T1).
    let reversed = workspace
        .get("chrome")
        .and_then(|c| c.get("timelineSurfaceOrder"))
        .and_then(|o| {
            pm_model::json::to_canonical_string(o)
                .parse::<String>()
                .ok()
        })
        .is_some_and(|o| o == "\"reversed\"");
    if reversed {
        std::mem::swap(&mut t.colors.panel, &mut t.colors.panel_secondary);
    }
    // Column headers share the ruler's band (the outline's 20-point strip):
    // the ruler grows by that so the rows stay level with their names.
    t.metrics.ruler += column_header_band(&chrome);
    t
}

/// The column headers' band in the timeline's ruler: 20 points while they
/// show over a chosen set of columns, else none.
pub fn column_header_band(chrome: &Value) -> f32 {
    if chrome["showColumnHeaders"] == Value::Bool(true) && chrome["columns"].is_array() {
        COLUMN_HEADER_BAND
    } else {
        0.
    }
}
/// The outline's column-header strip (`ColumnHeaderStrip`, 20 points).
pub const COLUMN_HEADER_BAND: f32 = 20.;

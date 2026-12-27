//! Linux GPUI presentation of the Settings window and semantic form tree.
//!
//! Reads the same `metadata.settingsLayout` annotations and `pm-surface` kit
//! components that macOS `settings_window/form.rs` consumes, laying them out
//! with `pm_design::Tokens` and `pm_shell` controls/icons.

use crate::session::Controller;
use crate::v4_view::SurfaceView;
use gpui::{prelude::*, *};
use pm_builtins::Builtins;
use pm_design::{Elevation, Scheme, Tokens};
use pm_shell::icons::{self, Glyph};
use pm_shell::native_control::{ControlSpec, Kind, NativeControl};
use pm_shell::symbol::{self, Weight};
use pm_surface::{Id, Node, Surface, kit::Component};
use serde_json::{Value, json};
use std::{cell::RefCell, collections::HashMap, sync::Arc};

// ---------------------------------------------------------------------------
// Bundled SVG icon rasterization (cached RenderImages via pm_shell::icons)
// ---------------------------------------------------------------------------

macro_rules! pierre {
    ($name:literal) => {
        include_str!(concat!("../../../shell/icons/pierre/Icon", $name, ".svg"))
    };
}
macro_rules! drawn {
    ($name:literal) => {
        include_str!(concat!("../../../shell/icons/powermove/", $name, ".svg"))
    };
}

const OPENAI_SVG: &str = include_str!("../../assets/settings-agent-icons/openai-blossom.svg");
const CLAUDE_SVG: &str = include_str!("../../assets/settings-agent-icons/claude-ai-icon.svg");
const OPENCODE_SVG: &str = include_str!("../../assets/settings-agent-icons/opencode.svg");
const APP_ICON_DARK_SVG: &str = include_str!("../../../shell/assets/brand/app-icon-dark.svg");
const APP_ICON_LIGHT_SVG: &str = include_str!("../../../shell/assets/brand/app-icon-light.svg");

fn glyph_of(svg: &'static str) -> Glyph {
    Glyph {
        svg,
        turns: 0,
        mirror: false,
        size: 1.,
        color: None,
        full_color: false,
    }
}

fn section_glyph(id: &str) -> Option<Glyph> {
    Some(match id {
        "general" => glyph_of(pierre!("GearFill")),
        "project" => glyph_of(drawn!("film")),
        "media" => glyph_of(drawn!("photo")),
        "shortcuts" => glyph_of(drawn!("keyboard")),
        "transcription" => glyph_of(pierre!("Microphone")),
        "storage" => glyph_of(drawn!("drive")),
        "providers" => glyph_of(pierre!("KeyFill")),
        "agents" => glyph_of(pierre!("Sparkles")),
        "extensions" => glyph_of(drawn!("blocks")),
        "privacy" => glyph_of(pierre!("ShieldFill")),
        "about" => glyph_of(pierre!("InfoFill")),
        "account" => glyph_of(drawn!("account")),
        "terminal" => glyph_of(drawn!("prompt")),
        "window" => glyph_of(drawn!("window")),
        "effects" => glyph_of(drawn!("wand")),
        "appearance" => glyph_of(drawn!("diamond-half")),
        "layers" => glyph_of(drawn!("rect-stack")),
        "tools" => glyph_of(drawn!("pen")),
        "forks" => glyph_of(drawn!("path")),
        "mods" => glyph_of(drawn!("sliders")),
        _ => return None,
    })
}

fn kind_tile_id(symbol_name: &str) -> &'static str {
    match symbol_name {
        "rectangle.split.2x1" => "window",
        "wand.and.stars" => "effects",
        "paintpalette" => "appearance",
        "square.3.layers.3d" => "layers",
        "film" => "media",
        "hammer" => "tools",
        "arrow.triangle.branch" => "forks",
        "slider.horizontal.3" => "mods",
        _ => "extensions",
    }
}

type GlyphCache = RefCell<HashMap<(String, u32, u32), Option<Arc<RenderImage>>>>;

fn rasterize_glyph(
    key: &str,
    glyph: Glyph,
    points: f32,
    color: u32,
    scale: f32,
) -> Option<Arc<RenderImage>> {
    thread_local! {
        static CACHE: GlyphCache = RefCell::default();
    }
    let side = (points * scale).ceil().max(1.) as u32;
    let tint = if glyph.full_color {
        0
    } else {
        glyph.color.unwrap_or(color)
    };
    let cache_key = (key.to_owned(), side, tint);
    CACHE.with(|cache| {
        if let Some(hit) = cache.borrow().get(&cache_key) {
            return hit.clone();
        }
        let rendered = icons::tinted_bgra(glyph, side, tint, 0.).and_then(|pixels| {
            let buffer = image::RgbaImage::from_raw(side, side, pixels)?;
            Some(Arc::new(RenderImage::new([image::Frame::new(buffer)])))
        });
        cache.borrow_mut().insert(cache_key, rendered.clone());
        rendered
    })
}

fn glyph_element(
    key: &str,
    glyph: Glyph,
    points: f32,
    color: u32,
    window: &Window,
) -> AnyElement {
    match rasterize_glyph(key, glyph, points, color, window.scale_factor()) {
        Some(image) => img(ImageSource::Render(image))
            .flex_none()
            .size(px(points))
            .into_any_element(),
        None => div().flex_none().size(px(points)).into_any_element(),
    }
}

fn section_tile(id: &str, size: f32, t: &Tokens, window: &Window) -> AnyElement {
    let glyph_size = (size * 0.65).round();
    let radius = t.settings.tile_radius;
    let bg = if t.scheme == Scheme::Dark {
        t.colors.raised
    } else {
        t.colors.fill_strong
    };
    let ink = t.colors.text;
    let inner = section_glyph(id)
        .map(|g| glyph_element(id, g, glyph_size, ink, window))
        .unwrap_or_else(|| symbol::symbol("gearshape", glyph_size, Weight::Regular, ink, window));
    div()
        .flex_none()
        .size(px(size))
        .rounded(px(radius))
        .bg(rgb(bg))
        .border_1()
        .border_color(rgb(t.colors.hairline))
        .flex()
        .items_center()
        .justify_center()
        .child(inner)
        .into_any_element()
}

fn agent_app_tile(app_id: &str, t: &Tokens, window: &Window) -> AnyElement {
    let side = t.metrics.control;
    let radius = t.radius.sm;
    let (key, glyph, bg, ink) = match app_id {
        "claude-code" | "claude-desktop" => (
            "agent.claude",
            Glyph {
                color: Some(t.colors.white),
                size: 0.78,
                ..glyph_of(CLAUDE_SVG)
            },
            t.colors.brand_claude,
            t.colors.white,
        ),
        "codex" => (
            "agent.openai",
            Glyph {
                color: Some(t.colors.black),
                size: 1.05,
                ..glyph_of(OPENAI_SVG)
            },
            t.colors.white,
            t.colors.black,
        ),
        "opencode" => (
            "agent.opencode",
            Glyph {
                color: Some(t.colors.text),
                size: 0.78,
                ..glyph_of(OPENCODE_SVG)
            },
            t.colors.raised,
            t.colors.text,
        ),
        "gemini-cli" => (
            "agent.gemini",
            glyph_of(pierre!("Sparkles")),
            t.colors.raised,
            t.colors.text,
        ),
        "cursor" | "vscode" | "windsurf" | "lm-studio" => (
            "agent.window",
            glyph_of(drawn!("window")),
            t.colors.raised,
            t.colors.text,
        ),
        _ => (
            "agent.other",
            glyph_of(drawn!("blocks")),
            t.colors.raised,
            t.colors.text,
        ),
    };
    let icon_side = (side * 0.68).round();
    div()
        .flex_none()
        .size(px(side))
        .rounded(px(radius))
        .bg(rgb(bg))
        .border_1()
        .border_color(rgb(t.colors.hairline))
        .flex()
        .items_center()
        .justify_center()
        .child(glyph_element(key, glyph, icon_side, ink, window))
        .into_any_element()
}

fn provider_heading_icon(title: &str, t: &Tokens, window: &Window) -> Option<AnyElement> {
    let lower = title.to_ascii_lowercase();
    let size = t.metrics.symbol_panel;
    if lower.contains("openai") || lower.contains("codex") || lower.contains("chatgpt") {
        let g = Glyph {
            size: 1.4,
            ..glyph_of(OPENAI_SVG)
        };
        Some(glyph_element("prov.openai", g, size, t.colors.text, window))
    } else if lower.contains("anthropic") || lower.contains("claude") {
        let g = Glyph {
            color: Some(t.colors.brand_claude),
            size: 0.95,
            ..glyph_of(CLAUDE_SVG)
        };
        Some(glyph_element("prov.claude", g, size, t.colors.brand_claude, window))
    } else if lower.contains("aerolite") {
        let g = Glyph {
            full_color: true,
            size: 1.0,
            ..glyph_of(drawn!("powermove"))
        };
        Some(glyph_element("prov.powermove", g, size, t.colors.text, window))
    } else {
        None
    }
}

fn app_brand_icon(size: f32, t: &Tokens, window: &Window) -> AnyElement {
    let (key, svg) = if t.scheme == Scheme::Dark {
        ("brand.dark", APP_ICON_DARK_SVG)
    } else {
        ("brand.light", APP_ICON_LIGHT_SVG)
    };
    let g = Glyph {
        full_color: true,
        size: 1.12,
        ..glyph_of(svg)
    };
    glyph_element(key, g, size, t.colors.text, window)
}

// ---------------------------------------------------------------------------
// Sidebar grouping (mirrors crates/shell/src/settings_window.rs)
// ---------------------------------------------------------------------------

fn sidebar_group_of(id: &str) -> Option<&'static str> {
    match id {
        "providers" | "agents" | "transcription" => Some("Agents & Providers"),
        "extensions" | "privacy" | "about" => Some("Powermove"),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// SettingsSheet: persistent Settings window chrome with search & sidebar
// ---------------------------------------------------------------------------

pub(crate) struct SettingsSheet {
    view: Entity<SurfaceView>,
    sidebar: Value,
    runtime: Arc<Builtins>,
    tokens: Tokens,
    controller: WeakEntity<Controller>,
    application: bool,
    sheet_focus: FocusHandle,
    page_focus: FocusHandle,
    search: Entity<NativeControl>,
    _search_sub: Subscription,
    sidebar_scroll: ScrollHandle,
}

impl SettingsSheet {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        view: Entity<SurfaceView>,
        sidebar: Value,
        runtime: Arc<Builtins>,
        tokens: Tokens,
        controller: WeakEntity<Controller>,
        application: bool,
        sheet_focus: FocusHandle,
        page_focus: FocusHandle,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let initial_query = sidebar["query"].as_str().unwrap_or_default().to_owned();
        let search = cx.new(|cx| {
            let control = NativeControl::new(
                ControlSpec {
                    kind: Kind::Search,
                    label: "Search",
                    identifier: "settings-sidebar-search",
                    value: &json!(initial_query),
                    options: Vec::new(),
                    disabled: false,
                    default: false,
                    destructive: false,
                    inline: false,
                    quiet: false,
                    pull: false,
                    tint: None,
                    symbol: None,
                    glass: false,
                    well: false,
                },
                &tokens,
                window,
                cx,
            );
            control.placeholder("Search");
            control
        });
        let _search_sub = cx.subscribe(&search, |this, _, value, cx| {
            if let Some(key) = value.get("key").and_then(Value::as_str) {
                if key.eq_ignore_ascii_case("escape") {
                    this.act(json!({ "escape": true }), cx);
                }
                return;
            }
            if let Some(query) = value.as_str() {
                this.act(json!({ "search": query }), cx);
            }
        });
        Self {
            view,
            sidebar,
            runtime,
            tokens,
            controller,
            application,
            sheet_focus,
            page_focus,
            search,
            _search_sub,
            sidebar_scroll: ScrollHandle::new(),
        }
    }

    pub(crate) fn update_state(
        &mut self,
        view: Entity<SurfaceView>,
        sidebar: Value,
        runtime: Arc<Builtins>,
        tokens: Tokens,
        application: bool,
        cx: &mut Context<Self>,
    ) {
        self.view = view;
        self.runtime = runtime;
        self.application = application;
        if let Some(query) = sidebar["query"].as_str()
            && self.sidebar["query"].as_str() != Some(query)
        {
            let q = query.to_owned();
            self.search.update(cx, |s, cx| {
                s.update(&json!(q), &[], false, cx);
            });
        }
        self.sidebar = sidebar;
        self.tokens = tokens;
        cx.notify();
    }

    fn act(&self, intent: Value, cx: &mut Context<Self>) {
        let runtime = self.runtime.clone();
        let controller = self.controller.clone();
        let application = self.application;
        let is_select = intent.get("select").is_some();
        let view = self.view.clone();
        if is_select {
            view.update(cx, |v, _| v.settings_reset_scroll());
        }
        if let Ok(ticket) = runtime.panel_act("settings", &intent) {
            let done = cx.background_spawn(async move {
                let _ = pollster::block_on(ticket);
            });
            cx.spawn(async move |_, cx| {
                done.await;
                let _ = controller.update(cx, |ctrl, cx| {
                    if application {
                        ctrl.drain_application_builtins(&runtime, cx);
                    } else {
                        ctrl.drain_builtins(cx);
                    }
                    cx.notify();
                });
            })
            .detach();
        }
    }

    fn render_sidebar(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let t = &self.tokens;
        let active = self.sidebar["active"].as_str();
        let account_name = self.sidebar["accountName"].as_str().map(str::to_owned);
        let account_email = self.sidebar["accountEmail"].as_str().map(str::to_owned);
        let sections: Vec<(String, String, bool)> = self.sidebar["sections"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| {
                Some((
                    s["id"].as_str()?.to_owned(),
                    s["title"].as_str()?.to_owned(),
                    s["dim"].as_bool().unwrap_or(false),
                ))
            })
            .collect();

        let mut items: Vec<AnyElement> = Vec::new();
        let mut current_group: Option<&'static str> = None;

        for (index, (id, title, dim)) in sections.into_iter().enumerate() {
            if index > 0 && current_group.is_none() && id != "account" {
                let prev_is_account = self.sidebar["sections"]
                    .as_array()
                    .and_then(|arr| arr.get(index - 1))
                    .and_then(|s| s["id"].as_str())
                    == Some("account");
                if prev_is_account {
                    items.push(div().flex_none().h(px(t.space.sm)).into_any_element());
                }
            }
            if id != "account" {
                let next_group = sidebar_group_of(&id);
                if let Some(group_name) = next_group
                    && next_group != current_group
                {
                    items.push(
                        div()
                            .flex_none()
                            .pt(px(t.space.lg))
                            .pb(px(t.space.xs))
                            .px(px(t.space.md))
                            .text_size(px(t.typography.minimum))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(t.colors.muted))
                            .child(group_name)
                            .into_any_element(),
                    );
                }
                current_group = next_group;
            }

            let searching = !self.sidebar["query"]
                .as_str()
                .unwrap_or_default()
                .trim()
                .is_empty();
            let selected = !searching && active == Some(id.as_str());
            let click_id = id.clone();
            let debug_id = id.clone();
            let hover_bg = t.colors.hover;
            let selected_bg = t.colors.selected_fill;
            let is_account = id == "account" && account_name.is_some();

            let icon = if is_account {
                let initial = account_name
                    .as_deref()
                    .and_then(|n| n.chars().next())
                    .map(|c| c.to_uppercase().to_string())
                    .unwrap_or_else(|| "A".into());
                div()
                    .flex_none()
                    .size(px(t.settings.avatar))
                    .rounded_full()
                    .bg(rgb(t.colors.raised))
                    .border_1()
                    .border_color(rgb(t.colors.separator))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(t.typography.body))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(t.colors.text))
                    .child(initial)
                    .into_any_element()
            } else {
                section_tile(&id, t.settings.sidebar_tile, t, window)
            };

            let label_col = if is_account {
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_size(px(t.typography.body))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(t.colors.text))
                            .truncate()
                            .child(account_name.clone().unwrap_or(title)),
                    )
                    .when_some(account_email.clone(), |d, email| {
                        d.child(
                            div()
                                .text_size(px(t.typography.minimum))
                                .text_color(rgb(t.colors.muted))
                                .truncate()
                                .child(email),
                        )
                    })
                    .into_any_element()
            } else {
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .text_size(px(t.text_size.base))
                    .font_weight(if selected {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(rgb(if selected {
                        t.colors.text
                    } else if dim {
                        t.colors.faint
                    } else {
                        t.colors.secondary
                    }))
                    .truncate()
                    .child(title)
                    .into_any_element()
            };

            let row_h = if is_account {
                t.settings.account_row
            } else {
                t.settings.sidebar_row
            };

            items.push(
                div()
                    .id(SharedString::from(format!("settings-nav-{id}")))
                    .debug_selector(move || debug_id.clone())
                    .role(Role::Tab)
                    .aria_selected(selected)
                    .flex_none()
                    .w_full()
                    .h(px(row_h))
                    .px(px(t.space.md))
                    .rounded(px(t.settings.selection_radius()))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(t.space.md))
                    .when(selected, |row| row.bg(rgb(selected_bg)))
                    .when(!selected, |row| {
                        row.hover_style(move |style| style.bg(rgb(hover_bg)))
                    })
                    .when(dim && !selected, |row| row.opacity(0.55))
                    .cursor_pointer()
                    .focusable()
                    .tab_stop(true)
                    .child(icon)
                    .child(label_col)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.act(json!({ "select": click_id }), cx);
                    }))
                    .into_any_element(),
            );
        }

        div()
            .w(px(t.settings.sidebar))
            .flex_none()
            .h_full()
            .bg(rgb(t.colors.window))
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(
                div()
                    .flex_none()
                    .px(px(t.space.lg))
                    .pt(px(t.space.lg))
                    .pb(px(t.space.md))
                    .child(div().w_full().child(self.search.clone())),
            )
            .child(
                div()
                    .id("settings-sections")
                    .debug_selector(|| "settings-sections".into())
                    .role(Role::TabList)
                    .flex_1()
                    .min_h(px(0.))
                    .overflow_y_scroll()
                    .track_scroll(&self.sidebar_scroll)
                    .px(px(t.settings.sidebar_inset))
                    .pb(px(t.space.lg))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap(px(t.metrics.list_gap))
                            .children(items),
                    ),
            )
            .into_any_element()
    }
}

impl Render for SettingsSheet {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = &self.tokens;
        let active_id = self.sidebar["active"]
            .as_str()
            .unwrap_or("general")
            .to_owned();
        let query = self.sidebar["query"].as_str().unwrap_or_default().trim();
        let title = if !query.is_empty() {
            "Search Results".to_owned()
        } else {
            self.sidebar["sections"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|section| section["id"] == self.sidebar["active"])
                .and_then(|section| section["title"].as_str())
                .unwrap_or("Settings")
                .to_owned()
        };
        let controller = self.controller.clone();
        let hover_bg = t.colors.hover;
        let detail_inset = t.space.xs;
        let detail_radius = t.radius.nested(t.radius.xl, detail_inset);
        let max_w = t.metrics.welcome_width;
        let max_h = t.metrics.welcome_height + t.space.section;

        let header = div()
            .flex_none()
            .w_full()
            .h(px(t.metrics.header + t.space.sm))
            .px(px(t.settings.page_inset))
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .border_b_1()
            .border_color(rgb(t.colors.hairline))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(t.space.md))
                    .when(query.is_empty(), |d| {
                        d.child(section_tile(&active_id, t.settings.header_tile, t, window))
                    })
                    .child(
                        div()
                            .text_size(px(t.typography.title))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(t.colors.text))
                            .child(title),
                    ),
            )
            .child(
                div()
                    .id("settings-close")
                    .debug_selector(|| "settings-close".into())
                    .role(Role::Button)
                    .aria_label("Close Settings")
                    .focusable()
                    .tab_stop(true)
                    .size(px(t.metrics.hit))
                    .rounded(px(t.radius.sm))
                    .flex()
                    .items_center()
                    .justify_center()
                    .hover_style(move |style| style.bg(rgb(hover_bg)))
                    .cursor_pointer()
                    .child(symbol::symbol(
                        "xmark",
                        t.metrics.symbol_inline,
                        Weight::Regular,
                        t.colors.secondary,
                        window,
                    ))
                    .on_click(move |_, _, cx| {
                        let _ = controller.update(cx, |v, cx| v.close_settings_sheet(cx));
                    }),
            );

        let detail_pane = div()
            .flex_1()
            .min_w(px(0.))
            .h_full()
            .p(px(detail_inset))
            .child(
                div()
                    .size_full()
                    .rounded(px(detail_radius))
                    .bg(rgb(t.colors.panel))
                    .border_1()
                    .border_color(rgb(t.colors.hairline))
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .child(header)
                    .child(
                        div()
                            .flex_1()
                            .min_h(px(0.))
                            .w_full()
                            .overflow_hidden()
                            .track_focus(&self.page_focus)
                            .child(self.view.clone()),
                    ),
            );

        let window_shell = div()
            .id("settings-window-shell")
            .w_full()
            .max_w(px(max_w))
            .h_full()
            .max_h(px(max_h))
            .rounded(px(t.radius.xl))
            .bg(rgb(t.colors.window))
            .border_1()
            .border_color(rgb(t.colors.separator))
            .shadow(pm_shell::kit::shadows(t, Elevation::Sheet))
            .overflow_hidden()
            .track_focus(&self.sheet_focus)
            .flex()
            .flex_row()
            .font_family(pm_design::TEXT_FONT)
            .text_color(rgb(t.colors.text))
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .child(self.render_sidebar(window, cx))
            .child(detail_pane);

        div()
            .size_full()
            .bg(pm_shell::kit::ink(t.colors.black, 0.56))
            .p(px(t.space.xxl))
            .flex()
            .items_center()
            .justify_center()
            .child(window_shell)
    }
}

// ---------------------------------------------------------------------------
// Button hierarchy helpers (called from v4_view.rs mount_control on Linux)
// ---------------------------------------------------------------------------

pub(crate) fn is_destructive_button(label: &str) -> bool {
    let trimmed = label.trim();
    trimmed.starts_with("Delete")
        || trimmed.starts_with("Remove")
        || trimmed.starts_with("Reset")
        || trimmed.starts_with("Clear")
        || trimmed == "Forget"
        || trimmed.starts_with("Erase")
}

fn is_link_button(label: &str) -> bool {
    matches!(
        label.trim(),
        "Read More" | "Learn More" | "Privacy Policy" | "Terms of Service"
    )
}

// ---------------------------------------------------------------------------
// Surface semantic tree helpers
// ---------------------------------------------------------------------------

fn semantic(node: &Node) -> Option<&str> {
    node.props.get("id").and_then(Value::as_str)
}

fn node_label(node: &Node) -> &str {
    node.props
        .get("label")
        .and_then(Value::as_str)
        .unwrap_or("")
}

fn metadata(node: &Node) -> &Value {
    node.props.get("metadata").unwrap_or(&Value::Null)
}

fn settings_layout(node: &Node) -> &str {
    metadata(node)["settingsLayout"].as_str().unwrap_or("")
}

fn is_disabled(node: &Node) -> bool {
    node.props
        .get("disabled")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn collect_text(surface: &Surface, node: &Node) -> String {
    if node.children.is_empty() {
        return node.text.clone();
    }
    node.children
        .iter()
        .filter_map(|id| surface.node(*id))
        .map(|child| collect_text(surface, child))
        .collect()
}

fn button_text(surface: &Surface, node: &Node) -> String {
    let text = collect_text(surface, node);
    if text.is_empty() {
        node_label(node).to_owned()
    } else {
        text
    }
}

fn picker_in(surface: &Surface, node: &Node) -> Option<Id> {
    if metadata(node)["picker"].is_string() {
        return Some(node.id);
    }
    node.children
        .iter()
        .filter_map(|id| surface.node(*id))
        .find_map(|child| picker_in(surface, child))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StatusTone {
    Success,
    Warning,
    Danger,
    Muted,
}

fn classify_status(text: &str) -> Option<StatusTone> {
    let lower = text.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return None;
    }
    if lower == "allowed"
        || lower == "connected"
        || lower == "in use"
        || lower == "added"
        || lower == "ready"
        || lower == "active"
        || lower == "enabled"
        || lower.starts_with("signed in")
        || lower.starts_with("connected")
    {
        return Some(StatusTone::Success);
    }
    if lower == "error"
        || lower == "error."
        || lower.starts_with("error")
        || lower.starts_with("couldn't")
        || lower.starts_with("couldn’t")
        || lower.starts_with("failed")
        || lower.starts_with("missing")
    {
        return Some(StatusTone::Danger);
    }
    if lower == "not set up"
        || lower == "restart needed"
        || lower.starts_with("checking")
        || lower.starts_with("waiting")
        || lower.contains("needs attention")
        || lower.contains("unavailable")
    {
        return Some(StatusTone::Warning);
    }
    if lower == "signed out"
        || lower == "signed out."
        || lower.starts_with("signed out")
        || lower == "not added"
        || lower == "not added."
        || lower.starts_with("not added")
        || lower == "off"
        || lower == "disabled"
        || lower == "none"
    {
        return Some(StatusTone::Muted);
    }
    None
}

fn status_color(tone: StatusTone, t: &Tokens) -> u32 {
    match tone {
        StatusTone::Success => t.colors.success,
        StatusTone::Warning => t.colors.warning,
        StatusTone::Danger => t.colors.danger,
        StatusTone::Muted => t.colors.muted,
    }
}

fn render_status_badge(text: String, tone: StatusTone, with_dot: bool, t: &Tokens) -> AnyElement {
    let color = status_color(tone, t);
    div()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(t.space.sm))
        .when(with_dot, |d| {
            d.child(
                div()
                    .flex_none()
                    .size(px(t.metrics.status_dot))
                    .rounded_full()
                    .bg(rgb(color)),
            )
        })
        .child(
            div()
                .text_size(px(t.typography.body))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(color))
                .child(text),
        )
        .into_any_element()
}

// ---------------------------------------------------------------------------
// Shortcut keycap renderer
// ---------------------------------------------------------------------------

fn split_chord_caps(chord: &str) -> Vec<String> {
    let trimmed = chord.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let has_mac_glyph = trimmed.chars().any(|c| {
        matches!(
            c,
            '⌘' | '⌥' | '⇧' | '⌃' | '⇥' | '↩' | '⌫' | '⌦' | '⎋' | '↑' | '↓' | '←' | '→'
        )
    });
    let converted = if has_mac_glyph {
        pm_shell::menu::linux_display_shortcut(trimmed)
    } else {
        trimmed.to_owned()
    };
    let source = if converted.is_empty() {
        trimmed
    } else {
        converted.as_str()
    };
    if source == "+" {
        return vec!["+".into()];
    }
    let (body, trailing_plus) = match source.strip_suffix("++") {
        Some(prefix) => (prefix, true),
        None => (source, false),
    };
    if body.contains('+') || trailing_plus {
        let mut caps: Vec<String> = body
            .split('+')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        if trailing_plus {
            caps.push("+".into());
        }
        return caps;
    }
    vec![source.to_owned()]
}

fn render_keycaps(text: &str, muted: bool, t: &Tokens) -> AnyElement {
    let alternatives: Vec<&str> = text
        .split("  /  ")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let mut children: Vec<AnyElement> = Vec::new();
    for (alt_idx, alt) in alternatives.into_iter().enumerate() {
        if alt_idx > 0 {
            children.push(
                div()
                    .px(px(t.space.hair))
                    .text_size(px(t.typography.minimum))
                    .text_color(rgb(t.colors.faint))
                    .child("/")
                    .into_any_element(),
            );
        }
        for cap in split_chord_caps(alt) {
            children.push(
                div()
                    .flex_none()
                    .min_w(px(t.metrics.field))
                    .h(px(t.metrics.field))
                    .px(px(t.space.sm))
                    .rounded(px(t.radius.sm))
                    .bg(rgb(if muted { recessed_bg(t) } else { t.colors.raised }))
                    .border_1()
                    .border_color(rgb(t.colors.separator))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(t.typography.minimum))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(if muted { t.colors.muted } else { t.colors.text }))
                    .child(cap)
                    .into_any_element(),
            );
        }
    }
    div()
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .justify_end()
        .gap(px(t.space.xs))
        .children(children)
        .into_any_element()
}

// ---------------------------------------------------------------------------
// Storage usage breakdown (derived strictly from real rows on Storage page)
// ---------------------------------------------------------------------------

fn parse_size_bytes(text: &str) -> Option<f64> {
    let mut best = None;
    for part in text.split('·').chain(std::iter::once(text)) {
        let s = part.trim();
        let mut tokens = s.split_whitespace();
        let Some(num_str) = tokens.next() else { continue };
        let Some(unit_str) = tokens.next() else { continue };
        let Ok(num) = num_str.replace(',', "").parse::<f64>() else {
            continue;
        };
        let mult = match unit_str.trim_end_matches('.') {
            "B" | "bytes" => 1.0,
            "KB" | "kB" => 1_000.0,
            "MB" => 1_000_000.0,
            "GB" => 1_000_000_000.0,
            "TB" => 1_000_000_000_000.0,
            "KiB" => 1024.0,
            "MiB" => 1024.0 * 1024.0,
            "GiB" => 1024.0 * 1024.0 * 1024.0,
            _ => continue,
        };
        best = Some(num * mult);
    }
    best
}

fn format_bytes(bytes: f64) -> String {
    if bytes >= 1_000_000_000.0 {
        format!("{:.1} GB", bytes / 1_000_000_000.0)
    } else if bytes >= 1_000_000.0 {
        format!("{:.1} MB", bytes / 1_000_000.0)
    } else if bytes >= 1_000.0 {
        format!("{:.0} KB", bytes / 1_000.0)
    } else {
        format!("{:.0} B", bytes.max(0.0))
    }
}

#[inline(never)]
fn storage_summary_card(surface: &Surface, section_node: &Node, t: &Tokens) -> Option<AnyElement> {
    let mut entries: Vec<(String, f64)> = Vec::new();
    let mut reported_total: Option<f64> = None;
    let mut stack = section_node.children.clone();
    while let Some(cid) = stack.pop() {
        let Some(n) = surface.node(cid) else { continue };
        if settings_layout(n) == "row" {
            let row_id = semantic(n).unwrap_or("");
            if row_id.contains("cacheLimit") || row_id.contains("limit") {
                continue;
            }
            let title = node_label(n);
            let mut found = None;
            for &rc in &n.children {
                if let Some(cn) = surface.node(rc) {
                    let txt = collect_text(surface, cn);
                    if let Some(b) = parse_size_bytes(&txt) {
                        found = Some(b);
                    }
                }
            }
            if let Some(b) = found {
                if title == "Space Used" || row_id.ends_with(".used") {
                    reported_total = Some(b);
                } else if !title.is_empty() && !entries.iter().any(|(name, _)| name == title) {
                    entries.push((title.to_owned(), b));
                }
            }
            continue;
        }
        stack.extend(n.children.iter().rev().copied());
    }
    if entries.is_empty() {
        return None;
    }
    let sum: f64 = entries.iter().map(|(_, b)| *b).sum();
    let total = sum.max(reported_total.unwrap_or(0.0));
    let other_bytes = (total - sum).max(0.0);
    if other_bytes > 1024.0 {
        entries.push(("Other".to_owned(), other_bytes));
    }
    let palette = [
        t.colors.accent,
        t.colors.channel_blue,
        t.colors.channel_green,
        t.colors.warning,
        t.colors.labels.violet,
        t.colors.labels.teal,
    ];
    let color_of = |i: usize, name: &str| {
        if name == "Other" {
            t.colors.muted
        } else {
            palette[i % palette.len()]
        }
    };
    // Sort non-zero categories largest-first, placing "Other" right after named
    // non-zero categories so bar order, legend order, and total all agree.
    let mut legend_order: Vec<(usize, &String, f64)> = entries
        .iter()
        .enumerate()
        .map(|(i, (n, b))| (i, n, *b))
        .collect();
    legend_order.sort_by(|a, b| {
        let rank = |name: &str, bytes: f64| -> u8 {
            if bytes <= 0.0 {
                2
            } else if name == "Other" {
                1
            } else {
                0
            }
        };
        rank(a.1, a.2)
            .cmp(&rank(b.1, b.2))
            .then_with(|| {
                b.2.partial_cmp(&a.2)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
    });
    let nonzero: Vec<(usize, &String, f64)> = legend_order
        .iter()
        .copied()
        .filter(|(_, _, b)| *b > 0.0)
        .collect();

    let bar_h = px(t.space.md);
    let track_bg = pm_shell::kit::ink(t.colors.text, t.ink.edge);
    let min_seg_w = t.space.xs;
    let bar = if total > 0.0 && !nonzero.is_empty() {
        let raw_shares: Vec<f32> = nonzero
            .iter()
            .map(|(_, _, bytes)| ((*bytes / total) as f32).max(0.018))
            .collect();
        let share_total: f32 = raw_shares.iter().sum::<f32>().max(1.0);
        let segments: Vec<(f32, u32)> = nonzero
            .iter()
            .zip(raw_shares)
            .map(|((i, name, _), raw)| ((raw / share_total).clamp(0.01, 1.0), color_of(*i, name)))
            .collect();
        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let r = bounds.size.height / 2.0;
                window.paint_quad(
                    PaintQuad::new(bounds)
                        .corner_radii(Corners::all(r))
                        .background(track_bg),
                );
                let total_w = f32::from(bounds.size.width);
                let total_h = f32::from(bounds.size.height);
                if total_w <= 0.0 || total_h <= 0.0 {
                    return;
                }
                let mut x = 0.0_f32;
                for (idx, (share, color)) in segments.iter().enumerate() {
                    let is_first = idx == 0;
                    let is_last = idx + 1 == segments.len();
                    let w = if is_last {
                        (total_w - x).max(0.0)
                    } else {
                        (total_w * *share).round().max(min_seg_w)
                    };
                    if w > 0.0 {
                        let seg = Bounds::new(
                            bounds.origin + point(px(x), px(0.)),
                            size(px(w), bounds.size.height),
                        );
                        let corners = Corners {
                            top_left: if is_first { r } else { px(0.) },
                            bottom_left: if is_first { r } else { px(0.) },
                            top_right: if is_last { r } else { px(0.) },
                            bottom_right: if is_last { r } else { px(0.) },
                        };
                        window.paint_quad(
                            PaintQuad::new(seg)
                                .corner_radii(corners)
                                .background(rgb(*color)),
                        );
                        x += w;
                    }
                }
            },
        )
        .flex_none()
        .w_full()
        .h(bar_h)
        .into_any_element()
    } else {
        div()
            .flex_none()
            .w_full()
            .h(bar_h)
            .rounded_full()
            .bg(track_bg)
            .into_any_element()
    };

    let legend = legend_order
        .into_iter()
        .filter(|(_, _, bytes)| *bytes > 0.0)
        .take(7)
        .map(|(i, name, bytes)| {
            let dot_color = if bytes > 0.0 {
                color_of(i, name)
            } else {
                t.colors.faint
            };
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(t.space.xs))
                .child(
                    div()
                        .flex_none()
                        .size(px(t.metrics.status_dot))
                        .rounded_full()
                        .bg(rgb(dot_color)),
                )
                .child(
                    div()
                        .text_size(px(t.typography.minimum))
                        .text_color(rgb(t.colors.secondary))
                        .child(name.clone()),
                )
                .child(
                    div()
                        .text_size(px(t.typography.minimum))
                        .text_color(rgb(t.colors.muted))
                        .child(format_bytes(bytes)),
                )
                .into_any_element()
        })
        .collect::<Vec<_>>();

    Some(
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(t.space.md))
            .child(
                div()
                    .px(px(t.space.xs))
                    .text_size(px(t.typography.title))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(t.colors.text))
                    .child("Disk Usage"),
            )
            .child(
                div()
                    .w_full()
                    .rounded(px(t.radius.lg))
                    .bg(rgb(card_bg(t)))
                    .border_1()
                    .border_color(rgb(t.colors.hairline))
                    .p(px(t.space.lg))
                    .flex()
                    .flex_col()
                    .gap(px(t.space.md))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_row()
                            .items_baseline()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(t.text_size.base))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(t.colors.text))
                                    .child("Total Measured"),
                            )
                            .child(
                                div()
                                    .text_size(px(t.typography.title))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(t.colors.text))
                                    .child(format_bytes(total)),
                            ),
                    )
                    .child(bar)
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap_x(px(t.space.lg))
                            .gap_y(px(t.space.xs))
                            .children(legend),
                    ),
            )
            .into_any_element(),
    )
}

// ---------------------------------------------------------------------------
// About hero header (derived from real surface version node)
// ---------------------------------------------------------------------------

#[inline(never)]
fn about_hero_card(
    surface: &Surface,
    section_node: &Node,
    t: &Tokens,
    window: &Window,
) -> AnyElement {
    let mut version = String::new();
    let mut stack = section_node.children.clone();
    while let Some(cid) = stack.pop() {
        let Some(n) = surface.node(cid) else { continue };
        if semantic(n) == Some("settings.row.about.version") {
            for &child in &n.children {
                if let Some(cn) = surface.node(child)
                    && settings_layout(cn) == "line"
                {
                    version = collect_text(surface, cn);
                }
            }
            break;
        }
        stack.extend(n.children.iter().copied());
    }
    div()
        .w_full()
        .rounded(px(t.radius.lg))
        .bg(rgb(card_bg(t)))
        .border_1()
        .border_color(rgb(t.colors.hairline))
        .p(px(t.space.xl))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(t.space.xl))
        .child(app_brand_icon(t.welcome.sheet_tile, t, window))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .gap(px(t.space.xs))
                .child(
                    div()
                        .text_size(px(t.text_size.xl))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(t.colors.text))
                        .child("Powermove"),
                )
                .when(!version.is_empty(), |d| {
                    d.child(
                        div()
                            .text_size(px(t.typography.body))
                            .text_color(rgb(t.colors.muted))
                            .child(format!("Version {version}")),
                    )
                }),
        )
        .into_any_element()
}

// ---------------------------------------------------------------------------
// Visual pickers (appearance, projects, plans)
// ---------------------------------------------------------------------------

#[inline(never)]
fn render_visual_picker(
    view: &SurfaceView,
    node: &Node,
    kind: &str,
    window: &mut Window,
    cx: &mut Context<SurfaceView>,
) -> AnyElement {
    let t = view.settings_tokens();
    let surface = &view.publication.surface;
    if kind == "plans" {
        return render_plans_picker(view, node, window, cx);
    }
    let disabled = is_disabled(node);
    let mut tiles: Vec<AnyElement> = Vec::new();
    for &child_id in &node.children {
        let Some(child) = surface.node(child_id) else {
            continue;
        };
        let option = semantic(child)
            .and_then(|s| s.rsplit(':').next())
            .unwrap_or("")
            .to_owned();
        let title = node_label(child).to_owned();
        let selected = child.props.get("aria-checked") == Some(&Value::Bool(true));

        let mini_bg = match (kind, option.as_str()) {
            ("appearance", "light") => pm_design::Colors::of(Scheme::Light).window,
            ("appearance", "dark") => pm_design::Colors::of(Scheme::Dark).window,
            _ => t.colors.window,
        };
        let mini_panel = match (kind, option.as_str()) {
            ("appearance", "light") => pm_design::Colors::of(Scheme::Light).panel,
            ("appearance", "dark") => pm_design::Colors::of(Scheme::Dark).panel,
            _ => t.colors.panel,
        };
        let tile = div()
            .w(px(t.settings.picker_width))
            .h(px(t.settings.picker_height))
            .rounded(px(t.settings.picker_radius))
            .bg(rgb(t.settings.picker.sky_mid))
            .p(px(t.space.md))
            .when(selected, |d| {
                d.border(px(t.settings.picker_ring))
                    .border_color(rgb(t.colors.accent))
            })
            .when(!selected, |d| {
                d.border_1().border_color(rgb(t.colors.hairline))
            })
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .size_full()
                    .rounded(px(t.settings.picker_window_radius))
                    .bg(rgb(mini_bg))
                    .border_1()
                    .border_color(rgb(t.colors.separator))
                    .p(px(t.space.xs))
                    .flex()
                    .flex_row()
                    .gap(px(t.space.hair))
                    .child(
                        div()
                            .w(px(t.space.xl))
                            .h_full()
                            .rounded(px(t.space.hair))
                            .bg(rgb(mini_panel)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .h_full()
                            .rounded(px(t.space.hair))
                            .bg(rgb(mini_panel)),
                    ),
            );

        let mut tile_btn = div()
            .id(("settings-picker-opt", child_id))
            .role(Role::RadioButton)
            .aria_label(title.clone())
            .aria_selected(selected)
            .flex_1()
            .p(px(t.space.xs))
            .rounded(px(t.settings.picker_radius))
            .flex()
            .flex_col()
            .items_center()
            .gap(px(t.space.sm))
            .when(!disabled, |d| {
                d.cursor_pointer().on_click(cx.listener(move |v, _, _, cx| {
                    v.settings_click(child_id, cx);
                }))
            })
            .when(disabled, |d| d.opacity(0.5))
            .child(tile)
            .child(
                div()
                    .text_size(px(t.typography.minimum))
                    .font_weight(if selected {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(rgb(if selected {
                        t.colors.text
                    } else {
                        t.colors.muted
                    }))
                    .child(title),
            );
        if !disabled {
            tile_btn = attach_keyboard_focus(
                tile_btn,
                view.settings_focus(child_id),
                t.settings.picker_radius,
                t,
                window,
            );
        }
        tiles.push(tile_btn.into_any_element());
    }
    div()
        .w_full()
        .pt(px(t.space.sm))
        .flex()
        .flex_row()
        .gap(px(t.space.lg))
        .children(tiles)
        .into_any_element()
}

#[inline(never)]
fn render_plans_picker(
    view: &SurfaceView,
    node: &Node,
    window: &Window,
    cx: &mut Context<SurfaceView>,
) -> AnyElement {
    let t = view.settings_tokens();
    let surface = &view.publication.surface;
    let disabled = is_disabled(node);
    let inner_r = t.radius.nested(t.radius.lg, t.space.lg);
    let mut cards: Vec<AnyElement> = Vec::new();
    for &child_id in &node.children {
        let Some(child) = surface.node(child_id) else {
            continue;
        };
        let lines: Vec<&str> = node_label(child).lines().collect();
        let at = |i: usize| lines.get(i).copied().unwrap_or("").to_owned();
        let name = at(0);
        let price = at(1);
        let period = at(2);
        let note = at(3);
        let action_raw = at(4);
        let offered = !action_raw.is_empty() && !action_raw.starts_with('=');
        let features: Vec<(String, String)> = lines
            .iter()
            .skip(5)
            .map(|l| {
                let (k, v) = l.split_once('\t').unwrap_or((l, ""));
                (k.to_owned(), v.to_owned())
            })
            .collect();

        let action_el: AnyElement = if let Some(status) = action_raw.strip_prefix('=') {
            div()
                .w_full()
                .h(px(t.metrics.control))
                .rounded(px(t.radius.md))
                .bg(rgb(t.colors.field))
                .border_1()
                .border_color(rgb(t.colors.hairline))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(t.typography.body))
                .text_color(rgb(t.colors.muted))
                .child(status.to_owned())
                .into_any_element()
        } else if !action_raw.is_empty() {
            let mut cta = div()
                .id(("settings-plan-cta", child_id))
                .role(Role::Button)
                .aria_label(action_raw.clone())
                .w_full()
                .h(px(t.metrics.control))
                .rounded(px(t.radius.md))
                .bg(rgb(t.colors.accent))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(t.typography.body))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(t.colors.selected_text))
                .when(!disabled, |d| {
                    d.cursor_pointer().on_click(cx.listener(move |v, _, _, cx| {
                        v.settings_click(child_id, cx);
                    }))
                })
                .child(action_raw);
            if !disabled {
                cta = attach_keyboard_focus(
                    cta,
                    view.settings_focus(child_id),
                    t.radius.md,
                    t,
                    window,
                );
            }
            cta.into_any_element()
        } else {
            div().into_any_element()
        };

        cards.push(
            div()
                .flex_1()
                .min_w(px(0.))
                .rounded(px(inner_r))
                .bg(rgb(if offered {
                    t.colors.panel_secondary
                } else {
                    t.colors.panel
                }))
                .border_1()
                .border_color(rgb(if offered {
                    t.colors.accent
                } else {
                    t.colors.hairline
                }))
                .p(px(t.space.lg))
                .flex()
                .flex_col()
                .gap(px(t.space.md))
                .child(
                    div()
                        .text_size(px(t.typography.title))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(t.colors.text))
                        .child(name),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_baseline()
                        .gap(px(t.space.xs))
                        .child(
                            div()
                                .text_size(px(t.typography.display))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(t.colors.text))
                                .child(price),
                        )
                        .when(!period.is_empty(), |d| {
                            d.child(
                                div()
                                    .text_size(px(t.typography.minimum))
                                    .text_color(rgb(t.colors.muted))
                                    .child(period),
                            )
                        }),
                )
                .when(!note.is_empty(), |d| {
                    d.child(
                        div()
                            .text_size(px(t.typography.minimum))
                            .text_color(rgb(t.colors.muted))
                            .child(note),
                    )
                })
                .child(action_el)
                .when(!features.is_empty(), |d| {
                    d.child(div().w_full().h(px(t.metrics.border)).bg(rgb(t.colors.separator)))
                        .children(features.into_iter().map(|(ft, fd)| {
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(t.space.hair))
                                .child(
                                    div()
                                        .text_size(px(t.typography.body))
                                        .text_color(rgb(t.colors.text))
                                        .child(ft),
                                )
                                .when(!fd.is_empty(), |d| {
                                    d.child(
                                        div()
                                            .text_size(px(t.typography.minimum))
                                            .text_color(rgb(t.colors.muted))
                                            .child(fd),
                                    )
                                })
                        }))
                })
                .into_any_element(),
        );
    }
    div()
        .w_full()
        .pt(px(t.space.sm))
        .flex()
        .flex_row()
        .gap(px(t.space.lg))
        .children(cards)
        .into_any_element()
}

// ---------------------------------------------------------------------------
// Card surface tone & separators
// ---------------------------------------------------------------------------

fn card_bg(t: &Tokens) -> u32 {
    if t.scheme == Scheme::Dark {
        t.colors.floating
    } else {
        t.colors.field
    }
}

fn recessed_bg(t: &Tokens) -> u32 {
    if t.scheme == Scheme::Dark {
        t.colors.window
    } else {
        t.colors.panel_secondary
    }
}

fn attach_keyboard_focus(
    mut el: Stateful<Div>,
    focus: Option<FocusHandle>,
    radius: f32,
    t: &Tokens,
    window: &Window,
) -> Stateful<Div> {
    if let Some(handle) = focus {
        let focused = handle.is_focused(window) && window.last_input_was_keyboard();
        el = el.track_focus(&handle);
        if focused {
            let (ring_color, ring_width, _) = t.focus_ring();
            el = el.rounded(px(radius)).shadow(vec![BoxShadow {
                color: pm_shell::kit::ink(ring_color, 1.).into(),
                offset: point(px(0.), px(0.)),
                blur_radius: px(0.),
                spread_radius: px(ring_width),
                inset: false,
            }]);
        }
    }
    el
}

fn has_component(surface: &Surface, id: Id, target: Component) -> bool {
    let Some(node) = surface.node(id) else {
        return false;
    };
    if Component::of(node) == Some(target) {
        return true;
    }
    node.children
        .iter()
        .any(|&cid| has_component(surface, cid, target))
}

fn should_hide_row(surface: &Surface, id: Id) -> bool {
    let Some(node) = surface.node(id) else {
        return true;
    };
    semantic(node) == Some("settings.row.project.background")
        && !has_component(surface, id, Component::ColourWell)
}

fn render_disabled_off_switch(t: &Tokens) -> AnyElement {
    let w = t.space.xl + t.space.xl + t.space.xs;
    let h = t.space.xl + t.space.xs;
    let pad = t.space.hair;
    let knob = t.space.xl;
    div()
        .id("settings-remember-disabled-switch")
        .flex_none()
        .relative()
        .w(px(w))
        .h(px(h))
        .rounded_full()
        .bg(rgb(t.colors.fill_strong))
        .border_1()
        .border_color(rgb(t.colors.separator))
        .opacity(0.45)
        .role(Role::Switch)
        .aria_disabled(true)
        .child(
            div()
                .absolute()
                .top(px(pad))
                .left(px(pad))
                .size(px(knob))
                .rounded_full()
                .bg(rgb(t.colors.white)),
        )
        .into_any_element()
}

fn join_with_separators(children: Vec<AnyElement>, t: &Tokens) -> Vec<AnyElement> {
    let mut out = Vec::with_capacity(children.len() * 2);
    for (idx, child) in children.into_iter().enumerate() {
        if idx > 0 {
            out.push(
                div()
                    .w_full()
                    .px(px(t.space.lg))
                    .child(
                        div()
                            .w_full()
                            .h(px(t.metrics.border))
                            .bg(rgb(t.colors.separator)),
                    )
                    .into_any_element(),
            );
        }
        out.push(child);
    }
    out
}

fn is_empty_node(surface: &Surface, id: Id) -> bool {
    let Some(node) = surface.node(id) else {
        return true;
    };
    node.r#type == "text" && node.text.is_empty() && node.children.is_empty()
}

// ---------------------------------------------------------------------------
// Main GPUI settings layout reader (called from v4_view.rs on Linux)
// ---------------------------------------------------------------------------

fn render_children(
    view: &SurfaceView,
    ids: &[Id],
    window: &mut Window,
    cx: &mut Context<SurfaceView>,
    skip: Option<Id>,
) -> Vec<AnyElement> {
    let surface = &view.publication.surface;
    ids.iter()
        .copied()
        .filter(|&cid| !is_empty_node(surface, cid) && !should_hide_row(surface, cid))
        .map(|cid| view.settings_child(cid, window, cx, skip))
        .collect()
}

/// Thin dispatcher with a tiny stack frame: every non-trivial node builder
/// lives in its own `#[inline(never)]` helper so deep Settings trees never
/// overflow the main thread stack in unoptimized debug builds.
#[inline(never)]
pub(crate) fn render_node(
    view: &SurfaceView,
    id: Id,
    window: &mut Window,
    cx: &mut Context<SurfaceView>,
    skip: Option<Id>,
) -> Option<AnyElement> {
    if skip == Some(id) {
        return Some(div().into_any_element());
    }
    let surface = &view.publication.surface;
    let node = surface.node(id)?;
    if let Some(prepared) = view.prepared.node(id)
        && prepared.hidden
    {
        return Some(div().into_any_element());
    }
    let sem = semantic(node);
    let kind = settings_layout(node);
    let comp = Component::of(node);

    if id == 0 || sem == Some("settings") {
        let children = render_children(view, &node.children, window, cx, skip);
        return Some(wrap_root(children));
    }
    if sem == Some("settings.detail") || node.r#type == "scroll" {
        let children = render_children(view, &node.children, window, cx, skip);
        return Some(wrap_detail_scroll(view, id, children));
    }
    if comp == Some(Component::SegmentedControl)
        && let Some(picker_kind) = metadata(node)["picker"].as_str()
    {
        return Some(render_visual_picker(view, node, picker_kind, window, cx));
    }
    if comp == Some(Component::PushButton)
        && kind.is_empty()
        && is_link_button(&button_text(surface, node))
    {
        return Some(render_link_btn(view, id, node, window, cx));
    }

    match kind {
        "section" => {
            let children = render_children(view, &node.children, window, cx, skip);
            return Some(wrap_section(view, node, sem, children, window));
        }
        "group" => {
            let children = render_children(view, &node.children, window, cx, skip);
            return Some(wrap_group(view.settings_tokens(), children));
        }
        "headingLine" => {
            let children = render_children(view, &node.children, window, cx, skip);
            return Some(wrap_heading_line(view, node, children, window));
        }
        "note" => {
            let children = render_children(view, &node.children, window, cx, skip);
            return Some(wrap_note(view.settings_tokens(), children));
        }
        "row" => return Some(render_row(view, node, window, cx, skip)),
        "line" => {
            let children = render_children(view, &node.children, window, cx, skip);
            return Some(wrap_line(view, node, children));
        }
        "header" => {
            let children = render_children(view, &node.children, window, cx, skip);
            return Some(wrap_header(view.settings_tokens(), children));
        }
        "column" => {
            let children = render_children(view, &node.children, window, cx, skip);
            return Some(wrap_column(view.settings_tokens(), children));
        }
        "poster" => return Some(render_poster(view.settings_tokens(), node, window)),
        "glyph" => return Some(render_glyph(view.settings_tokens(), node, window)),
        "path" => return Some(render_path(view, node, window)),
        "backBar" => {
            let children = render_children(view, &node.children, window, cx, skip);
            return Some(wrap_back_bar(children));
        }
        "backButton" => return Some(render_back_button(view, id, node, window, cx)),
        "disclosureRow" => return Some(render_disclosure_row(view, id, node, window, cx)),
        "nameButton" => return Some(render_name_button(view, id, node, cx)),
        "detailChevron" => return Some(render_detail_chevron(view, id, window, cx)),
        "shortcutButton" | "shortcutRecorder" => {
            return Some(render_shortcut_btn(
                view,
                id,
                node,
                kind == "shortcutRecorder",
                window,
                cx,
            ));
        }
        "meter" => return Some(render_meter(view.settings_tokens(), node)),
        "chart" => return Some(render_chart(view.settings_tokens(), node)),
        "modBanner" => {
            let children = render_children(view, &node.children, window, cx, skip);
            return Some(render_mod_banner(view.settings_tokens(), node, children));
        }
        "modGrid" => {
            let children = render_children(view, &node.children, window, cx, skip);
            return Some(render_mod_grid(view.settings_tokens(), children));
        }
        "modCard" => return Some(render_mod_card(view, id, node, window, cx, skip)),
        "heading" | "mutedHeading" => {
            return Some(render_heading_text(view, node, kind == "mutedHeading"));
        }
        "error" => return Some(render_error_text(view, node, window)),
        "help" | "footer" => return Some(render_muted_text(view, node)),
        "secondary" => return Some(render_secondary_text(view, node)),
        "label" => return Some(render_label_text(view, node)),
        _ => {}
    }

    match comp {
        Some(Component::FormGroup) => {
            let children = render_children(view, &node.children, window, cx, skip);
            return Some(wrap_form_group(view.settings_tokens(), children));
        }
        Some(Component::ProgressRow) => return Some(render_progress(view.settings_tokens(), node)),
        Some(Component::EmptyState) => return Some(render_empty_state(view, node, window, cx, skip)),
        Some(Component::SecureField) => return Some(render_secure_field(view.settings_tokens(), node)),
        Some(Component::TextField | Component::NumberField)
            if metadata(node)["search"] != Value::Bool(true) =>
        {
            if let Some(field) = view.settings_field_entity(id) {
                return Some(wrap_text_field(
                    view.settings_tokens(),
                    comp == Some(Component::NumberField),
                    field,
                ));
            }
        }
        _ => {}
    }

    if node.r#type == "virtual-list" {
        let children = render_children(view, &node.children, window, cx, skip);
        return Some(wrap_virtual_list(view.settings_tokens(), children));
    }

    if node.r#type == "text" && node.props.get("role").and_then(Value::as_str) == Some("heading") {
        return Some(render_plain_heading(view, node));
    }

    None
}

#[inline(never)]
fn wrap_root(children: Vec<AnyElement>) -> AnyElement {
    div()
        .flex_1()
        .min_h(px(0.))
        .w_full()
        .flex()
        .flex_col()
        .overflow_hidden()
        .children(children)
        .into_any_element()
}

#[inline(never)]
fn wrap_detail_scroll(view: &SurfaceView, id: Id, children: Vec<AnyElement>) -> AnyElement {
    let t = view.settings_tokens();
    let mut scroller = div()
        .id(("settings-detail-scroll", id))
        .flex_1()
        .min_h(px(0.))
        .w_full()
        .overflow_y_scroll();
    if let Some(handle) = view.settings_scroll(id) {
        scroller = scroller.track_scroll(handle);
    }
    scroller
        .child(
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(t.space.xl))
                .px(px(t.settings.page_inset))
                .pt(px(t.space.lg))
                .pb(px(t.space.xxl))
                .children(children),
        )
        .into_any_element()
}

#[inline(never)]
fn render_link_btn(
    view: &SurfaceView,
    id: Id,
    node: &Node,
    window: &Window,
    cx: &mut Context<SurfaceView>,
) -> AnyElement {
    let t = view.settings_tokens();
    let text = button_text(&view.publication.surface, node);
    let disabled = is_disabled(node);
    let accent = t.colors.accent_text;
    div()
        .id(("settings-link", id))
        .flex_none()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(t.space.xs))
        .text_size(px(t.typography.body))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(accent))
        .when(!disabled, |d| {
            d.cursor_pointer()
                .hover_style(|s| s.underline())
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.settings_click(id, cx);
                }))
        })
        .when(disabled, |d| d.opacity(0.5))
        .child(text)
        .child(symbol::symbol(
            "chevron.right",
            t.metrics.symbol_inline,
            Weight::Regular,
            accent,
            window,
        ))
        .into_any_element()
}

#[inline(never)]
fn wrap_section(
    view: &SurfaceView,
    node: &Node,
    sem: Option<&str>,
    mut children: Vec<AnyElement>,
    window: &Window,
) -> AnyElement {
    let t = view.settings_tokens();
    let surface = &view.publication.surface;
    let mut all = Vec::with_capacity(children.len() + 1);
    if sem == Some("settings.section.about") {
        all.push(about_hero_card(surface, node, t, window));
    }
    if sem == Some("settings.section.storage")
        && let Some(summary) = storage_summary_card(surface, node, t)
    {
        all.push(summary);
    }
    all.append(&mut children);
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(t.space.xl))
        .children(all)
        .into_any_element()
}

#[inline(never)]
fn wrap_group(t: &Tokens, children: Vec<AnyElement>) -> AnyElement {
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(t.space.md))
        .children(children)
        .into_any_element()
}

#[inline(never)]
fn wrap_heading_line(
    view: &SurfaceView,
    node: &Node,
    children: Vec<AnyElement>,
    window: &Window,
) -> AnyElement {
    let t = view.settings_tokens();
    let surface = &view.publication.surface;
    let mut title_text = String::new();
    for &cid in &node.children {
        if let Some(cn) = surface.node(cid) {
            let s = collect_text(surface, cn);
            if !s.is_empty() {
                title_text = s;
                break;
            }
        }
    }
    let has_explicit_glyph = node.children.iter().any(|&cid| {
        surface.node(cid).is_some_and(|cn| {
            settings_layout(cn) == "glyph"
                || cn
                    .children
                    .iter()
                    .any(|&gc| surface.node(gc).is_some_and(|g| settings_layout(g) == "glyph"))
        })
    });
    let prov_icon = (!has_explicit_glyph)
        .then(|| provider_heading_icon(&title_text, t, window))
        .flatten();
    div()
        .w_full()
        .px(px(t.space.xs))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(t.space.sm))
        .children(prov_icon)
        .children(children)
        .into_any_element()
}

#[inline(never)]
fn wrap_note(t: &Tokens, children: Vec<AnyElement>) -> AnyElement {
    div()
        .w_full()
        .px(px(t.space.xs))
        .flex()
        .flex_col()
        .gap(px(t.space.xs))
        .children(children)
        .into_any_element()
}

#[inline(never)]
fn wrap_line(view: &SurfaceView, node: &Node, children: Vec<AnyElement>) -> AnyElement {
    let t = view.settings_tokens();
    let surface = &view.publication.surface;
    let has_filter = node.children.iter().any(|&cid| {
        surface
            .node(cid)
            .is_some_and(|c| settings_layout(c) == "filterField")
    });
    div()
        .when(has_filter, |d| d.w_full())
        .when(!has_filter, |d| d.flex_none())
        .flex()
        .flex_row()
        .items_center()
        .gap(px(t.space.md))
        .children(children)
        .into_any_element()
}

#[inline(never)]
fn wrap_header(t: &Tokens, children: Vec<AnyElement>) -> AnyElement {
    div()
        .w_full()
        .px(px(t.space.lg))
        .py(px(t.space.lg))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(t.space.lg))
        .children(children)
        .into_any_element()
}

#[inline(never)]
fn wrap_column(t: &Tokens, children: Vec<AnyElement>) -> AnyElement {
    div()
        .flex_1()
        .min_w(px(0.))
        .flex()
        .flex_col()
        .gap(px(t.space.xs))
        .text_size(px(t.typography.heading))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(t.colors.text))
        .children(children)
        .into_any_element()
}

#[inline(never)]
fn render_poster(t: &Tokens, node: &Node, window: &Window) -> AnyElement {
    let radius = t.radius.nested(t.radius.lg, t.space.lg);
    let sym = metadata(node)["symbol"].as_str().unwrap_or("film");
    div()
        .flex_none()
        .w(px(t.metrics.settings_poster_width))
        .h(px(t.metrics.settings_poster_height))
        .rounded(px(radius))
        .bg(rgb(t.colors.viewer))
        .border_1()
        .border_color(rgb(t.colors.hairline))
        .flex()
        .items_center()
        .justify_center()
        .child(symbol::symbol(
            sym,
            t.settings.poster_symbol,
            Weight::Regular,
            t.colors.muted,
            window,
        ))
        .into_any_element()
}

#[inline(never)]
fn render_glyph(t: &Tokens, node: &Node, window: &Window) -> AnyElement {
    let sym = metadata(node)["symbol"].as_str().unwrap_or("sparkles");
    symbol::symbol(sym, t.metrics.symbol_panel, Weight::Regular, t.colors.secondary, window)
}

#[inline(never)]
fn render_path(view: &SurfaceView, node: &Node, window: &Window) -> AnyElement {
    let t = view.settings_tokens();
    let path_text = collect_text(&view.publication.surface, node);
    div()
        .flex_none()
        .max_w(px(t.settings.path_width))
        .px(px(t.space.md))
        .py(px(t.space.xs))
        .rounded(px(t.radius.sm))
        .bg(rgb(recessed_bg(t)))
        .border_1()
        .border_color(rgb(t.colors.separator))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(t.space.xs))
        .child(symbol::symbol(
            "folder",
            t.metrics.symbol_inline,
            Weight::Regular,
            t.colors.muted,
            window,
        ))
        .child(
            div()
                .min_w(px(0.))
                .truncate()
                .text_size(px(t.typography.minimum))
                .font_weight(FontWeight::NORMAL)
                .text_color(rgb(t.colors.muted))
                .child(path_text),
        )
        .into_any_element()
}

#[inline(never)]
fn wrap_back_bar(children: Vec<AnyElement>) -> AnyElement {
    div()
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .children(children)
        .into_any_element()
}

#[inline(never)]
fn render_back_button(
    view: &SurfaceView,
    id: Id,
    node: &Node,
    window: &Window,
    cx: &mut Context<SurfaceView>,
) -> AnyElement {
    let t = view.settings_tokens();
    let title = button_text(&view.publication.surface, node);
    let hover_bg = t.colors.hover;
    div()
        .id(("settings-back-btn", id))
        .flex_none()
        .h(px(t.metrics.control))
        .px(px(t.space.md))
        .rounded(px(t.radius.md))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(t.space.xs))
        .cursor_pointer()
        .hover_style(move |s| s.bg(rgb(hover_bg)))
        .child(symbol::symbol(
            "chevron.left",
            t.metrics.symbol_inline,
            Weight::Semibold,
            t.colors.secondary,
            window,
        ))
        .child(
            div()
                .text_size(px(t.text_size.base))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(t.colors.text))
                .child(title),
        )
        .on_click(cx.listener(move |v, _, _, cx| {
            v.settings_click(id, cx);
        }))
        .into_any_element()
}

#[inline(never)]
fn render_disclosure_row(
    view: &SurfaceView,
    id: Id,
    node: &Node,
    window: &Window,
    cx: &mut Context<SurfaceView>,
) -> AnyElement {
    let t = view.settings_tokens();
    let meta = metadata(node);
    let title = meta["title"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| button_text(&view.publication.surface, node));
    let count = meta["count"].as_u64();
    let attention = meta["attention"].as_u64().unwrap_or(0);
    let expanded = meta["expanded"].as_bool().unwrap_or(false);
    let sym = meta["symbol"].as_str().unwrap_or("puzzlepiece.extension");
    let tile_id = kind_tile_id(sym);
    let hover_bg = t.colors.hover;
    let disabled = is_disabled(node);

    div()
        .id(("settings-disclosure-row", id))
        .w_full()
        .min_h(px(t.metrics.export_job_row))
        .px(px(t.space.lg))
        .py(px(t.space.md))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(t.space.md))
        .when(!disabled, |d| {
            d.cursor_pointer()
                .hover_style(move |s| s.bg(rgb(hover_bg)))
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.settings_click(id, cx);
                }))
        })
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(t.space.md))
                .child(section_tile(tile_id, t.settings.app_icon, t, window))
                .child(
                    div()
                        .min_w(px(0.))
                        .truncate()
                        .text_size(px(t.text_size.base))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(t.colors.text))
                        .child(title),
                ),
        )
        .child(
            div()
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(t.space.md))
                .when(attention > 0, |d| {
                    d.child(
                        div()
                            .text_size(px(t.typography.minimum))
                            .text_color(rgb(t.colors.danger))
                            .child(format!("{attention} needs attention")),
                    )
                })
                .when_some(count, |d, n| {
                    d.child(
                        div()
                            .text_size(px(t.typography.minimum))
                            .text_color(rgb(t.colors.muted))
                            .child(n.to_string()),
                    )
                })
                .child(symbol::symbol(
                    if expanded {
                        "chevron.down"
                    } else {
                        "chevron.right"
                    },
                    t.metrics.symbol_inline,
                    Weight::Semibold,
                    t.colors.secondary,
                    window,
                )),
        )
        .into_any_element()
}

#[inline(never)]
fn render_name_button(
    view: &SurfaceView,
    id: Id,
    node: &Node,
    cx: &mut Context<SurfaceView>,
) -> AnyElement {
    let t = view.settings_tokens();
    let title = button_text(&view.publication.surface, node);
    let disabled = is_disabled(node);
    div()
        .id(("settings-name-btn", id))
        .min_w(px(0.))
        .truncate()
        .text_size(px(t.text_size.base))
        .text_color(rgb(t.colors.text))
        .when(!disabled, |d| {
            d.cursor_pointer().on_click(cx.listener(move |v, _, _, cx| {
                v.settings_click(id, cx);
            }))
        })
        .child(title)
        .into_any_element()
}

#[inline(never)]
fn render_detail_chevron(
    view: &SurfaceView,
    id: Id,
    window: &Window,
    cx: &mut Context<SurfaceView>,
) -> AnyElement {
    let t = view.settings_tokens();
    let hover_bg = t.colors.hover;
    div()
        .id(("settings-detail-chevron", id))
        .flex_none()
        .size(px(t.metrics.hit))
        .rounded(px(t.radius.sm))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover_style(move |s| s.bg(rgb(hover_bg)))
        .child(symbol::symbol(
            "chevron.right",
            t.metrics.symbol_inline,
            Weight::Semibold,
            t.colors.muted,
            window,
        ))
        .on_click(cx.listener(move |v, _, _, cx| {
            v.settings_click(id, cx);
        }))
        .into_any_element()
}

#[inline(never)]
fn render_shortcut_btn(
    view: &SurfaceView,
    id: Id,
    node: &Node,
    recording: bool,
    window: &Window,
    cx: &mut Context<SurfaceView>,
) -> AnyElement {
    let t = view.settings_tokens();
    let text = button_text(&view.publication.surface, node);
    let disabled = is_disabled(node);
    let hover_bg = t.colors.hover;
    let radius = if recording { t.radius.md } else { t.radius.sm };
    let body: AnyElement = if recording {
        div()
            .flex_none()
            .min_w(px(t.settings.value_least))
            .h(px(t.metrics.control))
            .px(px(t.space.md))
            .rounded(px(t.radius.md))
            .bg(rgb(t.colors.accent_wash))
            .border_1()
            .border_color(rgb(t.colors.accent))
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(t.typography.body))
            .font_weight(FontWeight::MEDIUM)
            .text_color(rgb(t.colors.accent_text))
            .child(text)
            .into_any_element()
    } else if text.is_empty() || text == "None" || text == "—" {
        div()
            .flex_none()
            .min_w(px(t.settings.value_least))
            .h(px(t.metrics.control))
            .px(px(t.space.md))
            .rounded(px(t.radius.sm))
            .bg(rgb(recessed_bg(t)))
            .border_1()
            .border_color(rgb(t.colors.separator))
            .hover_style(move |s| s.bg(rgb(hover_bg)))
            .flex()
            .items_center()
            .justify_center()
            .text_size(px(t.typography.minimum))
            .text_color(rgb(t.colors.muted))
            .child("None")
            .into_any_element()
    } else {
        div()
            .flex_none()
            .p(px(t.space.hair))
            .rounded(px(t.radius.sm))
            .hover_style(move |s| s.bg(rgb(hover_bg)))
            .child(render_keycaps(&text, false, t))
            .into_any_element()
    };
    let mut el = div()
        .id(("settings-shortcut", id))
        .role(Role::Button)
        .aria_label(node_label(node).to_owned())
        .flex_none()
        .when(!disabled, |d| {
            d.cursor_pointer().on_click(cx.listener(move |v, _, _, cx| {
                v.settings_click(id, cx);
            }))
        })
        .child(body);
    if !disabled {
        el = attach_keyboard_focus(el, view.settings_focus(id), radius, t, window);
    }
    el.into_any_element()
}

#[inline(never)]
fn render_meter(t: &Tokens, node: &Node) -> AnyElement {
    let meta = metadata(node);
    let used = meta["used"].as_u64().unwrap_or(0);
    let included = meta["included"].as_u64().unwrap_or(0);
    let left = included.saturating_sub(used);
    let share = if included > 0 {
        (left as f32 / included as f32).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let fill_color = if included > 0 && left * 10 < included {
        t.colors.warning
    } else {
        t.colors.accent
    };
    div()
        .w_full()
        .pt(px(t.settings.credits_air))
        .child(
            div()
                .w_full()
                .h(px(t.settings.credits_meter))
                .rounded_full()
                .bg(pm_shell::kit::ink(t.colors.text, t.ink.edge))
                .overflow_hidden()
                .when(share > 0.0, |d| {
                    d.child(
                        div()
                            .h_full()
                            .w(relative(share))
                            .min_w(px(t.settings.credits_meter))
                            .rounded_full()
                            .bg(rgb(fill_color)),
                    )
                }),
        )
        .into_any_element()
}

#[inline(never)]
fn render_chart(t: &Tokens, node: &Node) -> AnyElement {
    let meta = metadata(node);
    let days: Vec<(String, u64)> = meta["days"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|d| Some((d[0].as_str()?.to_owned(), d[1].as_u64()?)))
        .collect();
    let slots = (meta["slots"].as_u64().unwrap_or(0) as usize)
        .max(days.len())
        .max(1);
    let max_val = days.iter().map(|(_, c)| *c).max().unwrap_or(0).max(1) as f32;
    let chart_h = t.settings.credits_chart;
    let bar_w = t.settings.credits_bar;
    let tick = t.settings.credits_bar_gap;
    let today_idx = days.len().checked_sub(1);
    div()
        .w_full()
        .pt(px(t.settings.credits_air))
        .flex()
        .flex_col()
        .gap(px(t.space.hair))
        .child(
            div()
                .w_full()
                .h(px(chart_h))
                .flex()
                .flex_row()
                .items_end()
                .justify_between()
                .gap(px(t.settings.credits_bar_gap))
                .children((0..slots).map(|i| {
                    let spent = days.get(i).map_or(0, |(_, c)| *c);
                    let is_today = today_idx == Some(i);
                    let (h, color) = if spent == 0 {
                        (tick, pm_shell::kit::ink(t.colors.text, t.ink.edge))
                    } else {
                        let h = (chart_h * spent as f32 / max_val).max(bar_w.min(chart_h));
                        let c = if is_today {
                            rgb(t.colors.accent)
                        } else {
                            rgb(t.colors.secondary)
                        };
                        (h, c)
                    };
                    div()
                        .flex_1()
                        .h_full()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_end()
                        .child(
                            div()
                                .w(px(bar_w))
                                .h(px(h))
                                .rounded(px(t.settings.credits_bar_radius))
                                .bg(color),
                        )
                })),
        )
        .into_any_element()
}

#[inline(never)]
fn render_mod_banner(t: &Tokens, node: &Node, children: Vec<AnyElement>) -> AnyElement {
    let meta = metadata(node);
    let active_name = meta["activeName"]
        .as_str()
        .unwrap_or("Default Powermove")
        .to_owned();
    let active_sub = meta["activeSubtitle"].as_str().unwrap_or("").to_owned();
    let thumb_r = t.radius.nested(t.radius.lg, t.space.md);
    div()
        .w_full()
        .rounded(px(t.radius.lg))
        .bg(rgb(card_bg(t)))
        .border_1()
        .border_color(rgb(t.colors.hairline))
        .px(px(t.space.lg))
        .py(px(t.space.md))
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(t.space.lg))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(t.space.md))
                .child(
                    div()
                        .flex_none()
                        .w(px(t.welcome.sheet_tile))
                        .h(px(t.metrics.inspector_row))
                        .rounded(px(thumb_r))
                        .bg(rgb(t.colors.window))
                        .border_1()
                        .border_color(rgb(t.colors.separator))
                        .p(px(t.space.xs))
                        .flex()
                        .flex_row()
                        .gap(px(t.space.hair))
                        .child(
                            div()
                                .w(px(t.space.lg))
                                .h_full()
                                .rounded(px(t.space.hair))
                                .bg(rgb(t.colors.panel)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .h_full()
                                .rounded(px(t.space.hair))
                                .bg(rgb(t.colors.panel))
                                .flex()
                                .items_end()
                                .p(px(t.space.hair))
                                .child(
                                    div()
                                        .w(px(t.space.lg))
                                        .h(px(t.space.xs))
                                        .rounded_full()
                                        .bg(rgb(t.colors.accent)),
                                ),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .gap(px(t.space.hair))
                        .child(
                            div()
                                .text_size(px(t.text_size.base))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(t.colors.text))
                                .truncate()
                                .child(active_name),
                        )
                        .when(!active_sub.is_empty(), |d| {
                            d.child(
                                div()
                                    .text_size(px(t.typography.minimum))
                                    .text_color(rgb(t.colors.muted))
                                    .truncate()
                                    .child(active_sub),
                            )
                        }),
                ),
        )
        .child(
            div()
                .flex_none()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(t.space.sm))
                .children(children),
        )
        .into_any_element()
}

#[inline(never)]
fn render_mod_grid(t: &Tokens, cards: Vec<AnyElement>) -> AnyElement {
    let mut rows = Vec::new();
    let mut iter = cards.into_iter();
    while let Some(first) = iter.next() {
        let second = iter.next();
        rows.push(
            div()
                .w_full()
                .flex()
                .flex_row()
                .gap(px(t.space.md))
                .child(div().flex_1().min_w(px(0.)).child(first))
                .child(match second {
                    Some(card) => div().flex_1().min_w(px(0.)).child(card),
                    None => div().flex_1().min_w(px(0.)),
                })
                .into_any_element(),
        );
    }
    div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(t.space.md))
        .children(rows)
        .into_any_element()
}

#[inline(never)]
fn render_mod_card(
    view: &SurfaceView,
    id: Id,
    node: &Node,
    window: &mut Window,
    cx: &mut Context<SurfaceView>,
    skip: Option<Id>,
) -> AnyElement {
    let t = view.settings_tokens();
    let surface = &view.publication.surface;
    let meta = metadata(node);
    let title = meta["title"].as_str().unwrap_or("").to_owned();
    let subtitle = meta["subtitle"].as_str().unwrap_or("").to_owned();
    let enabled = meta["enabled"].as_bool().unwrap_or(true);
    let inner_r = t.radius.nested(t.radius.lg, t.space.md);

    let mut open_id = None;
    let mut controls = Vec::new();
    for &cid in &node.children {
        if surface
            .node(cid)
            .is_some_and(|n| settings_layout(n) == "modCardOpen")
        {
            open_id = Some(cid);
        } else if !is_empty_node(surface, cid) {
            controls.push(view.settings_child(cid, window, cx, skip));
        }
    }

    let preview = div()
        .id(("settings-mod-preview", id))
        .relative()
        .w_full()
        .h(px(t.metrics.grade_wheel - t.space.md))
        .rounded(px(inner_r))
        .bg(rgb(t.colors.window))
        .border_1()
        .border_color(rgb(t.colors.hairline))
        .p(px(t.space.md))
        .flex()
        .flex_col()
        .justify_between()
        .when_some(open_id, |d, oid| {
            d.cursor_pointer().on_click(cx.listener(move |v, _, _, cx| {
                v.settings_click(oid, cx);
            }))
        })
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .gap(px(t.space.xs))
                .child(
                    div()
                        .w(px(t.space.xxl))
                        .h(px(t.space.xxl))
                        .rounded(px(t.radius.xs))
                        .bg(rgb(t.colors.panel)),
                )
                .child(
                    div()
                        .flex_1()
                        .h(px(t.space.xxl))
                        .rounded(px(t.radius.xs))
                        .bg(rgb(t.colors.panel)),
                ),
        )
        .child(
            div()
                .w_full()
                .h(px(t.space.lg))
                .rounded(px(t.radius.xs))
                .bg(rgb(t.colors.panel_secondary)),
        )
        .when(!enabled, |d| {
            d.child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded(px(inner_r))
                    .bg(pm_shell::kit::ink(t.colors.window, 0.72))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(t.space.hair))
                    .child(
                        div()
                            .text_size(px(t.typography.minimum))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(t.colors.secondary))
                            .child("Off"),
                    )
                    .child(
                        div()
                            .text_size(px(t.typography.minimum))
                            .text_color(rgb(t.colors.muted))
                            .child("Turn on to preview and apply"),
                    ),
            )
        });

    div()
        .w_full()
        .rounded(px(t.radius.lg))
        .bg(rgb(card_bg(t)))
        .border_1()
        .border_color(rgb(t.colors.hairline))
        .p(px(t.space.md))
        .flex()
        .flex_col()
        .gap(px(t.space.md))
        .child(preview)
        .child(
            div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(t.space.sm))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .gap(px(t.space.hair))
                        .child(
                            div()
                                .text_size(px(t.text_size.base))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(t.colors.text))
                                .truncate()
                                .child(title),
                        )
                        .when(!subtitle.is_empty(), |d| {
                            d.child(
                                div()
                                    .text_size(px(t.typography.minimum))
                                    .text_color(rgb(t.colors.muted))
                                    .truncate()
                                    .child(subtitle),
                            )
                        }),
                )
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(t.space.xs))
                        .children(controls),
                ),
        )
        .into_any_element()
}

#[inline(never)]
fn render_heading_text(view: &SurfaceView, node: &Node, muted: bool) -> AnyElement {
    let t = view.settings_tokens();
    let text = collect_text(&view.publication.surface, node);
    let is_heading = node.props.get("role").and_then(Value::as_str) == Some("heading");
    div()
        .text_size(px(if is_heading {
            t.typography.title
        } else {
            t.text_size.base
        }))
        .font_weight(if is_heading {
            FontWeight::MEDIUM
        } else {
            FontWeight::NORMAL
        })
        .text_color(rgb(if muted { t.colors.muted } else { t.colors.text }))
        .child(text)
        .into_any_element()
}

#[inline(never)]
fn render_error_text(view: &SurfaceView, node: &Node, window: &Window) -> AnyElement {
    let t = view.settings_tokens();
    let text = collect_text(&view.publication.surface, node);
    let has_sym = metadata(node)["symbol"].is_string();
    div()
        .flex()
        .flex_row()
        .items_start()
        .gap(px(t.space.xs))
        .when(has_sym, |d| {
            d.child(
                div()
                    .flex_none()
                    .pt(px(t.space.hair))
                    .child(symbol::symbol(
                        "exclamationmark.triangle.fill",
                        t.metrics.symbol_inline,
                        Weight::Regular,
                        t.colors.danger,
                        window,
                    )),
            )
        })
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_size(px(t.typography.minimum))
                .text_color(rgb(t.colors.danger))
                .child(text),
        )
        .into_any_element()
}

#[inline(never)]
fn render_muted_text(view: &SurfaceView, node: &Node) -> AnyElement {
    let t = view.settings_tokens();
    let text = collect_text(&view.publication.surface, node);
    div()
        .w_full()
        .text_size(px(t.typography.minimum))
        .text_color(rgb(t.colors.muted))
        .child(text)
        .into_any_element()
}

#[inline(never)]
fn render_secondary_text(view: &SurfaceView, node: &Node) -> AnyElement {
    let t = view.settings_tokens();
    let surface = &view.publication.surface;
    let text = collect_text(surface, node);
    let in_shortcut_line = node
        .parent
        .and_then(|p| surface.node(p))
        .and_then(|p| p.parent)
        .and_then(|gp| surface.node(gp))
        .and_then(semantic)
        .is_some_and(|s| s.starts_with("settings.shortcut."));
    if in_shortcut_line && text != "—" && !text.is_empty() {
        return render_keycaps(&text, true, t);
    }
    if text.len() <= 48
        && let Some(tone) = classify_status(&text)
    {
        let in_line = node
            .parent
            .and_then(|p| surface.node(p))
            .is_some_and(|p| settings_layout(p) == "line");
        if in_line {
            return render_status_badge(text, tone, true, t);
        }
    }
    let nowrap = node
        .props
        .get("style")
        .and_then(|s| s.get("whiteSpace"))
        .and_then(Value::as_str)
        == Some("nowrap");
    div()
        .text_size(px(t.typography.minimum))
        .text_color(rgb(t.colors.muted))
        .when(nowrap, |d| d.flex_none().whitespace_nowrap())
        .child(text)
        .into_any_element()
}

#[inline(never)]
fn render_label_text(view: &SurfaceView, node: &Node) -> AnyElement {
    let t = view.settings_tokens();
    let surface = &view.publication.surface;
    let text = collect_text(surface, node);
    let in_line = node
        .parent
        .and_then(|p| surface.node(p))
        .is_some_and(|p| settings_layout(p) == "line");
    if in_line && text.len() <= 48 && let Some(tone) = classify_status(&text) {
        return render_status_badge(text, tone, true, t);
    }
    let nowrap = node
        .props
        .get("style")
        .and_then(|s| s.get("whiteSpace"))
        .and_then(Value::as_str)
        == Some("nowrap");
    div()
        .text_size(px(t.text_size.base))
        .text_color(rgb(t.colors.text))
        .when(nowrap, |d| d.flex_none().whitespace_nowrap())
        .child(text)
        .into_any_element()
}

#[inline(never)]
fn wrap_form_group(t: &Tokens, children: Vec<AnyElement>) -> AnyElement {
    div()
        .w_full()
        .rounded(px(t.radius.lg))
        .bg(rgb(card_bg(t)))
        .border_1()
        .border_color(rgb(t.colors.hairline))
        .overflow_hidden()
        .flex()
        .flex_col()
        .children(join_with_separators(children, t))
        .into_any_element()
}

#[inline(never)]
fn render_progress(t: &Tokens, node: &Node) -> AnyElement {
    let value = node.props.get("aria-valuenow").and_then(Value::as_f64);
    if let Some(progress) = value {
        let frac = progress.clamp(0.0, 1.0) as f32;
        return div()
            .flex_none()
            .w(px(t.settings.progress_width))
            .h(px(t.space.xs))
            .rounded_full()
            .bg(pm_shell::kit::ink(t.colors.text, t.ink.edge))
            .overflow_hidden()
            .child(
                div()
                    .h_full()
                    .w(relative(frac))
                    .rounded_full()
                    .bg(rgb(t.colors.accent)),
            )
            .into_any_element();
    }
    let text = node_label(node).to_owned();
    render_status_badge(
        if text.is_empty() {
            "Checking…".into()
        } else {
            text
        },
        StatusTone::Warning,
        true,
        t,
    )
}

#[inline(never)]
fn render_empty_state(
    view: &SurfaceView,
    node: &Node,
    window: &mut Window,
    cx: &mut Context<SurfaceView>,
    skip: Option<Id>,
) -> AnyElement {
    let t = view.settings_tokens();
    let surface = &view.publication.surface;
    let heading = node_label(node).to_owned();
    let mut explanation = String::new();
    let mut actions: Vec<AnyElement> = Vec::new();
    for &cid in &node.children {
        let Some(cn) = surface.node(cid) else { continue };
        if cn.r#type == "text" {
            let s = collect_text(surface, cn);
            if !s.is_empty() && s != heading {
                explanation = s;
            }
        } else if !is_empty_node(surface, cid) {
            actions.push(view.settings_child(cid, window, cx, skip));
        }
    }
    let lower_heading = heading.to_ascii_lowercase();
    let is_error = lower_heading.contains("couldn");
    let is_extensions = lower_heading.contains("extension");
    let icon = if is_error {
        symbol::symbol(
            "exclamationmark.triangle.fill",
            t.metrics.symbol_toolbar,
            Weight::Regular,
            t.colors.danger,
            window,
        )
    } else if is_extensions {
        section_glyph("extensions")
            .map(|g| glyph_element("empty.extensions", g, t.metrics.symbol_toolbar, t.colors.muted, window))
            .unwrap_or_else(|| {
                symbol::symbol(
                    "magnifyingglass",
                    t.metrics.symbol_toolbar,
                    Weight::Regular,
                    t.colors.muted,
                    window,
                )
            })
    } else {
        symbol::symbol(
            "magnifyingglass",
            t.metrics.symbol_toolbar,
            Weight::Regular,
            t.colors.muted,
            window,
        )
    };
    div()
        .w_full()
        .rounded(px(t.radius.lg))
        .bg(rgb(card_bg(t)))
        .border_1()
        .border_color(rgb(t.colors.hairline))
        .py(px(t.space.section))
        .px(px(t.space.xxl))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(t.space.sm))
        .child(
            div()
                .size(px(t.metrics.inspector_row))
                .rounded(px(t.radius.md))
                .bg(rgb(t.colors.raised))
                .border_1()
                .border_color(rgb(t.colors.hairline))
                .flex()
                .items_center()
                .justify_center()
                .child(icon),
        )
        .child(
            div()
                .text_size(px(t.typography.title))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(t.colors.text))
                .child(heading),
        )
        .when(!explanation.is_empty(), |d| {
            d.child(
                div()
                    .text_size(px(t.typography.body))
                    .text_color(rgb(t.colors.muted))
                    .child(explanation),
            )
        })
        .when(!actions.is_empty(), |d| {
            d.child(div().pt(px(t.space.sm)).children(actions))
        })
        .into_any_element()
}

#[inline(never)]
fn render_secure_field(t: &Tokens, node: &Node) -> AnyElement {
    let disabled = is_disabled(node);
    div()
        .flex_none()
        .w(px(t.settings.secure_width))
        .h(px(t.metrics.control))
        .px(px(t.space.md))
        .rounded(px(t.radius.md))
        .bg(rgb(recessed_bg(t)))
        .border_1()
        .border_color(rgb(t.colors.separator))
        .flex()
        .items_center()
        .when(disabled, |d| d.opacity(0.5))
        .child(
            div()
                .text_size(px(t.typography.body))
                .text_color(rgb(t.colors.faint))
                .child("••••••••"),
        )
        .into_any_element()
}

#[inline(never)]
fn wrap_text_field(
    t: &Tokens,
    is_number: bool,
    field: &Entity<pm_shell::text::TextField>,
) -> AnyElement {
    let width = if is_number {
        t.metrics.settings_number_field
    } else {
        t.metrics.settings_text_field
    };
    div()
        .flex_none()
        .w(px(width))
        .child(field.clone())
        .into_any_element()
}

#[inline(never)]
fn wrap_virtual_list(t: &Tokens, children: Vec<AnyElement>) -> AnyElement {
    div()
        .w_full()
        .flex()
        .flex_col()
        .children(join_with_separators(children, t))
        .into_any_element()
}

#[inline(never)]
fn render_plain_heading(view: &SurfaceView, node: &Node) -> AnyElement {
    let t = view.settings_tokens();
    let text = collect_text(&view.publication.surface, node);
    div()
        .text_size(px(t.typography.title))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgb(t.colors.text))
        .child(text)
        .into_any_element()
}

// ---------------------------------------------------------------------------
// Row layout: leading icon + title/description left, natural-width controls right
// ---------------------------------------------------------------------------

#[inline(never)]
fn render_row(
    view: &SurfaceView,
    node: &Node,
    window: &mut Window,
    cx: &mut Context<SurfaceView>,
    skip: Option<Id>,
) -> AnyElement {
    let t = view.settings_tokens();
    let surface = &view.publication.surface;
    let meta = metadata(node);

    let leading_icon: Option<AnyElement> = if let Some(app_id) = meta["agentApp"].as_str() {
        Some(agent_app_tile(app_id, t, window))
    } else if let Some(letter) = meta["extensionBadge"].as_str() {
        let category = meta["extensionCategory"].as_str().unwrap_or("");
        let hero = meta["extensionHero"].as_bool().unwrap_or(false);
        let (bg, fg) = pm_design::settings::extension_badge(category);
        let side = if hero {
            t.metrics.inspector_row
        } else {
            t.metrics.control
        };
        let radius = if hero {
            t.radius.nested(t.radius.lg, t.space.lg)
        } else {
            t.radius.sm
        };
        Some(
            div()
                .flex_none()
                .size(px(side))
                .rounded(px(radius))
                .bg(rgb(bg))
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(if hero {
                    t.typography.title
                } else {
                    t.typography.minimum
                }))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(fg))
                .child(letter.to_owned())
                .into_any_element(),
        )
    } else {
        None
    };

    let has_extension_badge = meta["extensionBadge"].is_string();
    let mut title_el: Option<AnyElement> = None;
    let mut copy_subs: Vec<AnyElement> = Vec::new();
    let mut trailing: Vec<AnyElement> = Vec::new();
    let mut full_footers: Vec<AnyElement> = Vec::new();

    for &cid in &node.children {
        let Some(child) = surface.node(cid) else {
            continue;
        };
        if is_empty_node(surface, cid) {
            continue;
        }
        let picker = picker_in(surface, child);
        let child_layout = settings_layout(child);
        match child_layout {
            "copy" => {
                for (i, &part_id) in child.children.iter().enumerate() {
                    let Some(part) = surface.node(part_id) else {
                        continue;
                    };
                    if is_empty_node(surface, part_id) {
                        continue;
                    }
                    let part_layout = settings_layout(part);
                    if i == 0 {
                        let txt = collect_text(surface, part);
                        let muted = part_layout == "mutedHeading";
                        title_el = Some(
                            div()
                                .w_full()
                                .text_size(px(t.text_size.base))
                                .text_color(rgb(if muted {
                                    t.colors.muted
                                } else {
                                    t.colors.text
                                }))
                                .child(txt)
                                .into_any_element(),
                        );
                    } else if part_layout == "error" {
                        copy_subs.push(view.settings_child(part_id, window, cx, skip));
                    } else {
                        let txt = collect_text(surface, part);
                        if !txt.is_empty() {
                            if part_layout != "help"
                                && txt.len() <= 64
                                && let Some(tone) = classify_status(&txt)
                            {
                                copy_subs.push(
                                    div()
                                        .w_full()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(t.space.xs))
                                        .child(
                                            div()
                                                .flex_none()
                                                .size(px(t.metrics.status_dot))
                                                .rounded_full()
                                                .bg(rgb(status_color(tone, t))),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w(px(0.))
                                                .text_size(px(t.typography.minimum))
                                                .text_color(rgb(status_color(tone, t)))
                                                .child(txt),
                                        )
                                        .into_any_element(),
                                );
                            } else {
                                copy_subs.push(
                                    div()
                                        .w_full()
                                        .text_size(px(t.typography.minimum))
                                        .text_color(rgb(t.colors.muted))
                                        .child(txt)
                                        .into_any_element(),
                                );
                            }
                        }
                    }
                }
            }
            _ if picker.is_some() => {
                if let Some(pid) = picker {
                    full_footers.push(view.settings_child(pid, window, cx, skip));
                }
            }
            "nameButton" => {
                title_el = Some(view.settings_child(cid, window, cx, skip));
            }
            "meter" | "chart" => {
                full_footers.push(view.settings_child(cid, window, cx, skip));
            }
            "secondary" if has_extension_badge => {
                copy_subs.push(view.settings_child(cid, window, cx, skip));
            }
            "error" if has_extension_badge => {
                copy_subs.push(view.settings_child(cid, window, cx, skip));
            }
            "error" | "secondary" => {
                full_footers.push(view.settings_child(cid, window, cx, skip));
            }
            _ => {
                trailing.push(view.settings_child(cid, window, cx, skip));
            }
        }
    }

    if semantic(node) == Some("settings.row.account.remember")
        && !has_component(surface, node.id, Component::Switch)
    {
        trailing.push(render_disabled_off_switch(t));
    }

    let copy_col = div()
        .flex_1()
        .min_w(px(0.))
        .flex()
        .flex_col()
        .gap(px(t.space.hair))
        .children(title_el)
        .children(copy_subs);

    let main_band = div()
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(t.space.lg))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(t.space.lg))
                .children(leading_icon)
                .child(copy_col),
        )
        .when(!trailing.is_empty(), |d| {
            d.child(
                div()
                    .flex_none()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(t.space.md))
                    .children(trailing),
            )
        });

    div()
        .w_full()
        .min_h(px(t.metrics.export_job_row))
        .px(px(t.space.lg))
        .py(px(t.space.md))
        .flex()
        .flex_col()
        .justify_center()
        .when(!full_footers.is_empty(), |d| d.gap(px(t.space.sm)))
        .child(main_band)
        .children(full_footers)
        .into_any_element()
}

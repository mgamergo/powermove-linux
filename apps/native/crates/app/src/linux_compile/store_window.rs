//! Read-only Linux storefront. No account, installation, or extension
//! runtime is attached to this page.
#[path = "../../../compat-runner/src/store_origin.rs"]
pub(crate) mod store_origin;

use gpui::{prelude::*, *};
use pm_agents::edge::{Chunk, Net, NetRequest};
use pm_services::{
    ServiceError, ServiceErrorCode,
    store::{Method, Request, Response, Shelf, StoreClient, StoreTransport},
    surfaces::store::{
        Catalog, CatalogQuery, CatalogState, KINDS, Listing, SearchWork, kind_label,
    },
};
use pm_shell::text_input::{TextEvent, TextInputKind, TextInputView};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

pub(crate) const READ_ONLY: &str =
    "Browse only. Installing, running and publishing extensions are unavailable on Linux.";

#[derive(Clone)]
pub(crate) struct Services {
    origin: &'static str,
    net: Arc<dyn Net>,
}

impl Services {
    pub fn system(_: pm_kernel::KernelHandle, _: std::path::PathBuf) -> Self {
        #[cfg(not(test))]
        {
            use store_origin::{choose_origin, lane_launch, local_cloud};
            Self {
                origin: choose_origin(local_cloud(), cfg!(debug_assertions), lane_launch()),
                net: Arc::new(pm_agents::edge::ReqwestNet),
            }
        }
        #[cfg(test)]
        {
            Self {
                origin: "https://registry.invalid",
                net: Arc::new(tests::Fixture),
            }
        }
    }

    fn client(self, stop: Arc<AtomicBool>) -> pm_services::Result<StoreClient<Http>> {
        if self.origin == store_origin::OFFLINE_ORIGIN || stop.load(Ordering::Acquire) {
            return Err(ServiceError::message(
                ServiceErrorCode::Offline,
                "Offline Store",
            ));
        }
        StoreClient::new(
            self.origin,
            Http {
                services: self,
                stop,
            },
        )
    }
}

struct Http {
    services: Services,
    stop: Arc<AtomicBool>,
}

impl StoreTransport for Http {
    fn send(&mut self, request: Request, max_bytes: usize) -> pm_services::Result<Response> {
        let origin = url::Url::parse(self.services.origin)?;
        if request.method != Method::Get
            || request.body.is_some()
            || request.url.origin() != origin.origin()
            || !request.url.username().is_empty()
            || request.url.password().is_some()
            || !matches!(
                request.url.path(),
                "/v1/store/extensions" | "/v1/store/browse"
            )
        {
            return Err(ServiceError::message(
                ServiceErrorCode::PermissionDenied,
                "Not a public Store metadata request",
            ));
        }
        // ReqwestNet rejects all redirects. Never surface transport diagnostics
        // (which can include the search URL) in the UI or logs.
        let mut response = Response {
            status: 0,
            body: Vec::new(),
        };
        let mut code = ServiceErrorCode::Offline;
        let headers = [(
            "X-Powermove-Client".to_owned(),
            concat!("desktop/", env!("CARGO_PKG_VERSION")).to_owned(),
        )];
        let request = NetRequest {
            method: "GET",
            url: request.url.as_str(),
            headers: &headers,
            body: &[],
        };
        self.services
            .net
            .stream(&request, &self.stop, &mut |chunk| {
                match chunk {
                    Chunk::Status(status) => response.status = status,
                    Chunk::Data(bytes)
                        if bytes.len() <= max_bytes.saturating_sub(response.body.len()) =>
                    {
                        response.body.extend_from_slice(bytes)
                    }
                    Chunk::Data(_) => {
                        code = ServiceErrorCode::TooLarge;
                        return Err("Store response too large".into());
                    }
                }
                Ok(())
            })
            .map_err(|_| ServiceError::message(code, "Store metadata unavailable"))?;
        Ok(response)
    }
}

pub(crate) struct StoreWindow {
    services: Services,
    tokens: pm_design::Tokens,
    pub focus: FocusHandle,
    pub embedded: bool,
    pub slot_owner: Option<WeakEntity<crate::session::Controller>>,
    search: Option<Entity<TextInputView>>,
    browse: CatalogState,
    shelves: Vec<Shelf>,
    catalog: Catalog,
    query: String,
    kind: Option<&'static str>,
    selected: Option<Listing>,
    notice: Option<&'static str>,
    scroll: ScrollHandle,
    stop: Arc<AtomicBool>,
}

impl Drop for StoreWindow {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

fn kind_icon(kind: &str) -> &'static str {
    match kind {
        "effects" => "wand.and.stars",
        "transitions" => "arrow.right.and.line.vertical.and.arrow.left",
        "panels" => "square.grid.2x2",
        "themes" => "circle.lefthalf.filled",
        "commands" => "chevron.left.forwardslash.chevron.right",
        "layers" => "square.stack.3d.up",
        "tools" => "pencil",
        _ => "basket.fill",
    }
}

impl StoreWindow {
    pub fn new(services: Services, tokens: pm_design::Tokens, cx: &mut Context<Self>) -> Self {
        Self {
            services,
            tokens,
            focus: cx.focus_handle(),
            embedded: false,
            slot_owner: None,
            search: None,
            browse: CatalogState::Idle,
            shelves: Vec::new(),
            catalog: Catalog::default(),
            query: String::new(),
            kind: None,
            selected: None,
            notice: None,
            scroll: ScrollHandle::new(),
            stop: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn attach_search(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| {
            let mut field = TextInputView::with_kind(
                TextInputKind::DenseText,
                "Search extensions",
                String::new(),
                self.tokens.clone(),
                cx,
            );
            field.set_placeholder("Search extensions");
            field.set_fill(false);
            field
        });
        cx.subscribe(&input, |store, _, event: &TextEvent, cx| match event {
            TextEvent::Submitted(text) => store.submit(text.clone(), store.kind, cx),
            TextEvent::Cancelled => store.reset(cx),
            _ => {}
        })
        .detach();
        self.search = Some(input);
        self.load_shelves(cx);
    }

    pub fn set_tokens(&mut self, tokens: pm_design::Tokens, cx: &mut Context<Self>) {
        if self.tokens != tokens {
            if let Some(input) = &self.search {
                input.update(cx, |field, cx| {
                    field.tokens = tokens.clone();
                    cx.notify();
                });
            }
            self.tokens = tokens;
            cx.notify();
        }
    }

    pub fn show_made_library(&mut self, cx: &mut Context<Self>) {
        self.notice = Some("Publishing extensions is unavailable on Linux.");
        cx.notify();
    }

    pub fn returned(&mut self, _cx: &mut Context<Self>) {}

    fn cancel(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.stop = Arc::new(AtomicBool::new(false));
        if self.browse == CatalogState::Loading {
            self.browse = CatalogState::Idle;
        }
    }

    fn load_shelves(&mut self, cx: &mut Context<Self>) {
        self.cancel();
        self.browse = CatalogState::Loading;
        let services = self.services.clone();
        let stop = self.stop.clone();
        cx.spawn(async move |this, cx| {
            let worker_stop = stop.clone();
            let result = cx
                .background_executor()
                .spawn(async move { services.client(worker_stop)?.browse() })
                .await;
            let _ = this.update(cx, |store, cx| {
                if stop.load(Ordering::Acquire) {
                    return;
                }
                store.browse = match result {
                    Ok(shelves) => {
                        store.shelves = shelves;
                        CatalogState::Ready
                    }
                    Err(error) => CatalogState::Failed(error.code),
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn search_page(&mut self, work: SearchWork, cx: &mut Context<Self>) {
        let services = self.services.clone();
        let stop = self.stop.clone();
        cx.spawn(async move |this, cx| {
            let reply = cx
                .background_executor()
                .spawn(async move {
                    match services.client(stop) {
                        Ok(mut client) => work.run(&mut client),
                        Err(error) => work.fail(error),
                    }
                })
                .await;
            let _ = this.update(cx, |store, cx| {
                if store.catalog.receive(reply) {
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn reset(&mut self, cx: &mut Context<Self>) {
        self.selected = None;
        if let Some(input) = &self.search {
            input.update(cx, |field, cx| field.set_value("", cx));
        }
        self.submit(String::new(), None, cx);
    }

    pub(crate) fn submit(
        &mut self,
        text: String,
        kind: Option<&'static str>,
        cx: &mut Context<Self>,
    ) {
        let text = text.trim();
        if text.encode_utf16().count() > 120 {
            self.notice = Some("Search is limited to 120 characters.");
            cx.notify();
            return;
        }
        self.cancel();
        self.notice = None;
        self.selected = None;
        self.query = text.into();
        self.kind = kind;
        self.scroll.set_offset(Point::default());
        if self.is_browsing() {
            if self.browse != CatalogState::Ready {
                self.load_shelves(cx);
            }
            cx.notify();
        } else {
            let query = CatalogQuery {
                text: (!text.is_empty()).then(|| text.to_owned()),
                category: kind.map(str::to_owned),
            };
            if let Ok(work) = self.catalog.search_sorted(query, None) {
                self.search_page(work, cx);
            }
        }
    }

    fn is_browsing(&self) -> bool {
        self.query.is_empty() && self.kind.is_none()
    }

    fn retry(&mut self, cx: &mut Context<Self>) {
        if !self.is_browsing()
            && self.catalog.state != CatalogState::Loading
            && let Some(work) = self.catalog.more()
        {
            self.search_page(work, cx);
        } else if self.catalog.state != CatalogState::Loading {
            self.submit(self.query.clone(), self.kind, cx);
        }
    }

    fn load_more(&mut self, cx: &mut Context<Self>) {
        if !self.is_browsing()
            && self.catalog.state == CatalogState::Ready
            && let Some(work) = self.catalog.more()
        {
            self.search_page(work, cx);
        }
    }

    fn button(&self, id: &'static str, label: &'static str, disabled: bool) -> Stateful<Div> {
        let t = &self.tokens;
        let hover = t.colors.hover;
        div()
            .id(id)
            .role(Role::Button)
            .aria_label(label)
            .aria_disabled(disabled)
            .flex_none()
            .h(px(t.metrics.control))
            .px(px(t.space.lg))
            .flex()
            .items_center()
            .justify_center()
            .whitespace_nowrap()
            .rounded(px(t.metrics.control_radius))
            .bg(rgb(if disabled {
                t.colors.fill
            } else {
                t.colors.raised
            }))
            .border_1()
            .border_color(rgb(if disabled {
                t.colors.hairline
            } else {
                t.colors.separator
            }))
            .text_size(px(t.typography.label))
            .font_weight(FontWeight(t.typography.medium_weight))
            .text_color(rgb(if disabled {
                t.colors.muted
            } else {
                t.colors.text
            }))
            .when(!disabled, |d| {
                d.cursor_pointer().hover_style(move |s| s.bg(rgb(hover)))
            })
            .when(disabled, |d| d.opacity(0.6))
            .child(label)
    }

    fn card(
        &self,
        index: usize,
        listing: Listing,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let t = &self.tokens;
        let hover = t.colors.hover;
        let version = listing
            .latest
            .as_ref()
            .map(|(_, version, _, _)| format!(" · v{version}"))
            .unwrap_or_default();
        let detail = format!(
            "{} · @{}{}",
            kind_label(&listing.category),
            listing.handle,
            version
        );
        let name = if listing.name.is_empty() {
            listing.slug.clone()
        } else {
            listing.name.clone()
        };
        let icon = kind_icon(&listing.category);
        let chosen = listing.clone();
        div()
            .id(SharedString::from(format!("store-card-{}-{}", listing.slug, index)))
            .role(Role::Button)
            .aria_label(format!("{name}, {detail}"))
            .cursor_pointer()
            .flex_1()
            .min_w(px(260.))
            .max_w(px(420.))
            .p(px(t.space.lg))
            .flex()
            .flex_col()
            .gap(px(t.space.md))
            .rounded(px(t.radius.lg))
            .bg(rgb(t.colors.fill))
            .border_1()
            .border_color(rgb(t.colors.hairline))
            .hover_style(move |style| style.bg(rgb(hover)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(t.space.md))
                    .child(
                        div()
                            .flex_none()
                            .size(px(t.metrics.form_row))
                            .rounded(px(t.radius.md))
                            .bg(rgb(t.colors.raised))
                            .border_1()
                            .border_color(rgb(t.colors.hairline))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(pm_shell::symbol::symbol(
                                icon,
                                t.metrics.symbol_panel,
                                pm_shell::symbol::Weight::Medium,
                                t.colors.secondary,
                                window,
                            )),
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
                                    .truncate()
                                    .text_size(px(t.typography.reading))
                                    .font_weight(FontWeight(t.typography.medium_weight))
                                    .text_color(rgb(t.colors.text))
                                    .child(name),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(t.typography.minimum))
                                    .text_color(rgb(t.colors.muted))
                                    .child(detail),
                            ),
                    ),
            )
            .when(!listing.tagline.is_empty(), |card| {
                card.child(
                    div()
                        .text_size(px(t.typography.body))
                        .text_color(rgb(t.colors.secondary))
                        .child(listing.tagline),
                )
            })
            .on_click(cx.listener(move |store, _, _, cx| {
                store.selected = Some(chosen.clone());
                cx.notify();
            }))
    }

    fn detail_view(
        &self,
        listing: &Listing,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let t = &self.tokens;
        let name = if listing.name.is_empty() {
            listing.slug.clone()
        } else {
            listing.name.clone()
        };
        let version = listing
            .latest
            .as_ref()
            .map(|(_, v, _, _)| format!("v{v}"))
            .unwrap_or_else(|| "—".into());
        let fact_row = |label: &'static str, value: String| {
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(t.space.md))
                .min_h(px(t.metrics.form_row))
                .px(px(t.space.lg))
                .child(
                    div()
                        .text_size(px(t.typography.body))
                        .text_color(rgb(t.colors.secondary))
                        .child(label),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(px(t.typography.body))
                        .text_color(rgb(t.colors.text))
                        .child(value),
                )
        };
        let divider = || {
            div()
                .h(px(t.metrics.border))
                .mx(px(t.space.lg))
                .bg(rgb(t.colors.hairline))
        };
        div()
            .flex()
            .flex_col()
            .gap(px(t.space.xl))
            .max_w(px(t.metrics.settings_column))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(t.space.lg))
                    .p(px(t.space.xl))
                    .rounded(px(t.radius.lg))
                    .bg(rgb(t.colors.fill))
                    .border_1()
                    .border_color(rgb(t.colors.hairline))
                    .child(
                        div()
                            .flex_none()
                            .size(px(t.metrics.row * 2.))
                            .rounded(px(t.radius.lg))
                            .bg(rgb(t.colors.raised))
                            .border_1()
                            .border_color(rgb(t.colors.hairline))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(pm_shell::symbol::symbol(
                                kind_icon(&listing.category),
                                t.metrics.symbol_action,
                                pm_shell::symbol::Weight::Medium,
                                t.colors.secondary,
                                window,
                            )),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .gap(px(t.space.xs))
                            .child(
                                div()
                                    .text_size(px(t.typography.heading))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(t.colors.text))
                                    .child(name),
                            )
                            .child(
                                div()
                                    .text_size(px(t.typography.minimum))
                                    .text_color(rgb(t.colors.muted))
                                    .child(format!(
                                        "by @{} · {}",
                                        listing.handle,
                                        kind_label(&listing.category)
                                    )),
                            )
                            .when(!listing.tagline.is_empty(), |d| {
                                d.child(
                                    div()
                                        .text_size(px(t.typography.reading))
                                        .text_color(rgb(t.colors.secondary))
                                        .child(listing.tagline.clone()),
                                )
                            }),
                    )
                    .child(self.button("store-detail-install", "Unavailable on Linux", true)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(t.space.sm))
                    .child(
                        div()
                            .px(px(t.space.lg))
                            .text_size(px(t.typography.label))
                            .font_weight(FontWeight(t.typography.medium_weight))
                            .text_color(rgb(t.colors.secondary))
                            .child("Details"),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .rounded(px(t.radius.lg))
                            .bg(rgb(t.colors.fill))
                            .border_1()
                            .border_color(rgb(t.colors.hairline))
                            .child(fact_row("Made by", format!("@{}", listing.handle)))
                            .child(divider())
                            .child(fact_row("Category", kind_label(&listing.category).to_owned()))
                            .child(divider())
                            .child(fact_row("Version", version))
                            .child(divider())
                            .child(fact_row("Identifier", listing.slug.clone())),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(t.space.md))
                    .child(self.button("store-detail-back", "Back to Store", false).on_click(
                        cx.listener(|store, _, _, cx| {
                            store.selected = None;
                            cx.notify();
                        }),
                    ))
                    .child(
                        div()
                            .text_size(px(t.typography.minimum))
                            .text_color(rgb(t.colors.muted))
                            .child(READ_ONLY),
                    ),
            )
    }

    #[cfg(test)]
    pub(crate) fn names(&self) -> Vec<String> {
        let names = |items: &[serde_json::Value]| {
            items
                .iter()
                .filter_map(Listing::from_value)
                .map(|item| item.name)
                .collect::<Vec<_>>()
        };
        if self.is_browsing() {
            self.shelves.iter().flat_map(|s| names(&s.items)).collect()
        } else {
            names(&self.catalog.items)
        }
    }
}

impl Render for StoreWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = &self.tokens;
        let hover = t.colors.hover;
        let state = if self.is_browsing() {
            &self.browse
        } else {
            &self.catalog.state
        };

        let nav_row = |id: &'static str,
                       icon: &'static str,
                       label: &'static str,
                       active: bool,
                       on_pick: Option<&'static str>,
                       cx: &mut Context<Self>| {
            div()
                .id(id)
                .role(Role::Button)
                .aria_label(label)
                .aria_selected(active)
                .flex_none()
                .h(px(t.settings.sidebar_row))
                .px(px(t.space.md))
                .flex()
                .items_center()
                .gap(px(t.space.md))
                .rounded(px(t.radius.sm))
                .cursor_pointer()
                .when(active, |d| d.bg(rgb(t.colors.selected_fill)))
                .when(!active, |d| d.hover_style(move |s| s.bg(rgb(hover))))
                .child(pm_shell::symbol::symbol(
                    icon,
                    t.metrics.symbol_panel,
                    pm_shell::symbol::Weight::Regular,
                    if active {
                        t.colors.text
                    } else {
                        t.colors.secondary
                    },
                    window,
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .truncate()
                        .text_size(px(t.typography.body))
                        .font_weight(FontWeight(if active {
                            t.typography.medium_weight
                        } else {
                            t.typography.regular_weight
                        }))
                        .text_color(rgb(if active {
                            t.colors.text
                        } else {
                            t.colors.secondary
                        }))
                        .child(label),
                )
                .on_click(cx.listener(move |v, _, _, cx| match on_pick {
                    None => v.reset(cx),
                    Some(kind) => {
                        let text = v
                            .search
                            .as_ref()
                            .map(|field| field.read(cx).editing_text())
                            .unwrap_or_default();
                        v.submit(text, Some(kind), cx);
                    }
                }))
        };

        let search_well = div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(t.space.sm))
            .h(px(t.metrics.control))
            .px(px(t.space.md))
            .rounded(px(t.metrics.control_radius))
            .bg(rgb(t.colors.field))
            .border_1()
            .border_color(rgb(t.colors.hairline))
            .child(pm_shell::symbol::symbol(
                "magnifyingglass",
                t.metrics.symbol_inline,
                pm_shell::symbol::Weight::Medium,
                t.colors.muted,
                window,
            ))
            .child(div().flex_1().min_w(px(0.)).h_full().children(self.search.clone()));

        let sidebar = div()
            .flex_none()
            .w(px(t.settings.sidebar))
            .h_full()
            .flex()
            .flex_col()
            .gap(px(t.space.sm))
            .p(px(t.space.lg))
            .bg(rgb(t.colors.window))
            .border_r_1()
            .border_color(rgb(t.colors.separator))
            .child(search_well)
            .child(
                div()
                    .flex_none()
                    .px(px(t.space.md))
                    .pt(px(t.space.sm))
                    .text_size(px(t.typography.minimum))
                    .font_weight(FontWeight(t.typography.medium_weight))
                    .text_color(rgb(t.colors.muted))
                    .child("Discover"),
            )
            .child(nav_row(
                "browse",
                "basket.fill",
                "Browse",
                self.is_browsing() && self.selected.is_none(),
                None,
                cx,
            ))
            .child(
                div()
                    .flex_none()
                    .px(px(t.space.md))
                    .pt(px(t.space.sm))
                    .text_size(px(t.typography.minimum))
                    .font_weight(FontWeight(t.typography.medium_weight))
                    .text_color(rgb(t.colors.muted))
                    .child("Categories"),
            )
            .children(KINDS.into_iter().map(|(id, label)| {
                nav_row(
                    id,
                    kind_icon(id),
                    label,
                    self.kind == Some(id) && self.selected.is_none(),
                    Some(id),
                    cx,
                )
            }))
            .child(div().flex_1())
            .child(
                div()
                    .flex_none()
                    .p(px(t.space.md))
                    .rounded(px(t.radius.md))
                    .bg(rgb(t.colors.fill))
                    .border_1()
                    .border_color(rgb(t.colors.hairline))
                    .text_size(px(t.typography.minimum))
                    .text_color(rgb(t.colors.muted))
                    .child(READ_ONLY),
            );

        let page_title = if let Some(listing) = &self.selected {
            if listing.name.is_empty() {
                listing.slug.clone()
            } else {
                listing.name.clone()
            }
        } else if !self.query.is_empty() {
            format!("Results for “{}”", self.query)
        } else if let Some(kind) = self.kind {
            kind_label(kind).to_owned()
        } else {
            "Store".to_owned()
        };

        let header = div()
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(t.space.md))
            .px(px(t.space.xxl))
            .pt(px(t.space.xl))
            .pb(px(t.space.md))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(t.space.md))
                    .when(self.selected.is_some(), |row| {
                        row.child(
                            div()
                                .id("store-back")
                                .role(Role::Button)
                                .aria_label("Back")
                                .cursor_pointer()
                                .size(px(t.metrics.control))
                                .rounded(px(t.metrics.control_radius))
                                .bg(rgb(t.colors.raised))
                                .border_1()
                                .border_color(rgb(t.colors.hairline))
                                .flex()
                                .items_center()
                                .justify_center()
                                .hover_style(move |s| s.bg(rgb(hover)))
                                .child(pm_shell::symbol::symbol(
                                    "chevron.left",
                                    t.metrics.symbol_inline,
                                    pm_shell::symbol::Weight::Medium,
                                    t.colors.text,
                                    window,
                                ))
                                .on_click(cx.listener(|v, _, _, cx| {
                                    v.selected = None;
                                    cx.notify();
                                })),
                        )
                    })
                    .child(
                        div()
                            .text_size(px(t.typography.heading))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(t.colors.text))
                            .child(page_title),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(t.space.md))
                    .child(
                        self.button("search", "Search", false)
                            .on_click(cx.listener(|v, _, _, cx| {
                                if let Some(field) = &v.search {
                                    let text = field.read(cx).editing_text();
                                    v.submit(text, v.kind, cx);
                                }
                            })),
                    )
                    .when(self.embedded, |row| {
                        row.child(
                            div()
                                .id("store-close")
                                .role(Role::Button)
                                .aria_label("Close Store")
                                .cursor_pointer()
                                .size(px(t.metrics.control))
                                .rounded(px(t.metrics.control_radius))
                                .flex()
                                .items_center()
                                .justify_center()
                                .hover_style(move |s| s.bg(rgb(hover)))
                                .child(pm_shell::symbol::symbol(
                                    "xmark",
                                    t.metrics.symbol_inline,
                                    pm_shell::symbol::Weight::Medium,
                                    t.colors.secondary,
                                    window,
                                ))
                                .on_click(cx.listener(|v, _, _, cx| {
                                    if let Some(owner) =
                                        v.slot_owner.as_ref().and_then(|o| o.upgrade())
                                    {
                                        owner.update(cx, |c, cx| c.close_tab_page("store", cx));
                                    }
                                })),
                        )
                    }),
            );

        let mut content = div()
            .id("store-results")
            .flex_1()
            .min_h(px(0.))
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .px(px(t.space.xxl))
            .pb(px(t.space.xxl))
            .gap(px(t.space.xl));

        if let Some(notice) = self.notice {
            content = content.child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(t.space.md))
                    .px(px(t.space.lg))
                    .py(px(t.space.md))
                    .rounded(px(t.radius.md))
                    .bg(rgb(t.colors.fill))
                    .border_1()
                    .border_color(rgb(t.colors.hairline))
                    .child(pm_shell::symbol::symbol(
                        "exclamationmark.triangle.fill",
                        t.metrics.symbol_panel,
                        pm_shell::symbol::Weight::Medium,
                        t.colors.warning,
                        window,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .text_size(px(t.typography.body))
                            .text_color(rgb(t.colors.text))
                            .child(notice),
                    ),
            );
        }

        if let Some(listing) = self.selected.clone() {
            content = content.child(self.detail_view(&listing, window, cx));
        } else {
            let mut empty = true;
            if self.is_browsing() {
                for shelf in self.shelves.iter().filter(|s| !s.items.is_empty()) {
                    empty = false;
                    let listings: Vec<Listing> = shelf
                        .items
                        .iter()
                        .filter_map(Listing::from_value)
                        .collect();
                    content = content.child(
                        div()
                            .flex_none()
                            .flex()
                            .flex_col()
                            .gap(px(t.space.md))
                            .child(
                                div()
                                    .flex()
                                    .items_baseline()
                                    .gap(px(t.space.md))
                                    .child(
                                        div()
                                            .text_size(px(t.typography.title))
                                            .font_weight(FontWeight(t.typography.medium_weight))
                                            .text_color(rgb(t.colors.text))
                                            .child(shelf.title.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(t.typography.minimum))
                                            .text_color(rgb(t.colors.muted))
                                            .child(listings.len().to_string()),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap(px(t.space.lg))
                                    .children(listings.into_iter().enumerate().map(|(i, item)| {
                                        self.card(i, item, window, cx)
                                    })),
                            ),
                    );
                }
            } else {
                let listings: Vec<Listing> = self
                    .catalog
                    .items
                    .iter()
                    .filter_map(Listing::from_value)
                    .collect();
                empty = listings.is_empty();
                if !empty {
                    content = content.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(t.space.lg))
                            .children(
                                listings
                                    .into_iter()
                                    .enumerate()
                                    .map(|(i, item)| self.card(i, item, window, cx)),
                            ),
                    );
                }
            }

            let empty_state = match state {
                CatalogState::Idle | CatalogState::Loading if empty => Some((
                    "basket.fill",
                    "Loading Extensions…",
                    "Fetching the latest catalog from the Store.",
                    None,
                )),
                CatalogState::Ready if empty => Some((
                    "magnifyingglass",
                    "No Extensions Found",
                    "Try a different search term or browse another category.",
                    Some("Browse All"),
                )),
                CatalogState::Failed(_)
                    if self.services.origin == store_origin::OFFLINE_ORIGIN =>
                {
                    Some((
                        "basket.fill",
                        "Store Offline",
                        "This development or isolated build uses an offline Store.",
                        Some("Retry"),
                    ))
                }
                CatalogState::Failed(ServiceErrorCode::Offline) => Some((
                    "exclamationmark.triangle.fill",
                    "Can’t Reach the Store",
                    "Couldn’t reach the Store. Check your connection and try again.",
                    Some("Retry"),
                )),
                CatalogState::Failed(
                    ServiceErrorCode::InvalidData | ServiceErrorCode::TooLarge,
                ) => Some((
                    "exclamationmark.triangle.fill",
                    "Store Data Unavailable",
                    "The Store returned invalid catalog data. Please try again later.",
                    Some("Retry"),
                )),
                CatalogState::Failed(_) => Some((
                    "exclamationmark.triangle.fill",
                    "Couldn’t Load the Store",
                    "Couldn’t load the Store. Please try again later.",
                    Some("Retry"),
                )),
                _ => None,
            };

            if let Some((icon, title, detail, action_label)) = empty_state {
                let is_browse = action_label == Some("Browse All");
                content = content.child(
                    div()
                        .flex_1()
                        .min_h(px(220.))
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap(px(t.space.sm))
                        .p(px(t.space.xxl))
                        .child(pm_shell::symbol::symbol(
                            icon,
                            t.metrics.symbol_action,
                            pm_shell::symbol::Weight::Regular,
                            t.colors.muted,
                            window,
                        ))
                        .child(
                            div()
                                .text_size(px(t.typography.title))
                                .font_weight(FontWeight(t.typography.medium_weight))
                                .text_color(rgb(t.colors.text))
                                .child(title),
                        )
                        .child(
                            div()
                                .max_w(px(340.))
                                .text_center()
                                .text_size(px(t.typography.minimum))
                                .text_color(rgb(t.colors.muted))
                                .child(detail),
                        )
                        .when_some(action_label, |d, label| {
                            d.child(
                                self.button("more", label, false)
                                    .mt(px(t.space.sm))
                                    .on_click(cx.listener(move |v, _, _, cx| {
                                        if is_browse {
                                            v.reset(cx);
                                        } else {
                                            v.retry(cx);
                                        }
                                    })),
                            )
                        }),
                );
            } else if !self.is_browsing() && self.catalog.next_cursor.is_some() {
                if self.catalog.state == CatalogState::Ready {
                    content = content.child(
                        div().flex().justify_start().child(
                            self.button("more", "Load More", false)
                                .on_click(cx.listener(|v, _, _, cx| v.load_more(cx))),
                        ),
                    );
                } else if self.catalog.state == CatalogState::Loading {
                    content = content.child(
                        div()
                            .id("store-loading-more")
                            .flex()
                            .items_center()
                            .h(px(t.metrics.control))
                            .text_size(px(t.typography.minimum))
                            .text_color(rgb(t.colors.muted))
                            .child("Loading more…"),
                    );
                }
            }
        }

        div()
            .id("linux-store")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|v, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    if v.selected.is_some() {
                        v.selected = None;
                        cx.notify();
                    } else if v.embedded
                        && let Some(owner) = v.slot_owner.as_ref().and_then(|o| o.upgrade())
                    {
                        owner.update(cx, |c, cx| c.close_tab_page("store", cx));
                    }
                }
            }))
            .size_full()
            .flex()
            .flex_row()
            .bg(rgb(t.colors.panel))
            .font_family(pm_design::TEXT_FONT)
            .text_size(px(t.typography.body))
            .text_color(rgb(t.colors.text))
            .child(sidebar)
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .h_full()
                    .flex()
                    .flex_col()
                    .child(header)
                    .child(content),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Arc, AtomicBool, Catalog, CatalogQuery, Chunk, Http, Method, Net, NetRequest, Request,
        ServiceErrorCode, Services, StoreTransport, store_origin,
    };
    use serde_json::json;

    /// Also installed for the controller tests so even a release-mode test
    /// binary never contacts the registry.
    #[derive(Debug)]
    pub(super) struct Fixture;
    impl Net for Fixture {
        fn stream(
            &self,
            request: &NetRequest<'_>,
            _: &AtomicBool,
            on: &mut dyn FnMut(Chunk<'_>) -> Result<(), String>,
        ) -> Result<(), String> {
            assert_eq!(request.method, "GET");
            assert!(request.body.is_empty());
            assert_eq!(request.headers.len(), 1);
            assert_eq!(request.headers[0].0, "X-Powermove-Client");
            let url = url::Url::parse(request.url).unwrap();
            assert_eq!(url.host_str(), Some("registry.invalid"));
            let listing = |name: &str| {
                json!({
                    "repoId":"aaaaaaaa-1234-1234-1234-aaaaaaaaaaaa",
                    "owner":{"handle":"fixture"}, "slug":"test-effect",
                    "category":"effects", "name":name, "tagline":"Local fixture"
                })
            };
            let reply = match url.path() {
                "/v1/store/browse" => {
                    json!({"sections":[{"id":"picks","title":"Picks","items":[listing("Featured")]}]})
                }
                "/v1/store/extensions" => {
                    let query: std::collections::HashMap<_, _> = url.query_pairs().collect();
                    if query.contains_key("cursor") {
                        assert_eq!(query["cursor"], "page-2");
                        json!({"items":[listing("More")],"nextCursor":null})
                    } else {
                        assert_eq!(query["q"], "Glow & light");
                        assert_eq!(query["category"], "effects");
                        json!({"items":[listing("Glow")],"nextCursor":"page-2"})
                    }
                }
                other => panic!("unexpected Store request {other}"),
            };
            on(Chunk::Status(200))?;
            let body = serde_json::to_vec(&reply).unwrap();
            for chunk in body.chunks(17) {
                on(Chunk::Data(chunk))?;
            }
            Ok(())
        }
    }

    fn services() -> Services {
        Services {
            origin: "https://registry.invalid",
            net: Arc::new(Fixture),
        }
    }

    #[test]
    fn public_store_browse_and_search_use_read_only_metadata() {
        let mut client = services().client(Arc::new(AtomicBool::new(false))).unwrap();
        let shelves = client.browse().unwrap();
        assert_eq!(shelves[0].items[0]["name"], "Featured");
        let mut catalog = Catalog::default();
        let query = CatalogQuery {
            text: Some("Glow & light".into()),
            category: Some("effects".into()),
        };
        let first = catalog.search(query.clone()).unwrap();
        let second = catalog.search(query).unwrap();
        assert!(!catalog.receive(first.run(&mut client)));
        assert!(catalog.receive(second.run(&mut client)));
        let work = catalog.more().unwrap();
        assert!(catalog.receive(work.run(&mut client)));
        assert_eq!(catalog.items[1]["name"], "More");
        assert!(catalog.more().is_none());
    }

    #[test]
    fn linux_store_rejects_unrelated_routes_mutations_and_oversized_responses() {
        let mut http = Http {
            services: services(),
            stop: Arc::new(AtomicBool::new(false)),
        };
        for (method, url, code) in [
            (
                Method::PostVersions,
                "https://registry.invalid/v1/store/extensions",
                ServiceErrorCode::PermissionDenied,
            ),
            (
                Method::Get,
                "https://elsewhere.invalid/v1/store/extensions",
                ServiceErrorCode::PermissionDenied,
            ),
            (
                Method::Get,
                "https://registry.invalid/v1/account",
                ServiceErrorCode::PermissionDenied,
            ),
            (
                Method::Get,
                "https://registry.invalid/v1/store/browse",
                ServiceErrorCode::TooLarge,
            ),
        ] {
            let request = Request {
                method,
                url: url.parse().unwrap(),
                body: None,
            };
            assert_eq!(http.send(request, 20).err().unwrap().code, code);
        }
    }

    #[test]
    fn development_and_lane_launches_are_offline_without_a_fixture() {
        use store_origin::{OFFLINE_ORIGIN, ORIGIN, choose_origin};
        assert_eq!(choose_origin(None, true, false), OFFLINE_ORIGIN);
        assert_eq!(choose_origin(None, false, true), OFFLINE_ORIGIN);
        assert_eq!(choose_origin(None, false, false), ORIGIN);
    }
}

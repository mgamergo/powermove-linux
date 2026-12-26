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
use pm_shell::text::{TextEvent, TextField, TextKind};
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
    search: Option<Entity<TextField>>,
    browse: CatalogState,
    shelves: Vec<Shelf>,
    catalog: Catalog,
    query: String,
    kind: Option<&'static str>,
    notice: Option<&'static str>,
    scroll: ScrollHandle,
    stop: Arc<AtomicBool>,
}

impl Drop for StoreWindow {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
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
            notice: None,
            scroll: ScrollHandle::new(),
            stop: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn attach_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| {
            let mut field = TextField::new(
                TextKind::Primary,
                "Search extensions",
                "",
                self.tokens.clone(),
                window,
                cx,
            );
            field.set_placeholder("Search extensions");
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
                    field.set_tokens(tokens.clone());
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
            && let Some(work) = self.catalog.more()
        {
            self.search_page(work, cx);
        } else {
            self.submit(self.query.clone(), self.kind, cx);
        }
    }

    fn button(&self, id: &'static str, label: &'static str, active: bool) -> Stateful<Div> {
        let t = &self.tokens;
        let hover = t.colors.hover;
        div()
            .id(id)
            .cursor_pointer()
            .flex_none()
            .px(px(t.space.sm))
            .py(px(t.space.xs))
            .rounded(px(t.radius.sm))
            .bg(rgb(if active {
                t.colors.selected_fill
            } else {
                t.colors.raised
            }))
            .text_color(rgb(if active {
                t.colors.selected_text
            } else {
                t.colors.text
            }))
            .hover_style(move |style| style.bg(rgb(hover)))
            .child(label)
    }

    fn row(&self, listing: Listing) -> Div {
        let t = &self.tokens;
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
            listing.slug
        } else {
            listing.name
        };
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(t.space.xs))
            .py(px(t.space.md))
            .border_b_1()
            .border_color(rgb(t.colors.hairline))
            .child(
                div()
                    .flex()
                    .gap(px(t.space.sm))
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(name),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_color(rgb(t.colors.muted))
                            .child(detail),
                    ),
            )
            .when(!listing.tagline.is_empty(), |row| {
                row.child(
                    div()
                        .text_color(rgb(t.colors.secondary))
                        .child(listing.tagline),
                )
            })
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
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = &self.tokens;
        let state = if self.is_browsing() {
            &self.browse
        } else {
            &self.catalog.state
        };
        let mut body = div()
            .id("store-results")
            .flex_1()
            .min_h(px(0.))
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .track_scroll(&self.scroll);
        let mut empty = true;
        if self.is_browsing() {
            for shelf in self.shelves.iter().filter(|s| !s.items.is_empty()) {
                empty = false;
                body = body
                    .child(
                        div()
                            .mt(px(t.space.lg))
                            .flex_none()
                            .text_size(px(t.typography.heading))
                            .child(shelf.title.clone()),
                    )
                    .children(
                        shelf
                            .items
                            .iter()
                            .filter_map(Listing::from_value)
                            .map(|item| self.row(item)),
                    );
            }
        } else {
            empty = self.catalog.items.is_empty();
            body = body.children(
                self.catalog
                    .items
                    .iter()
                    .filter_map(Listing::from_value)
                    .map(|item| self.row(item)),
            );
        }
        let bottom = match state {
            CatalogState::Failed(_) => Some("Retry"),
            CatalogState::Ready if !self.is_browsing() && self.catalog.next_cursor.is_some() => {
                Some("Load more")
            }
            _ => None,
        };
        let status = match state {
            CatalogState::Idle | CatalogState::Loading => Some("Loading extensions…"),
            CatalogState::Ready if empty => Some("No extensions found."),
            CatalogState::Failed(_) if self.services.origin == store_origin::OFFLINE_ORIGIN => {
                Some("This development or isolated build uses an offline Store.")
            }
            CatalogState::Failed(ServiceErrorCode::Offline) => {
                Some("Couldn’t reach the Store. Check your connection and try again.")
            }
            CatalogState::Failed(ServiceErrorCode::InvalidData | ServiceErrorCode::TooLarge) => {
                Some("The Store returned invalid catalog data. Please try again later.")
            }
            CatalogState::Failed(_) => Some("Couldn’t load the Store. Please try again later."),
            _ => None,
        };
        div()
            .id("linux-store")
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .p(px(t.space.xl))
            .gap(px(t.space.md))
            .bg(rgb(t.colors.panel))
            .text_size(px(t.typography.body))
            .text_color(rgb(t.colors.text))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(t.space.sm))
                    .child(
                        div()
                            .text_size(px(t.typography.heading))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Store"),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .h(px(32.))
                            .children(self.search.clone()),
                    )
                    .child(self.button("search", "Search", false).on_click(cx.listener(
                        |v, _, _, cx| {
                            if let Some(field) = &v.search {
                                let text = field.read(cx).editing_text();
                                v.submit(text, v.kind, cx);
                            }
                        },
                    ))),
            )
            .child(div().text_color(rgb(t.colors.secondary)).child(READ_ONLY))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(t.space.xs))
                    .child(
                        self.button("browse", "Browse", self.is_browsing())
                            .on_click(cx.listener(|v, _, _, cx| v.reset(cx))),
                    )
                    .children(KINDS.into_iter().map(|(id, label)| {
                        self.button(id, label, self.kind == Some(id))
                            .on_click(cx.listener(move |v, _, _, cx| {
                                let text = v
                                    .search
                                    .as_ref()
                                    .map(|field| field.read(cx).editing_text())
                                    .unwrap_or_default();
                                v.submit(text, Some(id), cx);
                            }))
                    })),
            )
            .children(
                self.notice
                    .map(|notice| div().text_color(rgb(t.colors.warning)).child(notice)),
            )
            .child(body)
            .children(status.map(|text| div().text_color(rgb(t.colors.secondary)).child(text)))
            .children(bottom.map(|label| {
                self.button("more", label, false)
                    .on_click(cx.listener(|v, _, _, cx| v.retry(cx)))
            }))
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

//! Extension hosting capability as data.
//!
//! C08 deliberately does not implement a Linux webview or extension runtime.
//! The seam separates three facts callers must not conflate: whether this
//! platform can host extensions, what bundle/dependency data a project carries,
//! and whether an extension route can run or must visibly refuse. Bundle
//! inspection is read-only: stored project extension entries are never edited
//! as a side effect of capability reporting.

use pm_mcp::project_extensions::{Bundle, Status, Usage};

pub const LINUX_UNAVAILABLE: &str = "Extensions can’t run in this Linux build yet. The project’s extension data is preserved, but extension panels and effects are unavailable.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostingAvailability {
    Available,
    Unavailable { reason: String },
}

impl HostingAvailability {
    pub fn available(&self) -> bool {
        matches!(self, Self::Available)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RouteDecision {
    /// The platform extension host owns this command.
    Host,
    /// Not an extension route; ordinary command dispatch continues.
    Omit,
    /// An extension route reached a platform with no hosting capability.
    RefuseVisibly { message: String },
}

pub trait ExtensionCapabilityGate: std::fmt::Debug + Send + Sync {
    fn hosting(&self) -> HostingAvailability;
    fn route_command(&self, command: &str) -> RouteDecision;
}

/// Commands in the app's reserved extension command namespace. Extension
/// panel ids themselves are not commands; Linux omits those panels because it
/// contributes no extension panels.
pub fn extension_route(command: &str) -> bool {
    command.starts_with("extension")
        || matches!(
            command,
            "extensions" | "newExtension" | "shellToolbarContextMenu" | "workspaceSetLayout"
        )
}

/// Dependency and usage metadata for one stored extension entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntryCapability {
    pub id: String,
    pub name: String,
    pub version: String,
    pub author: String,
    pub source: String,
    pub store_id: Option<String>,
    pub status: Status,
    /// Render references in the project that depend on this extension.
    pub usages: Vec<Usage>,
    /// Extension dependency ids declared by the verified embedded manifest.
    pub dependencies: Vec<String>,
    /// Whether verified package bytes are embedded in the project bundle.
    pub embedded_package: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BundleCapability {
    pub entries: Vec<EntryCapability>,
    pub parse_error: Option<String>,
}

impl BundleCapability {
    pub fn render_dependencies(&self) -> Vec<&EntryCapability> {
        self.entries
            .iter()
            .filter(|entry| !entry.usages.is_empty())
            .collect()
    }
}

/// Reads the inert project bundle without changing any stored entry. Invalid
/// packages are reported as data; the original project model is immutable input.
pub fn inspect_bundle(extra: &pm_model::Map) -> BundleCapability {
    match Bundle::read(extra) {
        Ok(bundle) => BundleCapability {
            entries: bundle
                .entries
                .iter()
                .map(|entry| EntryCapability {
                    id: entry.id.clone(),
                    name: entry.name.clone(),
                    version: entry.version.clone(),
                    author: entry.author.clone(),
                    source: entry.source.clone(),
                    store_id: entry.store_id.clone(),
                    status: entry.status,
                    usages: entry.items.clone(),
                    dependencies: bundle.dependency_ids(&entry.id).unwrap_or_default(),
                    embedded_package: bundle.carries_package(&entry.id),
                })
                .collect(),
            parse_error: None,
        },
        Err(error) => BundleCapability {
            entries: Vec::new(),
            parse_error: Some(error),
        },
    }
}

/// The platform-neutral answer every preview and delivery path shares. When
/// extension hosting is available this is intentionally inert: no findings,
/// no degraded preview and no delivery refusal.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExtensionPreflight {
    /// Render references whose definitions are extension-provided, in
    /// deterministic composition/layer/kind/definition order.
    pub missing: Vec<Usage>,
    /// Authored placeholders are already bypassed on other platforms too.
    pub placeholders: Vec<Usage>,
    /// Some placeholders are stale because the engine now knows the definition.
    pub reconcile_builtins: bool,
}

impl ExtensionPreflight {
    pub fn clean(&self) -> bool {
        self.missing.is_empty() && self.placeholders.is_empty()
    }

    pub fn preview_degraded(&self) -> bool {
        !self.clean()
    }

    pub fn delivery_refused(&self) -> bool {
        !self.missing.is_empty()
    }

    pub fn preview_notice(&self) -> Option<String> {
        if self.clean() {
            return None;
        }
        Some(format!(
            "Preview is degraded. This build can’t draw {}. Saved definitions are preserved.",
            summarize_missing(self.missing.iter().chain(&self.placeholders))
        ))
    }

    pub fn delivery_refusal(&self) -> Option<String> {
        if !self.delivery_refused() {
            return None;
        }
        Some(format!(
            "This export needs extension behavior or effect versions unavailable on Linux. Check {}. Saved definitions are preserved.",
            summarize_missing(self.missing.iter())
        ))
    }
}

fn summarize_missing<'a>(missing: impl Iterator<Item = &'a Usage>) -> String {
    let mut unique = std::collections::BTreeSet::new();
    let mut parts = Vec::new();
    for usage in missing {
        if unique.insert((&usage.kind, &usage.definition)) && parts.len() < 3 {
            let name: String = usage
                .definition
                .chars()
                .filter(|c| !c.is_control())
                .take(48)
                .collect();
            parts.push(format!("{} “{}”", usage.kind, name));
        }
    }
    if unique.len() > 3 {
        parts.push(format!("and {} more", unique.len() - 3));
    }
    parts.join(", ")
}

fn text<'a>(node: &'a pm_model::Node, key: &str) -> Option<&'a str> {
    match node.get(key)?.kind() {
        pm_model::NodeKind::String(s) => s.as_str(),
        _ => None,
    }
}

fn missing_flag(node: &pm_model::Node) -> bool {
    matches!(
        node.get("missing").map(pm_model::Node::kind),
        Some(pm_model::NodeKind::Bool(true))
    )
}

fn open_composition_id(root: &pm_model::Node) -> Option<&str> {
    text(root, "compId").or_else(|| text(root, "id"))
}

fn composition_node<'a>(root: &'a pm_model::Node, id: &str) -> Option<&'a pm_model::Node> {
    if open_composition_id(root) == Some(id) && root.get("layers").is_some() {
        return Some(root);
    }
    root.get("comps")?.get(id)
}

pub(crate) fn builtin_definitions() -> &'static std::collections::BTreeSet<(String, String)> {
    use pm_protocol::definitions::DefinitionKind;
    static SET: std::sync::LazyLock<std::collections::BTreeSet<(String, String)>> =
        std::sync::LazyLock::new(|| {
            pm_render::effects::versions::builtin_snapshot()
                .definitions
                .into_iter()
                .map(|item| {
                    let kind = match item.kind {
                        DefinitionKind::Effect => "effect",
                        DefinitionKind::Transition => "transition",
                        DefinitionKind::Layer => "layer",
                    };
                    (kind.into(), item.id.as_str().into())
                })
                .chain(
                    pm_protocol::definitions::BUILTIN_3D_IDS
                        .into_iter()
                        .map(|id| ("layer".into(), id.into())),
                )
                .collect()
        });
    &SET
}

fn extension_definition(kind: &str, definition: &str) -> bool {
    !definition.is_empty()
        && !builtin_definitions().contains(&(kind.to_owned(), definition.to_owned()))
}

/// The renderer's own rule (`pm_render::effects::layer_features`): an effect
/// switched off for good never draws, so it needs nothing from its provider.
/// A keyframed switch can turn on inside the render and stays eligible.
fn effect_switched_off(effect: &pm_model::Node) -> bool {
    let on = effect.get("on");
    if matches!(
        on.map(pm_model::Node::kind),
        Some(pm_model::NodeKind::Bool(false))
    ) {
        return true;
    }
    pm_eval::node::is_property(on)
        && !pm_eval::node::has_kf_array(on)
        && matches!(
            on.and_then(|on| on.get("v")).map(pm_model::Node::kind),
            Some(pm_model::NodeKind::Bool(false))
        )
}

fn scan_composition(
    root: &pm_model::Node,
    composition: &str,
    seen: &mut std::collections::BTreeSet<String>,
    report: &mut ExtensionPreflight,
    saving_version: Option<&str>,
) {
    if !seen.insert(composition.to_owned()) {
        return;
    }
    let Some(comp) = composition_node(root, composition) else {
        return;
    };
    let Some(pm_model::NodeKind::Array(layers)) = comp.get("layers").map(pm_model::Node::kind)
    else {
        return;
    };
    for layer in layers.iter() {
        let layer_id = text(layer, "id").unwrap_or("").to_owned();
        if text(layer, "type") == Some("precomp")
            && let Some(target) = layer.get("d").and_then(|d| text(d, "comp"))
        {
            scan_composition(root, target, seen, report, saving_version);
        }
        let mut inspect = |kind: &str, node: &pm_model::Node| {
            let Some(id) = text(node, "type").filter(|id| !id.is_empty()) else {
                return;
            };
            let builtin = !extension_definition(kind, id);
            let unsupported_revision = builtin
                && kind == "effect"
                && node.get("version").is_some_and(|version| {
                    let raw = pm_model::json::to_canonical_string(&version.to_value());
                    serde_json::from_str(&raw).ok().is_none_or(|v| {
                        pm_fx_defs::catalog::definition_for_file(id, Some(&v), saving_version)
                            .is_err()
                    })
                });
            let placeholder = missing_flag(node);
            if builtin && !unsupported_revision {
                report.reconcile_builtins |= placeholder;
                return;
            }
            if kind == "effect" && effect_switched_off(node) {
                return;
            }
            let unavailable = if placeholder {
                &mut report.placeholders
            } else {
                &mut report.missing
            };
            unavailable.push(Usage {
                composition: composition.to_owned(),
                layer: layer_id.clone(),
                kind: kind.into(),
                definition: id.into(),
            });
        };
        if let Some(pm_model::NodeKind::Array(effects)) = layer.get("fx").map(pm_model::Node::kind)
        {
            for effect in effects.iter() {
                inspect("effect", effect);
            }
        }
        for key in ["transitionIn", "transitionOut"] {
            if let Some(transition) = layer.get(key) {
                inspect("transition", transition);
            }
        }
        if text(layer, "type") == Some("extension")
            && let Some(definition) = layer.get("d").and_then(|d| text(d, "definition"))
            && extension_definition("layer", definition)
        {
            report.missing.push(Usage {
                composition: composition.to_owned(),
                layer: layer_id,
                kind: "layer".into(),
                definition: definition.to_owned(),
            });
        }
    }
}

/// Inspect the open composition and the precomps it reaches for extension
/// effects, transitions and generator layers the renderer would need. The
/// scan is composition-wide because the renderer's own capability check is:
/// a reference outside the delivery range would still fail the export in the
/// engine, so the model makes no render-range distinction. References already
/// persisted as `missing` are explicit placeholders the engine bypasses on
/// every platform, and statically switched-off effects never draw, so neither
/// refuses delivery.
pub fn preflight(
    document: &pm_model::Document,
    composition: &str,
    hosting: &HostingAvailability,
) -> ExtensionPreflight {
    if hosting.available() {
        return ExtensionPreflight::default();
    }
    let Some(root) = document.root() else {
        return ExtensionPreflight::default();
    };
    let mut report = ExtensionPreflight::default();
    scan_composition(
        root,
        composition,
        &mut std::collections::BTreeSet::new(),
        &mut report,
        document.saving_app_version(),
    );
    for items in [&mut report.missing, &mut report.placeholders] {
        items.sort();
        items.dedup();
    }
    report
}

/// Whole-composition preview preflight.
pub fn preview_preflight(
    document: &pm_model::Document,
    composition: &str,
    hosting: &HostingAvailability,
) -> ExtensionPreflight {
    preflight(document, composition, hosting)
}

/// Rendered-delivery preflight.
pub fn delivery_preflight(
    document: &pm_model::Document,
    composition: &str,
    hosting: &HostingAvailability,
) -> ExtensionPreflight {
    preflight(document, composition, hosting)
}

#[cfg(target_os = "macos")]
#[derive(Debug, Default)]
pub struct MacExtensionCapability;

#[cfg(target_os = "macos")]
impl ExtensionCapabilityGate for MacExtensionCapability {
    fn hosting(&self) -> HostingAvailability {
        HostingAvailability::Available
    }

    fn route_command(&self, command: &str) -> RouteDecision {
        if extension_route(command) {
            RouteDecision::Host
        } else {
            RouteDecision::Omit
        }
    }
}

/// macOS keeps the existing extension implementation. This adapter is the
/// seam handoff only; every behavior remains in `extensions.rs`.
#[cfg(target_os = "macos")]
pub fn dispatch_host_command(
    controller: &mut crate::session::Controller,
    command: &pm_shell::Command,
    cx: &mut gpui::Context<crate::session::Controller>,
) -> bool {
    controller.extension_command(command, cx)
}

#[cfg(target_os = "linux")]
#[derive(Debug, Default)]
pub struct LinuxExtensionCapability;

#[cfg(target_os = "linux")]
impl ExtensionCapabilityGate for LinuxExtensionCapability {
    fn hosting(&self) -> HostingAvailability {
        HostingAvailability::Unavailable {
            reason: LINUX_UNAVAILABLE.into(),
        }
    }

    fn route_command(&self, command: &str) -> RouteDecision {
        if extension_route(command) {
            RouteDecision::RefuseVisibly {
                message: LINUX_UNAVAILABLE.into(),
            }
        } else {
            RouteDecision::Omit
        }
    }
}

#[cfg(target_os = "linux")]
pub fn visible_refusal(command: &str) -> Option<&'static str> {
    extension_route(command).then_some(LINUX_UNAVAILABLE)
}

#[cfg(target_os = "macos")]
pub type PlatformExtensionCapability = MacExtensionCapability;
#[cfg(target_os = "linux")]
pub type PlatformExtensionCapability = LinuxExtensionCapability;

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn linux_reports_unavailable_and_extension_routes_refuse_visibly() {
        let gate = LinuxExtensionCapability;
        assert!(!gate.hosting().available());
        for command in [
            "extension.v4:toy:run",
            "extensionArchive.toy",
            "newExtension",
            "shellToolbarContextMenu",
            "workspaceSetLayout",
        ] {
            assert!(matches!(
                gate.route_command(command),
                RouteDecision::RefuseVisibly { .. }
            ));
            assert_eq!(visible_refusal(command), Some(LINUX_UNAVAILABLE));
        }
        assert_eq!(gate.route_command("play"), RouteDecision::Omit);
        assert_eq!(visible_refusal("play"), None);
    }

    #[test]
    fn inspecting_a_bundle_carries_usage_and_dependency_data_without_changing_it() {
        let text = r##"{
            "extensions/manifest": {
                "version": 1,
                "entries": [{
                    "id": "toy",
                    "name": "Toy",
                    "version": "1.0",
                    "author": "Example",
                    "source": "store",
                    "storeId": "store-toy",
                    "hash": null,
                    "bytes": 0,
                    "items": [{
                        "composition": "C",
                        "layer": "L",
                        "kind": "effect",
                        "definition": "toy.effect"
                    }],
                    "status": "unavailable"
                }]
            }
        }"##;
        let value = pm_model::json::parse(text).unwrap();
        let extra = value.as_object().unwrap();
        let before = pm_model::json::to_canonical_string(&value);
        let capability = inspect_bundle(extra);
        assert_eq!(capability.parse_error, None);
        assert_eq!(capability.entries.len(), 1);
        let entry = &capability.entries[0];
        assert_eq!(entry.id, "toy");
        assert_eq!(entry.store_id.as_deref(), Some("store-toy"));
        assert_eq!(entry.status, Status::Unavailable);
        assert_eq!(entry.usages.len(), 1);
        assert_eq!(entry.usages[0].definition, "toy.effect");
        assert!(!entry.embedded_package);
        assert_eq!(capability.render_dependencies().len(), 1);
        let after = pm_model::json::to_canonical_string(&value);
        assert_eq!(
            before, after,
            "capability inspection mutated stored entries"
        );
    }

    fn fixture(layers: &str, comps: &str) -> pm_model::Document {
        let text = format!(
            r##"{{"id":"P","name":"Film","compId":"main","w":64,"h":64,"fps":30,"dur":10,"work":[0,10],"layers":[{layers}],"assets":{{}},"comps":{{{comps}}}}}"##
        );
        pm_model::Document::new(
            Some(pm_model::canonical::canonical_project(
                pm_model::json::parse(&text).unwrap(),
            )),
            0,
        )
    }

    fn unavailable() -> HostingAvailability {
        LinuxExtensionCapability.hosting()
    }

    #[test]
    fn preflight_is_clean_for_a_project_without_extensions() {
        let document = fixture(
            r##"{"id":"L","type":"shape","from":0,"dur":10,"fx":[{"type":"blur","on":true,"p":{}}],"d":{}}"##,
            "",
        );
        let report = preview_preflight(&document, "main", &unavailable());
        assert!(report.clean(), "{report:?}");
        assert!(!report.preview_degraded());
        assert!(!report.delivery_refused());
    }

    #[test]
    fn preflight_is_inert_where_extension_hosting_is_available() {
        let document = fixture(
            r##"{"id":"L","type":"shape","from":0,"dur":10,"fx":[{"type":"toy.effect","on":true,"p":{}}],"d":{}}"##,
            "",
        );
        let report = preview_preflight(&document, "main", &HostingAvailability::Available);
        assert!(report.clean(), "{report:?}");
        assert_eq!(report.preview_notice(), None);
        assert_eq!(report.delivery_refusal(), None);
    }

    #[test]
    fn required_effects_transitions_and_layers_degrade_and_refuse_when_hosting_is_absent() {
        let document = fixture(
            r##"{"id":"A","type":"shape","from":0,"dur":10,"fx":[{"type":"toy.effect","on":true,"p":{}}],"transitionIn":{"type":"toy.transition","dur":0.5,"p":{}},"d":{}},{"id":"B","type":"extension","from":0,"dur":10,"d":{"definition":"toy.generator"}}"##,
            "",
        );
        let report = preview_preflight(&document, "main", &unavailable());
        assert!(report.preview_degraded());
        assert!(report.delivery_refused());
        assert_eq!(
            report
                .missing
                .iter()
                .map(|usage| (usage.kind.as_str(), usage.definition.as_str()))
                .collect::<Vec<_>>(),
            [
                ("effect", "toy.effect"),
                ("transition", "toy.transition"),
                ("layer", "toy.generator")
            ]
        );
        let notice = report.preview_notice().unwrap();
        assert!(notice.contains("Preview is degraded"));
        assert!(notice.contains("toy.effect"));
        let refusal = report.delivery_refusal().unwrap();
        assert!(refusal.contains("This export needs extension behavior"));
        assert!(refusal.contains("toy.transition"));
    }

    #[test]
    fn the_scan_is_composition_wide_because_the_engine_capability_check_is() {
        // The model makes no render-range distinction: the renderer's own
        // capability scan covers the whole composition, so a reference outside
        // the delivery range would fail the export in the engine anyway. The
        // preflight refuses it first, with the same copy everywhere.
        let document = fixture(
            r##"{"id":"A","type":"shape","from":20,"dur":2,"fx":[{"type":"toy.effect","on":true,"p":{}}],"d":{}}"##,
            "",
        );
        let report = delivery_preflight(&document, "main", &unavailable());
        assert!(report.delivery_refused(), "{report:?}");
    }

    #[test]
    fn statically_off_effects_never_draw_and_do_not_refuse() {
        // Plain `on: false` is the one case the renderer's static routing
        // skips (`pm_render::effects::layer_features`): it never draws, so it
        // needs nothing from its provider.
        let document = fixture(
            r##"{"id":"A","type":"shape","from":0,"dur":10,"fx":[{"type":"toy.effect","on":false,"p":{}}],"d":{}}"##,
            "",
        );
        let report = delivery_preflight(&document, "main", &unavailable());
        assert!(report.clean(), "{report:?}");

        // Every property-shaped switch stays eligible, exactly like the
        // renderer's routing: even `{"v":false}` without keys is routed
        // (its `is_property` shape needs a `kf` array), and a keyframed
        // switch can turn on inside the render.
        for on in [
            r#"{"v":false}"#,
            r#"{"v":false,"kf":[]}"#,
            r#"{"v":false,"kf":[{"t":0,"v":false},{"t":5,"v":true}]}"#,
        ] {
            let animated = fixture(
                &format!(
                    r##"{{"id":"A","type":"shape","from":0,"dur":10,"fx":[{{"type":"toy.effect","on":{on},"p":{{}}}}],"d":{{}}}}"##
                ),
                "",
            );
            let report = delivery_preflight(&animated, "main", &unavailable());
            assert_eq!(report.missing.len(), 1, "{on}: {report:?}");
            assert!(report.delivery_refused(), "{on}");
        }
    }

    #[test]
    fn explicit_missing_placeholders_and_nested_references_follow_their_contracts() {
        let document = fixture(
            r##"{"id":"A","type":"shape","from":0,"dur":10,"fx":[{"type":"toy.effect","on":true,"missing":true,"p":{}}],"transitionIn":{"type":"toy.transition","missing":true,"p":{}},"d":{}},{"id":"P","type":"precomp","from":0,"dur":2,"d":{"comp":"nested"}}"##,
            r##""nested":{"id":"nested","w":64,"h":64,"fps":30,"dur":10,"layers":[{"id":"N","type":"extension","from":8,"dur":1,"d":{"definition":"toy.generator"}}]}"##,
        );
        let report = delivery_preflight(&document, "main", &unavailable());
        assert_eq!(report.missing.len(), 1, "{report:?}");
        assert_eq!(report.missing[0].kind, "layer");
        assert_eq!(report.missing[0].composition, "nested");
    }

    #[test]
    fn saved_placeholders_warn_in_preview_but_do_not_block_delivery() {
        let document = fixture(
            r##"{"id":"A","type":"shape","fx":[{"type":"toy.unknown","missing":true},{"type":"blur","missing":true}],"transitionIn":{"type":"toy.transition","missing":true}}"##,
            "",
        );
        let report = preview_preflight(&document, "main", &unavailable());
        assert!(report.reconcile_builtins);
        assert_eq!(report.placeholders.len(), 2);
        let notice = report.preview_notice().unwrap();
        assert!(notice.contains("toy.unknown") && notice.contains("toy.transition"));
        assert!(!notice.contains("blur"));
        assert!(!report.delivery_refused());
        assert!(report.delivery_refusal().is_none());
    }

    #[test]
    fn a_newer_builtin_revision_is_not_treated_as_supported() {
        let document = fixture(
            r##"{"id":"A","type":"shape","fx":[{"type":"blur","version":999999}]}"##,
            "",
        );
        let report = preview_preflight(&document, "main", &unavailable());
        assert!(report.preview_notice().unwrap().contains("blur"));
        assert!(report.delivery_refused());
        assert!(!report.reconcile_builtins);
    }

    #[test]
    fn malformed_bundle_data_is_an_explicit_capability_error_not_a_rewrite() {
        let value =
            pm_model::json::parse(r##"{"extensions/manifest":{"version":99,"entries":[]}}"##)
                .unwrap();
        let extra = value.as_object().unwrap();
        let before = pm_model::json::to_canonical_string(&value);
        let capability = inspect_bundle(extra);
        assert!(capability.parse_error.is_some());
        assert!(capability.entries.is_empty());
        assert_eq!(before, pm_model::json::to_canonical_string(&value));
    }
}

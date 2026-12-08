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

//! Project-extension consent and installation in the Linux compile closure.
//! Extension execution and installation are capability-gated off; packages are
//! preserved in the document, but this closure never silently installs or runs
//! them.
use pm_shell::welcome::Frame;

/// Project-scoped extension installation state. It preserves root/exclusion
/// ownership without embedding the macOS extension runner type.
#[derive(Default)]
pub struct ProjectScope {
    pub root: Option<std::sync::Arc<tempfile::TempDir>>,
    pub installed: std::collections::BTreeSet<String>,
    pub excluded: std::collections::BTreeSet<String>,
}

/// Provider attribution for portable export JSON. Extension installation and
/// execution are unavailable in this closure, so there are no disk roots to
/// collect package bytes from; references still receive their owner/unavailable
/// attribution and built-ins are recognised.
#[derive(Clone, Default)]
pub struct Inventory {
    owners: std::collections::BTreeMap<(String, String), String>,
    unavailable: std::collections::BTreeSet<String>,
}

impl Inventory {
    pub fn new(controller: &crate::session::Controller, snapshot: &pm_kernel::Snapshot) -> Self {
        let _ = snapshot;
        let (owners, mut unavailable) =
            pm_mcp::project_extensions::catalog(&controller.kernel.state());
        if let Some(runtime) = &controller.builtins.runtime {
            for (owner, _) in runtime.extension_effects() {
                unavailable.remove(&owner);
            }
        }
        Self {
            owners,
            unavailable,
        }
    }

    pub fn collect(
        &self,
        snapshot: &pm_kernel::Snapshot,
        include: bool,
    ) -> pm_mcp::project_extensions::Bundle {
        let Some(root) = snapshot.root() else {
            return pm_mcp::project_extensions::Bundle::default();
        };
        pm_mcp::project_extensions::Bundle::collect(
            pm_mcp::project_extensions::references(root),
            &std::collections::BTreeMap::new(),
            &self.owners,
            builtin_definitions(),
            &self.unavailable,
            include,
        )
    }
}

fn builtin_definitions() -> &'static std::collections::BTreeSet<(String, String)> {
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Choice {
    Project,
    Library,
    Without,
}

pub struct Open {
    needed: usize,
    unreadable: bool,
}

impl Open {
    pub fn prepare(extra: &pm_model::Map, _profile: &std::path::Path) -> Self {
        match pm_mcp::project_extensions::Bundle::read(extra) {
            Ok(bundle) => Self {
                needed: bundle.entries.len(),
                unreadable: false,
            },
            Err(_) => Self {
                needed: 0,
                unreadable: true,
            },
        }
    }

    /// The consent sheet has no Linux compile-shell presenter. Returning none
    /// makes the open continue without installing extensions; `install` then
    /// reports that omission as a failure instead of pretending consent.
    pub fn frame(&self) -> Option<Frame> {
        None
    }

    pub fn install(
        self,
        _choice: Choice,
        _profile: &std::path::Path,
        _name: &str,
    ) -> (ProjectScope, Vec<String>) {
        let mut failures = Vec::new();
        if self.unreadable {
            failures.push(
                "The bundled extension manifest couldn’t be read in this Linux compile closure."
                    .into(),
            );
        }
        if self.needed > 0 {
            failures.push(format!(
                "{} bundled extension{} could not be installed: extension installation is outside the Linux compile closure.",
                self.needed,
                if self.needed == 1 { "" } else { "s" }
            ));
        }
        (ProjectScope::default(), failures)
    }
}

/// No consent sheet is presented in the compile closure.
pub fn sheet(
    _frame: Frame,
    _tokens: pm_design::Tokens,
    _parent: gpui::AnyWindowHandle,
    _cx: &mut gpui::AsyncApp,
) -> Option<async_channel::Receiver<Choice>> {
    None
}

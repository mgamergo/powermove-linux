#[derive(Default)]
pub struct AgentBuild {
    pub target: Option<String>,
    pub title: String,
}
#[path = "../panel_build.rs"]
pub mod panel_build;

pub(crate) use panel_build::{control_opacity, dot_filter};
pub struct BuildAuroraView;
#[derive(Default)]
pub struct WorkspaceJson;

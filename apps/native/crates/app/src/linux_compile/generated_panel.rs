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
pub struct WorkspaceJson(Option<(pm_model::Value, serde_json::Value)>);

impl WorkspaceJson {
    fn convert(workspace: &pm_model::Value) -> serde_json::Value {
        serde_json::from_str(&pm_model::json::to_canonical_string(workspace)).unwrap_or_default()
    }

    pub(crate) fn follow(
        &mut self,
        builds: &mut std::collections::HashMap<String, panel_build::State>,
        before: &pm_model::Value,
        after: &pm_model::Value,
    ) {
        let old = match self.0.take() {
            Some((source, json)) if source == *before => json,
            _ => Self::convert(before),
        };
        let new = (after != before).then(|| Self::convert(after));
        publication(builds, &old, new.as_ref().unwrap_or(&old));
        self.0 = Some((after.clone(), new.unwrap_or(old)));
    }
}

pub(crate) fn publication(
    builds: &mut std::collections::HashMap<String, panel_build::State>,
    before: &serde_json::Value,
    after: &serde_json::Value,
) {
    let sections = after["custom"].as_array().cloned().unwrap_or_default();
    builds.retain(|id, state| {
        state.explicit || sections.iter().any(|s| s["id"].as_str() == Some(id))
    });
    for section in &sections {
        let Some(id) = section["id"].as_str() else {
            continue;
        };
        if builds.get(id).is_some_and(|state| state.explicit) {
            continue;
        }
        let previous = before["custom"]
            .as_array()
            .and_then(|sections| sections.iter().find(|s| s["id"] == id));
        let controls = section["controls"].as_array().cloned().unwrap_or_default();
        let changed: Vec<_> = controls
            .iter()
            .enumerate()
            .filter_map(|(index, control)| {
                let old = previous.and_then(|s| s["controls"].get(index));
                (old != Some(control)).then_some(index)
            })
            .collect();
        if !changed.is_empty() || (previous.is_none() && controls.is_empty()) {
            builds
                .entry(id.to_owned())
                .or_default()
                .published(changed, section["building"] != true);
        } else if section["building"] != true
            && let Some(state) = builds.get_mut(id)
        {
            state.complete = true;
        }
    }
}

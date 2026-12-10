//! Inert Project Library surface for the compile closure. It is never
//! constructed because Home/library mounting is outside this closure; the
//! methods exist so shared controller branches typecheck without pretending a
//! library operation ran.

pub struct ProjectLibrary {
    pub controller: Controller,
}

#[derive(Default)]
pub struct Controller {
    pub query: Query,
}

#[derive(Default)]
pub struct Query {
    pub text: String,
}

impl Controller {
    pub fn refresh(&mut self) -> Result<(), String> {
        Err("Project Library is outside the Linux compile closure".into())
    }
    pub fn begin_new(
        &mut self,
        _name: String,
        _file: Option<std::path::PathBuf>,
        _format: &str,
    ) -> Result<(), String> {
        Err("Project Library is outside the Linux compile closure".into())
    }
    pub fn create(&mut self) -> Result<(), String> {
        Err("Project Library is outside the Linux compile closure".into())
    }
}

impl ProjectLibrary {
    pub fn poster_written(&mut self, _project: &str, _cx: &mut gpui::Context<Self>) {}
    pub fn poster_forgotten(&mut self, _project: &str, _cx: &mut gpui::Context<Self>) {}
    pub fn clear_search(&mut self, cx: &mut gpui::Context<Self>) {
        self.controller.query.text.clear();
        cx.notify();
    }
    pub fn pump(&mut self, _cx: &mut gpui::Context<Self>) {}
}

pub fn default_format() -> String {
    "powermove".into()
}

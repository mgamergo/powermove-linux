#[derive(Default)]
pub struct Sync;

impl Sync {
    /// Linked-folder watching is outside the compile closure. Returning false
    /// reports no observed filesystem change; no sync success is published.
    pub fn update(
        &mut self,
        _published: &pm_kernel::Published,
        _runtime: std::sync::Arc<pm_builtins::Builtins>,
    ) -> bool {
        false
    }
}

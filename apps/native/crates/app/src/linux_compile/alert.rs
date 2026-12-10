pub use crate::seams::alert::{Alert, Button, Key};

fn unanswered<A>() -> async_channel::Receiver<Option<A>> {
    let (tx, rx) = async_channel::bounded(1);
    let _ = tx.try_send(None);
    rx
}

impl<A: Clone + 'static> Alert<A> {
    /// Alert presentation is outside the compile closure. Closing as
    /// unanswered is the safe cancellation answer; it never selects a
    /// destructive or affirmative action.
    pub fn sheet(
        &self,
        _window: &Option<gpui::AnyWindowHandle>,
    ) -> async_channel::Receiver<Option<A>> {
        unanswered()
    }

    /// Background questions use the same cancellation answer in the compile
    /// closure rather than appearing without a presenter.
    pub fn background_sheet(
        self,
        _window: &Option<gpui::AnyWindowHandle>,
        _cx: &gpui::App,
    ) -> async_channel::Receiver<Option<A>> {
        unanswered()
    }
}

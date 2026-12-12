pub use crate::seams::alert::{Alert, Button, Key};
use crate::seams::alert::{AlertHost, AlertOutcome};
use crate::seams::window::WindowRef;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::{Rc, Weak};

thread_local! {
    static HOSTS: RefCell<
        BTreeMap<u64, (u64, Weak<RefCell<crate::linux::alert::LinuxAlertHost>>)>,
    > = RefCell::new(BTreeMap::new());
}

pub(crate) fn register_host(
    window: u64,
    owner: u64,
    host: Rc<RefCell<crate::linux::alert::LinuxAlertHost>>,
) {
    HOSTS.with(|hosts| {
        hosts.borrow_mut().insert(window, (owner, Rc::downgrade(&host)));
    });
}

pub(crate) fn unregister_host(window: u64) {
    HOSTS.with(|hosts| {
        hosts.borrow_mut().remove(&window);
    });
}

fn host_for(
    window: &Option<gpui::AnyWindowHandle>,
) -> Option<(WindowRef, Rc<RefCell<crate::linux::alert::LinuxAlertHost>>)> {
    let window = window.as_ref()?.window_id().as_u64();
    HOSTS.with(|hosts| {
        let (owner, host) = hosts.borrow().get(&window)?.clone();
        Some((WindowRef::new(owner), host.upgrade()?))
    })
}

fn unanswered<A>() -> async_channel::Receiver<Option<A>> {
    let (tx, rx) = async_channel::bounded(1);
    let _ = tx.try_send(None);
    rx
}

fn forward_actions<A: Clone + 'static>(
    answer: async_channel::Receiver<Option<AlertOutcome<A>>>,
    cx: &gpui::App,
) -> async_channel::Receiver<Option<A>> {
    let (tx, rx) = async_channel::bounded(1);
    cx.spawn(async move |_| {
        let answer = answer.recv().await.ok().flatten().map(|outcome| outcome.action);
        let _ = tx.try_send(answer);
    })
    .detach();
    rx
}

impl<A: Clone + 'static> Alert<A> {
    /// Shows the alert in the owning controller's embedded Linux modal slot.
    /// Unknown owners remain a cancellation answer rather than choosing a
    /// destructive or affirmative action.
    pub fn sheet(
        &self,
        window: &Option<gpui::AnyWindowHandle>,
        cx: &mut gpui::App,
    ) -> async_channel::Receiver<Option<A>> {
        let Some((owner, host)) = host_for(window) else {
            return unanswered();
        };
        let answer = host.borrow_mut().show(&owner, self.clone(), cx).answer;
        forward_actions(answer, cx)
    }

    /// Background questions wait for their owning window through the real
    /// alert host. The one-task deferral gives this legacy-shaped method a
    /// mutable application context without blocking the caller.
    pub fn background_sheet(
        self,
        window: &Option<gpui::AnyWindowHandle>,
        cx: &gpui::App,
    ) -> async_channel::Receiver<Option<A>> {
        let window = window.clone();
        let (tx, rx) = async_channel::bounded(1);
        cx.spawn(async move |cx| {
            let answer = cx.update(|cx| {
                let Some((owner, host)) = host_for(&window) else {
                    return None;
                };
                Some(host.borrow_mut().show_when_front(&owner, self, cx).answer)
            });
            let Some(answer) = answer else {
                let _ = tx.try_send(None);
                return;
            };
            let answer = answer.recv().await.ok().flatten().map(|outcome| outcome.action);
            let _ = tx.try_send(answer);
        })
        .detach();
        rx
    }
}

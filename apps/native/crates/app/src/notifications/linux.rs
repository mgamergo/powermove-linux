//! Linux freedesktop notification presenter. `notify-rust` is the D-Bus
//! transport already in the application's dependency graph through GPUI; the
//! acknowledgement of `Notify` is required before this module reports success,
//! and activation waits never run on the application thread.

use gpui::App;
use pm_services::{
    Result as ServiceResult, ServiceError, ServiceErrorCode,
    surface_backing::authorization::{Authorization, CompletionNotice},
};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU8, Ordering},
    },
    time::{Duration, Instant},
};

fn encode(a: Authorization) -> u8 {
    match a {
        Authorization::NotDetermined => 0,
        Authorization::Authorized => 1,
        Authorization::Provisional => 2,
        Authorization::Denied => 3,
        _ => 4,
    }
}
fn decode(value: u8) -> Authorization {
    match value {
        0 => Authorization::NotDetermined,
        1 => Authorization::Authorized,
        2 => Authorization::Provisional,
        3 => Authorization::Denied,
        _ => Authorization::Unavailable,
    }
}

fn service_error(error: impl std::fmt::Display) -> ServiceError {
    ServiceError::message(
        ServiceErrorCode::Unavailable,
        format!("desktop notification service unavailable: {error}"),
    )
}

/// The small transport boundary tests replace. `show` must return only after
/// the daemon's `Notify` call has been acknowledged.
trait Transport: Send + Sync {
    fn capabilities(&self) -> Result<Vec<String>, ServiceError>;
    fn show(
        &self,
        notice: &CompletionNotice,
        replaces: u32,
        actions: bool,
    ) -> Result<Box<dyn Pending>, ServiceError>;
}

trait Pending: Send {
    fn id(&self) -> u32;
    fn wait(self: Box<Self>, callback: Box<dyn FnOnce(&str) + Send>);
}

struct Freedesktop;
impl Transport for Freedesktop {
    fn capabilities(&self) -> Result<Vec<String>, ServiceError> {
        notify_rust::get_capabilities().map_err(service_error)
    }

    fn show(
        &self,
        notice: &CompletionNotice,
        replaces: u32,
        actions: bool,
    ) -> Result<Box<dyn Pending>, ServiceError> {
        let mut notification = notify_rust::Notification::new();
        notification
            .appname("Powermove")
            .summary(&notice.title)
            .body(&notice.body)
            .id(replaces);
        if actions {
            // The freedesktop default action is the notification body click;
            // servers that render actions as buttons label the same action.
            notification.action("default", "Open");
        }
        notification
            .show()
            .map(|handle| Box::new(XdgPending(handle)) as Box<dyn Pending>)
            .map_err(service_error)
    }
}

struct XdgPending(notify_rust::NotificationHandle);
impl Pending for XdgPending {
    fn id(&self) -> u32 {
        self.0.id()
    }

    fn wait(self: Box<Self>, callback: Box<dyn FnOnce(&str) + Send>) {
        self.0.wait_for_action(move |action| callback(action));
    }
}

pub(super) struct Center {
    transport: Arc<dyn Transport>,
    click: Arc<dyn Fn(String) + Send + Sync>,
    status: AtomicU8,
    capabilities: Mutex<Option<Vec<String>>>,
    refreshed: Mutex<Option<Instant>>,
    replacement_ids: Mutex<HashMap<String, u32>>,
}

impl Center {
    pub(super) fn new() -> Option<Self> {
        Some(Self::with_transport(
            Arc::new(Freedesktop),
            Arc::new(super::click),
        ))
    }

    fn with_transport(
        transport: Arc<dyn Transport>,
        click: Arc<dyn Fn(String) + Send + Sync>,
    ) -> Self {
        Self {
            transport,
            click,
            status: AtomicU8::new(encode(Authorization::NotDetermined)),
            capabilities: Mutex::new(None),
            refreshed: Mutex::new(None),
            replacement_ids: Mutex::new(HashMap::new()),
        }
    }

    fn set_status(&self, status: Authorization) {
        self.status.store(encode(status), Ordering::Release);
        pm_builtins::set_notification_status(status);
    }

    fn refresh_inner(&self, force: bool) {
        {
            let mut refreshed = self.refreshed.lock().unwrap();
            if !force && refreshed.is_some_and(|at| at.elapsed() < Duration::from_secs(1)) {
                return;
            }
            *refreshed = Some(Instant::now());
        }
        match self.transport.capabilities() {
            Ok(capabilities) => {
                *self.capabilities.lock().unwrap() = Some(capabilities);
                // The freedesktop interface has no authorization object: a
                // reachable notification daemon is the available grant.
                self.set_status(Authorization::Authorized);
            }
            Err(_) => {
                *self.capabilities.lock().unwrap() = None;
                self.set_status(Authorization::Unavailable);
            }
        }
    }

    pub(super) fn refresh(&self) {
        self.refresh_inner(false);
    }

    pub(super) fn status(&self) -> Authorization {
        if self.status.load(Ordering::Acquire) == encode(Authorization::NotDetermined) {
            self.refresh_inner(true);
        }
        decode(self.status.load(Ordering::Acquire))
    }

    /// Freedesktop notifications have no permission prompt. The first run's
    /// policy request therefore resolves against daemon reachability only.
    pub(super) fn request(&self) {
        self.refresh_inner(true);
    }

    fn replacement_id(&self, thread: &str) -> u32 {
        self.replacement_ids
            .lock()
            .unwrap()
            .get(thread)
            .copied()
            .unwrap_or(0)
    }

    fn record_replacement_id(&self, thread: &str, id: u32) {
        self.replacement_ids
            .lock()
            .unwrap()
            .insert(thread.to_owned(), id);
    }

    /// Delivers only after the daemon acknowledges `Notify`. Activation is
    /// observed on a worker; dismissal (`__closed`) never activates a window.
    pub(super) fn deliver(&self, notice: &CompletionNotice) -> ServiceResult<()> {
        self.refresh_inner(true);
        if self.status() != Authorization::Authorized {
            return Err(ServiceError::message(
                ServiceErrorCode::Unavailable,
                "desktop notification service unavailable",
            ));
        }
        let actions = self
            .capabilities
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|capabilities| capabilities.iter().any(|c| c == "actions"));
        let pending =
            self.transport
                .show(notice, self.replacement_id(notice.identifier()), actions)?;
        // The daemon-assigned acknowledge id is what a later notice in this
        // thread replaces; a synthetic replaces_id would not match it.
        self.record_replacement_id(notice.identifier(), pending.id());
        if actions {
            let thread = notice.identifier().to_owned();
            let click = self.click.clone();
            if let Err(error) = std::thread::Builder::new()
                .name("powermove-notification".into())
                .spawn(move || {
                    pending.wait(Box::new(move |action| {
                        if action == "default" {
                            click(thread);
                        }
                    }));
                })
            {
                // The notification is already acknowledged. Losing only its
                // activation listener must not misreport the transport ack.
                eprintln!("Notification activation listener was not started: {error}");
            }
        }
        Ok(())
    }
}

pub(super) fn frontmost(cx: &App) -> bool {
    cx.active_window().is_some()
}

pub(super) fn agent_visible(window: u64, cx: &App) -> bool {
    crate::entry::editor(window, cx).is_some_and(|editor| editor.read(cx).builtins.agent_shown)
}

pub(super) fn activate_notice_window(notice: &CompletionNotice, cx: &mut App) {
    let Ok(window) = notice.window_id.parse::<u64>() else {
        return;
    };
    if let Some((editor, handle)) = crate::entry::editor_windows(cx)
        .into_iter()
        .find(|(_, handle)| handle.window_id().as_u64() == window)
    {
        let _ = handle.update(cx, |_, window, cx| {
            window.activate();
            editor.update(cx, |editor, cx| {
                editor.switch_agent_task(notice.thread_id.clone(), window, cx);
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

    struct FakeTransport {
        capabilities: Vec<String>,
        fail_show: bool,
        action: Option<&'static str>,
        shows: AtomicUsize,
        replaces: Mutex<Vec<u32>>,
    }
    impl Transport for FakeTransport {
        fn capabilities(&self) -> Result<Vec<String>, ServiceError> {
            Ok(self.capabilities.clone())
        }
        fn show(
            &self,
            _: &CompletionNotice,
            replaces: u32,
            _: bool,
        ) -> Result<Box<dyn Pending>, ServiceError> {
            self.replaces.lock().unwrap().push(replaces);
            self.shows.fetch_add(1, AtomicOrdering::Relaxed);
            if self.fail_show {
                return Err(ServiceError::message(
                    ServiceErrorCode::Unavailable,
                    "daemon refused Notify",
                ));
            }
            Ok(Box::new(FakePending(self.action)))
        }
    }
    struct FakePending(Option<&'static str>);
    impl Pending for FakePending {
        fn id(&self) -> u32 {
            77
        }

        fn wait(self: Box<Self>, callback: Box<dyn FnOnce(&str) + Send>) {
            if let Some(action) = self.0 {
                callback(action);
            }
        }
    }

    fn notice(thread: &str) -> CompletionNotice {
        CompletionNotice::finished("e".into(), "r".into(), thread.into(), "42".into())
    }

    #[test]
    fn acknowledgement_failure_is_an_error_and_not_activation() {
        let transport = Arc::new(FakeTransport {
            capabilities: vec!["actions".into()],
            fail_show: true,
            action: Some("default"),
            shows: AtomicUsize::new(0),
            replaces: Mutex::new(vec![]),
        });
        let clicks = Arc::new(AtomicUsize::new(0));
        let click_count = clicks.clone();
        let center = Center::with_transport(
            transport.clone(),
            Arc::new(move |_| {
                click_count.fetch_add(1, AtomicOrdering::Relaxed);
            }),
        );
        assert!(center.deliver(&notice("thread")).is_err());
        assert_eq!(transport.shows.load(AtomicOrdering::Relaxed), 1);
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(clicks.load(AtomicOrdering::Relaxed), 0);
    }

    #[test]
    fn default_activation_routes_the_thread_after_acknowledgement() {
        let transport = Arc::new(FakeTransport {
            capabilities: vec!["actions".into()],
            fail_show: false,
            action: Some("default"),
            shows: AtomicUsize::new(0),
            replaces: Mutex::new(vec![]),
        });
        let (tx, rx) = std::sync::mpsc::channel();
        let center = Center::with_transport(
            transport.clone(),
            Arc::new(move |thread| {
                tx.send(thread).unwrap();
            }),
        );
        center.deliver(&notice("thread-a")).unwrap();
        assert_eq!(transport.shows.load(AtomicOrdering::Relaxed), 1);
        assert_eq!(rx.recv_timeout(Duration::from_secs(1)).unwrap(), "thread-a");
    }

    #[test]
    fn dismissal_and_non_default_actions_do_not_activate() {
        for action in [Some("__closed"), Some("other")] {
            let transport = Arc::new(FakeTransport {
                capabilities: vec!["actions".into()],
                fail_show: false,
                action,
                shows: AtomicUsize::new(0),
                replaces: Mutex::new(vec![]),
            });
            let clicks = Arc::new(AtomicUsize::new(0));
            let click_count = clicks.clone();
            let center = Center::with_transport(
                transport,
                Arc::new(move |_| {
                    click_count.fetch_add(1, AtomicOrdering::Relaxed);
                }),
            );
            center.deliver(&notice("thread")).unwrap();
            std::thread::sleep(Duration::from_millis(20));
            assert_eq!(clicks.load(AtomicOrdering::Relaxed), 0);
        }
    }

    #[test]
    fn acknowledged_ids_become_stable_thread_replacements() {
        let transport = Arc::new(FakeTransport {
            capabilities: vec![],
            fail_show: false,
            action: None,
            shows: AtomicUsize::new(0),
            replaces: Mutex::new(vec![]),
        });
        let center = Center::with_transport(transport.clone(), Arc::new(|_| {}));
        center.deliver(&notice("a")).unwrap();
        center.deliver(&notice("a")).unwrap();
        center.deliver(&notice("b")).unwrap();
        assert_eq!(
            transport.replaces.lock().unwrap().as_slice(),
            [0, 77, 0],
            "the daemon's acknowledged id replaces only its own thread"
        );
    }
}

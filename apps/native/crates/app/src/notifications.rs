//! S114 agent notifications and their authorization outcome (N007), over
//! pm-services `surface_backing::authorization`. The agent panel's run loop
//! tells us a run was sent, finished or asked a question; the portable policy
//! decides, and the platform presenter delivers. `Sent` is recorded only when
//! the platform transport accepts the notification.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;

#[cfg(target_os = "linux")]
use linux as platform_impl;
#[cfg(target_os = "macos")]
use macos as platform_impl;

use gpui::*;
use pm_panel_agentpanel::runtime::Notice;
use pm_services::{
    Result as ServiceResult,
    surface_backing::authorization::{
        Authorization, AuthorizationHost, AuthorizationRequest, Capability, CompletionNotice,
        Delivery, NotificationContext, NotificationHost, Notifications,
    },
};
#[cfg(target_os = "linux")]
use std::sync::mpsc;
use std::{
    collections::HashMap,
    sync::{Arc, OnceLock},
};

static NOTICES: OnceLock<async_channel::Sender<(u64, Notice)>> = OnceLock::new();
static CLICKS: OnceLock<async_channel::Sender<String>> = OnceLock::new();

/// The sink one window's agent runtime reports to.
pub fn sink(window_key: u64) -> Arc<pm_builtins::NoticeSink> {
    Arc::new(move |notice| {
        if let Some(tx) = NOTICES.get() {
            let _ = tx.try_send((window_key, notice));
        }
    })
}

pub(super) fn click(thread: String) {
    if let Some(tx) = CLICKS.get() {
        let _ = tx.try_send(thread);
    }
}

#[cfg(target_os = "linux")]
enum LinuxJob {
    RunSent,
    Complete {
        notice: CompletionNotice,
        context: NotificationContext,
    },
    Activate(String),
    Export(CompletionNotice),
}

#[cfg(target_os = "linux")]
enum LinuxEvent {
    DeliveryFailed,
    Activate(CompletionNotice),
}

struct State {
    /// Linux D-Bus work is serialized on this worker: a stalled notification
    /// daemon can delay later notices, but never the GPUI thread.
    #[cfg(target_os = "linux")]
    jobs: Option<mpsc::Sender<LinuxJob>>,
    #[cfg(target_os = "macos")]
    policy: Notifications,
    #[cfg(target_os = "macos")]
    center: Option<platform_impl::Center>,
    /// Delivered notices by identifier (thread), for a click.
    #[cfg(target_os = "macos")]
    delivered: HashMap<String, CompletionNotice>,
}
impl Global for State {}

#[cfg(target_os = "linux")]
fn linux_worker(rx: mpsc::Receiver<LinuxJob>, events: async_channel::Sender<LinuxEvent>) {
    let Some(center) = platform_impl::Center::new() else {
        return;
    };
    center.refresh();
    let mut policy = Notifications::default();
    let mut delivered = HashMap::new();
    while let Ok(job) = rx.recv() {
        match job {
            LinuxJob::RunSent => {
                let mut host = Host(&center);
                let _ = policy.run_sent(&mut host);
            }
            LinuxJob::Complete { notice, context } => {
                match policy.complete(&mut Host(&center), &notice, context) {
                    Ok(Delivery::Sent) => {
                        delivered.insert(notice.identifier().to_owned(), notice);
                    }
                    Ok(_) => {}
                    Err(error) => {
                        eprintln!("Notification was not delivered: {error}");
                        let _ = events.try_send(LinuxEvent::DeliveryFailed);
                    }
                }
            }
            LinuxJob::Activate(thread) => {
                if let Some(notice) = delivered.get(&thread).cloned()
                    && policy.activate(&mut Host(&center), &notice).is_ok()
                {
                    let _ = events.try_send(LinuxEvent::Activate(notice));
                }
            }
            LinuxJob::Export(notice) => {
                if let Err(error) = center.deliver(&notice) {
                    eprintln!("Export notification was not delivered: {error}");
                    let _ = events.try_send(LinuxEvent::DeliveryFailed);
                }
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn install_platform(cx: &mut App) -> State {
    let (jobs_tx, jobs_rx) = mpsc::channel();
    let (events_tx, events_rx) = async_channel::unbounded();
    let jobs = std::thread::Builder::new()
        .name("powermove-notifications".into())
        .spawn(move || linux_worker(jobs_rx, events_tx))
        .map(|_| jobs_tx)
        .map_err(|error| eprintln!("Notification worker was not started: {error}"))
        .ok();
    cx.spawn(async move |cx| {
        while let Ok(event) = events_rx.recv().await {
            let _ = cx.update(|cx| match event {
                LinuxEvent::DeliveryFailed => {
                    crate::error_log::shared(cx).borrow_mut().push(
                        "Notifications",
                        "A notification could not be delivered by the desktop notification service.",
                    );
                    cx.refresh_windows();
                }
                LinuxEvent::Activate(notice) => platform_impl::activate_notice_window(&notice, cx),
            });
        }
    })
    .detach();
    State { jobs }
}

#[cfg(target_os = "macos")]
fn install_platform(cx: &mut App) -> State {
    let state = State {
        policy: Notifications::default(),
        center: platform_impl::Center::new(),
        delivered: HashMap::new(),
    };
    if let Some(center) = &state.center {
        center.refresh();
    }
    state
}

/// Once per app: listens for notices and notification clicks.
pub fn install(cx: &mut App) {
    if NOTICES.get().is_some() {
        return;
    }
    let (tx, rx) = async_channel::unbounded();
    let _ = NOTICES.set(tx);
    let (clicks_tx, clicks) = async_channel::unbounded();
    let _ = CLICKS.set(clicks_tx);
    let state = install_platform(cx);
    cx.set_global(state);
    cx.spawn(async move |cx| {
        while let Ok((window, notice)) = rx.recv().await {
            cx.update(|cx| handle(window, notice, cx));
        }
    })
    .detach();
    cx.spawn(async move |cx| {
        while let Ok(thread) = clicks.recv().await {
            cx.update(|cx| clicked(&thread, cx));
        }
    })
    .detach();
}

#[cfg(target_os = "linux")]
fn handle(window: u64, notice: Notice, cx: &mut App) {
    let (notice, stopped) = match notice {
        Notice::Sent { .. } => {
            if let Some(jobs) = &cx.global::<State>().jobs {
                let _ = jobs.send(LinuxJob::RunSent);
            }
            return;
        }
        Notice::Finished {
            thread,
            run,
            stopped,
        } => (
            CompletionNotice::finished(run.clone(), run, thread, window.to_string()),
            stopped,
        ),
        Notice::Question {
            thread,
            run,
            item,
            text,
        } => (
            CompletionNotice::question(item, run, thread, window.to_string(), &text),
            false,
        ),
    };
    let context = NotificationContext {
        enabled: true,
        frontmost: platform_impl::frontmost(cx),
        agent_visible: platform_impl::agent_visible(window, cx),
        stopped_by_user: stopped,
    };
    if let Some(jobs) = &cx.global::<State>().jobs {
        let _ = jobs.send(LinuxJob::Complete { notice, context });
    }
}

#[cfg(target_os = "macos")]
fn handle(window: u64, notice: Notice, cx: &mut App) {
    let state = cx.global_mut::<State>();
    let Some(center) = state.center.as_ref() else {
        return;
    };
    center.refresh();
    let mut host = Host(center);
    let (notice, stopped) = match notice {
        Notice::Sent { .. } => {
            let _ = state.policy.run_sent(&mut host);
            return;
        }
        Notice::Finished {
            thread,
            run,
            stopped,
        } => (
            CompletionNotice::finished(run.clone(), run, thread, window.to_string()),
            stopped,
        ),
        Notice::Question {
            thread,
            run,
            item,
            text,
        } => (
            CompletionNotice::question(item, run, thread, window.to_string(), &text),
            false,
        ),
    };
    let context = NotificationContext {
        enabled: true,
        frontmost: platform_impl::frontmost(cx),
        agent_visible: platform_impl::agent_visible(window, cx),
        stopped_by_user: stopped,
    };
    let state = cx.global_mut::<State>();
    let Some(center) = state.center.as_ref() else {
        return;
    };
    match state.policy.complete(&mut Host(center), &notice, context) {
        Ok(Delivery::Sent) => {
            state
                .delivered
                .insert(notice.identifier().to_owned(), notice);
        }
        Ok(_) => {}
        Err(error) => {
            eprintln!("Notification was not delivered: {error}");
            #[cfg(target_os = "linux")]
            crate::error_log::shared(cx).borrow_mut().push(
                "Notifications",
                "A notification could not be delivered by the desktop notification service.",
            );
        }
    }
}

#[cfg(target_os = "linux")]
fn clicked(thread: &str, _cx: &mut App) {
    if let Some(jobs) = &_cx.global::<State>().jobs {
        let _ = jobs.send(LinuxJob::Activate(thread.to_owned()));
    }
}

/// A click brings the thread's window forward with the Agent open.
#[cfg(target_os = "macos")]
fn clicked(thread: &str, cx: &mut App) {
    let state = cx.global::<State>();
    let Some(notice) = state.delivered.get(thread).cloned() else {
        return;
    };
    let Some(center) = state.center.as_ref() else {
        return;
    };
    let _ = state.policy.activate(&mut Host(center), &notice);
    platform_impl::activate_notice_window(&notice, cx);
}

struct Host<'a>(&'a platform_impl::Center);
impl AuthorizationHost for Host<'_> {
    fn status(&mut self, capability: Capability, _: &str) -> ServiceResult<Authorization> {
        Ok(match capability {
            Capability::Notifications => self.0.status(),
            _ => Authorization::Unavailable,
        })
    }
    fn request(&mut self, request: &AuthorizationRequest) -> ServiceResult<Authorization> {
        if request.capability == Capability::Notifications {
            self.0.request();
        }
        Ok(self.0.status())
    }
}
impl NotificationHost for Host<'_> {
    fn deliver(&mut self, notice: &CompletionNotice) -> ServiceResult<()> {
        self.0.deliver(notice)
    }
    /// The click itself is handled in `clicked`, which has the App.
    fn activate_thread(&mut self, _: &str, _: &str) -> ServiceResult<()> {
        Ok(())
    }
}

/// Generate Captions notices share the native presenter and only appear in the background.
#[cfg(target_os = "linux")]
pub fn captions_finished(success: bool, body: &str, cx: &mut App) {
    if platform_impl::frontmost(cx) {
        return;
    }
    let mut notice = CompletionNotice::finished(
        "captions".into(),
        "captions".into(),
        "captions".into(),
        String::new(),
    );
    notice.title = if success {
        "Captions complete"
    } else {
        "Caption generation failed"
    }
    .into();
    notice.body = body.into();
    if cx.has_global::<State>()
        && let Some(jobs) = &cx.global::<State>().jobs
    {
        let _ = jobs.send(LinuxJob::Export(notice));
    }
}

/// Export notices share the native presenter and only appear in the background.
pub fn export_finished(success: bool, body: &str, cx: &mut App) {
    if platform_impl::frontmost(cx) {
        return;
    }
    let mut notice = CompletionNotice::finished(
        "export".into(),
        "export".into(),
        "export".into(),
        String::new(),
    );
    notice.title = if success {
        "Export complete"
    } else {
        "Export failed"
    }
    .into();
    notice.body = body.into();
    #[cfg(target_os = "linux")]
    if let Some(state) = cx.try_global::<State>()
        && let Some(jobs) = &state.jobs
    {
        let _ = jobs.send(LinuxJob::Export(notice));
    }
    #[cfg(target_os = "macos")]
    if let Some(center) = cx.global::<State>().center.as_ref()
        && let Err(error) = center.deliver(&notice)
    {
        eprintln!("Export notification was not delivered: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pm_services::surface_backing::authorization::Authorization;
    use std::sync::{Arc, Mutex};

    #[derive(Clone)]
    struct FakeHost {
        authorization: Authorization,
        delivered: Arc<Mutex<Vec<String>>>,
        fail_next: Arc<Mutex<bool>>,
    }
    impl Default for FakeHost {
        fn default() -> Self {
            Self {
                authorization: Authorization::NotDetermined,
                delivered: Default::default(),
                fail_next: Default::default(),
            }
        }
    }
    impl AuthorizationHost for FakeHost {
        fn status(&mut self, capability: Capability, _: &str) -> ServiceResult<Authorization> {
            assert_eq!(capability, Capability::Notifications);
            Ok(self.authorization)
        }
        fn request(&mut self, _: &AuthorizationRequest) -> ServiceResult<Authorization> {
            Ok(self.authorization)
        }
    }
    impl NotificationHost for FakeHost {
        fn deliver(&mut self, notice: &CompletionNotice) -> ServiceResult<()> {
            if std::mem::replace(&mut *self.fail_next.lock().unwrap(), false) {
                return Err(pm_services::ServiceError::message(
                    pm_services::ServiceErrorCode::Unavailable,
                    "transport refused",
                ));
            }
            self.delivered
                .lock()
                .unwrap()
                .push(notice.identifier().to_owned());
            Ok(())
        }
        fn activate_thread(&mut self, _: &str, _: &str) -> ServiceResult<()> {
            Ok(())
        }
    }

    fn notice() -> CompletionNotice {
        CompletionNotice::finished("e".into(), "r".into(), "t".into(), "w".into())
    }
    fn context() -> NotificationContext {
        NotificationContext {
            enabled: true,
            frontmost: false,
            agent_visible: false,
            stopped_by_user: false,
        }
    }

    #[::core::prelude::v1::test]
    fn sent_is_recorded_only_after_transport_acknowledgement() {
        let mut policy = Notifications::default();
        let mut host = FakeHost {
            authorization: Authorization::Authorized,
            ..Default::default()
        };
        *host.fail_next.lock().unwrap() = true;
        assert!(policy.complete(&mut host, &notice(), context()).is_err());
        assert!(host.delivered.lock().unwrap().is_empty());
        assert_eq!(
            policy.complete(&mut host, &notice(), context()).unwrap(),
            Delivery::Sent
        );
        assert_eq!(host.delivered.lock().unwrap().as_slice(), ["t"]);
    }

    #[::core::prelude::v1::test]
    fn authorization_and_foreground_do_not_deliver() {
        let mut policy = Notifications::default();
        let mut host = FakeHost::default();
        assert_eq!(
            policy.complete(&mut host, &notice(), context()).unwrap(),
            Delivery::Authorization(Authorization::NotDetermined)
        );
        host.authorization = Authorization::Authorized;
        let mut foreground = context();
        foreground.frontmost = true;
        foreground.agent_visible = true;
        assert_eq!(
            policy.complete(&mut host, &notice(), foreground).unwrap(),
            Delivery::Foreground
        );
        assert!(host.delivered.lock().unwrap().is_empty());
    }
}

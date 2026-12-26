//! Linux uses the same account and billing protocol as the macOS host.
//! Account sessions are scoped to the editor profile and registry origin.
use crate::cloud_human::{self, HumanGate};
use crate::session::Controller;
use crate::store_window::store_origin;
use gpui::{App, Context, Global};
use pm_agents::inference::{Billing, BillingAnswer};
use pm_services::{
    ServiceError, ServiceErrorCode,
    surfaces::{
        agent_auth::{
            Account, CloudHost, CloudReply, CloudTask, CloudWork, Exchange, Secret, SessionPayload,
        },
        copy::{self, AuthError},
    },
    worker::ServiceWorker,
};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

include!("../cloud_http.rs");

struct DesktopVault {
    store: Arc<dyn pm_agents::edge::Secrets>,
    account: String,
}
const SERVICE: &str = "com.powermove.native Powermove Cloud";
impl Vault for DesktopVault {
    fn read(&self) -> Result<Option<Vec<u8>>, String> {
        self.store.read(SERVICE, &self.account)
    }
    fn write(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.store.write(SERVICE, &self.account, bytes)
    }
    fn delete(&mut self) -> Result<(), String> {
        self.store.delete(SERVICE, &self.account)
    }
}

fn open_browser(url: &str) -> bool {
    !store_origin::lane_launch() && pm_agents::account::open_in_browser(url).is_ok()
}

fn fetch(
    origin: &str,
    method: &str,
    path: &str,
    headers: Vec<(String, String)>,
    body: &[u8],
    deadline: Duration,
) -> pm_services::Result<pm_runtime_v8::FetchResponse> {
    use pm_agents::edge::{Chunk, NetRequest, ReqwestNet};
    let url = format!("{}{}", origin.trim_end_matches('/'), path);
    let headers: Vec<_> = headers
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let mut reply = pm_runtime_v8::FetchResponse {
        status: 0,
        url: url.clone(),
        headers: vec![],
        body: vec![],
    };
    let until = Instant::now() + deadline;
    let headers: Vec<(String, String)> = headers
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
    // ReqwestNet rejects redirects. The bearer never follows a Location header.
    ReqwestNet::stream_with_timeout(
        &NetRequest {
            method,
            url: &url,
            headers: &headers,
            body,
        },
        &Default::default(),
        &mut |chunk| {
            if Instant::now() > until {
                return Err("deadline".into());
            }
            match chunk {
                Chunk::Status(code) => reply.status = code,
                Chunk::Data(bytes) if reply.body.len() + bytes.len() <= 1 << 20 => {
                    reply.body.extend_from_slice(bytes)
                }
                Chunk::Data(_) => return Err("response too large".into()),
            }
            Ok(())
        },
        deadline,
    )
    .map_err(|_| ServiceError::message(ServiceErrorCode::Offline, "network"))?;
    Ok(reply)
}

enum SessionState {
    SignedOut,
    Ended,
    Unverified,
    Verified(Account),
}

impl SessionState {
    fn account(&self) -> Option<&Account> {
        match self {
            Self::Verified(account) => Some(account),
            _ => None,
        }
    }
}

struct Cloud {
    worker: ServiceWorker<Http>,
    session: SessionState,
    billing: Billed,
    busy: bool,
    revision: u64,
}
impl Global for Cloud {}

fn service(profile: &Path) -> Option<(Cloud, async_channel::Receiver<()>)> {
    let origin = store_origin::choose_origin(
        store_origin::local_cloud(),
        cfg!(debug_assertions),
        store_origin::lane_launch(),
    );
    if origin == store_origin::OFFLINE_ORIGIN {
        return None;
    }
    let profile = profile.to_owned();
    let (tx, rx) = async_channel::unbounded();
    let worker = ServiceWorker::start(move || {
        let mut key = blake3::Hasher::new();
        key.update(origin.as_bytes());
        key.update(profile.as_os_str().as_encoded_bytes());
        let vault = DesktopVault {
            account: key.finalize().to_hex().to_string(),
            store: crate::compile_agents::secrets(&profile),
        };
        Ok(Http::new(origin, Box::new(vault), profile).with_ended(tx))
    })
    .ok()?;
    crate::transcription::set_account(Arc::new(AeroAccount(worker.clone())));
    Some((
        Cloud {
            worker,
            session: SessionState::SignedOut,
            billing: Billed::default(),
            busy: false,
            revision: 0,
        },
        rx,
    ))
}

fn read_plan(host: &mut Http, account: Option<Account>) -> (Option<Account>, Billed) {
    let mut billed = Billed::default();
    if account.is_some() {
        billed.state = Some(match host.billing() {
            Ok(BillingAnswer::Billing(billing)) => Ok(Some(billing)),
            Ok(BillingAnswer::Missing) => Ok(None),
            Ok(BillingAnswer::SignedOut) => return (None, billed),
            Err(_) => Err(()),
        });
    }
    (account, billed)
}

fn publish_plan(account: Option<&Account>, billed: &Billed) {
    let signed_in = account.is_some();
    let aerolite = signed_in
        && matches!(&billed.state,
        Some(Ok(Some(b))) if b.subscribed() && b.status == Some(pm_agents::inference::Status::Active));
    pm_builtins::speech::set_plan(pm_builtins::speech::Plan {
        signed_in,
        aerolite,
    });
}

pub fn headless(profile: &Path) {
    let Some((cloud, _)) = service(profile) else {
        return;
    };
    let Ok(pending) = cloud.worker.submit(|host| {
        let account = host.refresh_account()?;
        Ok(read_plan(host, account))
    }) else {
        return;
    };
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        match pending.try_take() {
            Ok(Some((account, billed))) => return publish_plan(account.as_ref(), &billed),
            Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(10)),
            _ => return,
        }
    }
}

pub fn init(profile: &Path, cx: &mut App) {
    let Some((cloud, ended)) = service(profile) else {
        pm_builtins::speech::migrate(true);
        return;
    };
    cx.set_global(cloud);
    cx.spawn(async move |cx| {
        while ended.recv().await.is_ok() {
            cx.update(|cx| {
                let cloud = cx.global_mut::<Cloud>();
                cloud.session = SessionState::Ended;
                cloud.billing = Billed::default();
                changed(cx);
            });
        }
    })
    .detach();
    run(Action::Refresh, None, cx);
}
pub fn available(cx: &App) -> bool {
    cx.has_global::<Cloud>()
}
pub fn aero_account(cx: &App) -> Option<Arc<dyn pm_agents::inference::PowermoveAccount>> {
    let cloud = cx.try_global::<Cloud>()?;
    Some(Arc::new(AeroAccount(cloud.worker.clone())))
}
pub fn fact(cx: &App) -> Value {
    let Some(cloud) = cx.try_global::<Cloud>() else {
        return Value::Null;
    };
    let account = cloud.session.account();
    json!({"revision":cloud.revision, "signedIn":account.is_some(),
        "identity":account.map(Account::identity),"email":account.map(|a| &a.email),
        "rememberInstalls":account.map(|a| a.remember_installs),"busy":cloud.busy,
        "sessionEnded":matches!(cloud.session, SessionState::Ended),
        "unverified":matches!(cloud.session, SessionState::Unverified),
        "billing":account.map(|_| billing_fact(&cloud.billing))})
}
fn changed(cx: &mut App) {
    let cloud = cx.global_mut::<Cloud>();
    cloud.revision += 1;
    publish_plan(cloud.session.account(), &cloud.billing);
    if !cloud.busy {
        pm_builtins::speech::migrate(true);
    }
    cx.defer(|cx| {
        for editor in crate::entry::editors(cx) {
            editor.update(cx, |v, cx| v.update_builtins(cx));
        }
    });
}

enum Action {
    Refresh,
    Auth(CloudWork),
    Billing(&'static str, Option<String>),
    Delete(String),
}
enum Reply {
    Session(Option<Account>, Billed),
    Unverified,
    Code(String),
    Browser(String),
}
fn perform(host: &mut Http, action: Action) -> pm_services::Result<Reply> {
    // Verification stores the session before requesting the profile. Keep
    // sign-out available even if that request or a startup refresh fails.
    let checking = matches!(
        action,
        Action::Refresh | Action::Auth(CloudWork::VerifyEmail { .. })
    );
    match request(host, action) {
        Err(_) | Ok(Reply::Session(None, _)) if checking && host.signed_in() => {
            Ok(Reply::Unverified)
        }
        result => result,
    }
}

fn request(host: &mut Http, action: Action) -> pm_services::Result<Reply> {
    let account = match action {
        Action::Refresh => host.refresh_account()?,
        Action::Auth(work) => {
            let email = match &work {
                CloudWork::SendEmail { email } => Some(email.clone()),
                _ => None,
            };
            let ticket = pm_services::surfaces::Flight::default().start();
            let task = CloudTask::new(ticket, host.origin, work)
                .ok_or_else(|| ServiceError::message(ServiceErrorCode::Unavailable, "registry"))?;
            match task.run(host).result? {
                CloudReply::Sent => return Ok(Reply::Code(email.unwrap_or_default())),
                CloudReply::Account(account) => account,
                CloudReply::SignedOut => None,
            }
        }
        Action::Billing(page, plan) => {
            return host.billing_page(page, plan.as_deref()).map(Reply::Browser);
        }
        Action::Delete(email) => {
            if !host
                .refresh_account()?
                .is_some_and(|account| account.email == email)
            {
                return Err(ServiceError::message(
                    ServiceErrorCode::PermissionDenied,
                    "account changed",
                ));
            }
            host.delete_account()?;
            None
        }
    };
    let (account, billing) = read_plan(host, account);
    Ok(Reply::Session(account, billing))
}

fn run(action: Action, owner: Option<gpui::WeakEntity<Controller>>, cx: &mut App) {
    let Some(cloud) = cx.try_global::<Cloud>() else {
        return;
    };
    if cloud.busy {
        return;
    }
    let verifying = match &action {
        Action::Auth(CloudWork::VerifyEmail { email, .. }) => Some(email.clone()),
        _ => None,
    };
    let refreshing = matches!(action, Action::Refresh);
    let sending = matches!(action, Action::Auth(CloudWork::SendEmail { .. }));
    let signing_out = matches!(action, Action::Auth(CloudWork::SignOut) | Action::Delete(_));
    let pending = cloud.worker.submit(move |host| perform(host, action));
    cx.global_mut::<Cloud>().busy = true;
    changed(cx);
    let revision = cx.global::<Cloud>().revision;
    cx.spawn(async move |cx| {
        let result = match pending {
            Err(e) => Err(e),
            Ok(pending) => loop {
                match pending.try_take() {
                    Ok(Some(value)) => break Ok(value),
                    Err(e) => break Err(e),
                    Ok(None) => cx.background_executor().timer(Duration::from_millis(30)).await,
                }
            },
        };
        cx.update(|cx| {
            let cloud = cx.global_mut::<Cloud>();
            cloud.busy = false;
            // A rejection can arrive after the worker returns but before this poll.
            // Only the session-ended notification changes revision while busy.
            if refreshing && cloud.revision != revision {
                changed(cx);
                return;
            }
            let mut message = None;
            let mut prompt = None;
            match result {
                Ok(Reply::Session(account, billing)) => {
                    cloud.session = match account {
                        Some(account) => SessionState::Verified(account),
                        None if !signing_out && matches!(cloud.session, SessionState::Ended) => SessionState::Ended,
                        None => SessionState::SignedOut,
                    };
                    cloud.billing = billing;
                }
                Ok(Reply::Unverified) => {
                    cloud.session = SessionState::Unverified;
                    cloud.billing = Billed::default();
                    message = Some("Couldn’t verify the saved session. Retry or sign out in Settings › Account.".into());
                }
                Ok(Reply::Code(email)) => prompt = Some(Prompt::Code(email)),
                Ok(Reply::Browser(url)) => {
                    message = Some(if open_browser(&url) {
                        "Complete billing in your browser, then refresh the account plan.".into()
                    } else {
                        "Couldn’t open billing in the browser.".into()
                    });
                }
                Err(e) => {
                    message = Some(if sending || verifying.is_some() {
                        let code = e.to_string();
                        if matches!(code.as_str(), "api:unauthorized" | "api:bad_request") {
                            prompt = verifying.clone().map(Prompt::Code);
                        }
                        if e.code == ServiceErrorCode::Unavailable {
                            "Sign-in failed. Check that the desktop Secret Service is unlocked.".into()
                        } else {
                            code_error(&code, verifying.is_some())
                        }
                    } else {
                        "Couldn’t update the Powermove account. Check your connection and desktop Secret Service.".into()
                    });
                }
            }
            changed(cx);
            if let Some(editor) = owner.and_then(|w| w.upgrade()) {
                editor.update(cx, |v, cx| {
                    if let Some(message) = message {
                        v.note(message, cx);
                    }
                    if let Some(prompt) = prompt {
                        prompt.present(v, cx);
                    }
                });
            }
        });
    }).detach();
}

enum Prompt {
    Email,
    Code(String),
    Delete(String),
}

pub fn sign_in(cx: &mut App) {
    if available(cx)
        && let Some(editor) = crate::entry::editors(cx).first()
    {
        editor.update(cx, |v, cx| Prompt::Email.present(v, cx));
    }
}

impl Prompt {
    fn present(self, editor: &mut Controller, cx: &mut Context<Controller>) {
        use crate::surfaces::dialog_model::{
            Button, DialogId, Field, NativePiece, Surface, WindowId,
        };
        let (title, label, button, line) = match &self {
            Self::Email => ("Sign In to Powermove", "Email", "Send Code",
                "We’ll email you a six-digit sign-in code. You may be asked to verify in your browser.".to_owned()),
            Self::Code(email) => ("Sign In to Powermove", "Sign-in code", "Sign In",
                format!("Enter the six-digit code sent to {email}.")),
            Self::Delete(email) => ("Delete Powermove Account", "Email", "Delete Account",
                format!("This permanently deletes your account. Published extensions stay on the Store. Type {email} to confirm.")),
        };
        let mut field = Field::new("input", label, NativePiece::TextField, vec![String::new()]);
        field.secure = matches!(self, Self::Code(_));
        let mut surface = Surface::sheet(
            DialogId("powermove-account".into()),
            WindowId("settings".into()),
            title,
            vec![field],
            button,
        );
        surface.line = Some(line);
        surface.buttons = vec![Button::cancel(false), Button::action(button)];
        editor.close_settings_sheet(cx);
        let Some(open) = crate::linux::sheet::ActionSheet::present(editor, surface, cx) else {
            return;
        };
        let danger = editor.host.borrow().tokens.colors.danger;
        cx.spawn(async move |owner, cx| {
            while let Ok(action) = open.actions.recv().await {
                if action != "apply" {
                    open.close();
                    return;
                }
                let input = open.text("input").unwrap_or_default();
                let text = input.trim();
                let work = match &self {
                    Self::Email
                        if text
                            .split_once('@')
                            .is_some_and(|(a, b)| !a.is_empty() && !b.is_empty()) =>
                    {
                        Action::Auth(CloudWork::SendEmail {
                            email: text.to_owned(),
                        })
                    }
                    Self::Code(email)
                        if text.len() == 6 && text.bytes().all(|c| c.is_ascii_digit()) =>
                    {
                        Action::Auth(CloudWork::VerifyEmail {
                            email: email.clone(),
                            code: Secret::new(text.to_owned()),
                        })
                    }
                    Self::Delete(email) if text == email => Action::Delete(email.clone()),
                    _ => {
                        open.describe("input", "Check the value and try again.", danger);
                        continue;
                    }
                };
                open.close();
                cx.update(|cx| run(work, Some(owner), cx));
                break;
            }
        })
        .detach();
    }
}

impl Controller {
    pub(crate) fn cloud_command(&mut self, name: &str, cx: &mut Context<Self>) -> bool {
        if !matches!(
            name,
            "cloudSignIn"
                | "cloudSignOut"
                | "cloudPortal"
                | "cloudBilling"
                | "cloudDeleteAccount"
                | "cloudSubscribeOffered"
                | "cloudExtraUsage"
        ) && !name.starts_with("cloudCheckout")
        {
            return false;
        }
        let Some(cloud) = cx.try_global::<Cloud>() else {
            self.note("Powermove Cloud is unavailable in this build.".into(), cx);
            return true;
        };
        if cloud.busy {
            self.note("An account request is in progress.".into(), cx);
            return true;
        }
        let action = match name {
            "cloudSignIn" => {
                Prompt::Email.present(self, cx);
                return true;
            }
            "cloudSignOut" => Action::Auth(CloudWork::SignOut),
            "cloudDeleteAccount" => {
                if let Some(account) = cloud.session.account() {
                    Prompt::Delete(account.email.clone()).present(self, cx);
                }
                return true;
            }
            "cloudBilling" | "cloudCheckoutCancel" => Action::Refresh,
            "cloudPortal" => Action::Billing("portal", None),
            "cloudExtraUsage" => Action::Billing("extra-usage/checkout", None),
            _ if cloud.session.account().is_none() => {
                Prompt::Email.present(self, cx);
                return true;
            }
            _ => {
                let selected = name.strip_prefix("cloudCheckout.");
                let plan = cloud
                    .billing
                    .state
                    .as_ref()
                    .and_then(|state| state.as_ref().ok()?.as_ref())
                    .and_then(|billing| {
                        billing
                            .plans
                            .iter()
                            .find(|plan| selected.is_none_or(|id| id == plan.id))
                    });
                let Some(plan) = plan else {
                    self.note(
                        "Refresh your plan in Settings › Account before subscribing.".into(),
                        cx,
                    );
                    return true;
                };
                Action::Billing("checkout", Some(plan.id.clone()))
            }
        };
        run(action, Some(cx.weak_entity()), cx);
        true
    }
}

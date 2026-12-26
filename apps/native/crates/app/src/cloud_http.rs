// Shared account protocol for the Linux and macOS hosts. Each supplies the
// session vault, browser launcher, and HTTP transport for its platform.
/// Where the session token lives. Implementations never log what they hold.
pub trait Vault: Send {
    fn read(&self) -> Result<Option<Vec<u8>>, String>;
    fn write(&mut self, bytes: &[u8]) -> Result<(), String>;
    fn delete(&mut self) -> Result<(), String>;
}

/// `{origin, token, expiresAt}`, as the shipped app sealed it.
fn stored_token(vault: &dyn Vault, origin: &str) -> Option<Secret> {
    let bytes = vault.read().ok()??;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    let same = value["origin"].as_str().map(|o| o.trim_end_matches('/'))
        == Some(origin.trim_end_matches('/'));
    let live = value["expiresAt"]
        .as_str()
        .and_then(unix_seconds)
        .is_some_and(|expires| expires > now_ms() / 1000);
    (same && live)
        .then(|| value["token"].as_str().map(|t| Secret::new(t.to_owned())))
        .flatten()
}
/// Seconds since 1970 of `YYYY-MM-DDTHH:MM:SS…` (UTC).
fn unix_seconds(iso: &str) -> Option<u64> {
    let (date, time) = iso.split_once('T')?;
    let mut d = date.split('-').map(|p| p.parse::<u32>().ok());
    let day = pm_services::surfaces::store::civil_days((d.next()?? as i32, d.next()??, d.next()??));
    let mut t = time.get(..8)?.split(':').map(|p| p.parse::<u64>().ok());
    let seconds = t.next()?? * 3600 + t.next()?? * 60 + t.next()??;
    u64::try_from(day).ok().map(|d| d * 86_400 + seconds)
}
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

// ---- The registry ----

/// How long a registry request may take.
const REQUEST_DEADLINE: std::time::Duration = std::time::Duration::from_secs(30);
/// Telling the registry about a sign-out the Mac has already done.
const REVOKE_DEADLINE: std::time::Duration = std::time::Duration::from_secs(5);

/// The registry for the account: the Store's origin.
pub struct Http {
    origin: &'static str,
    vault: Box<dyn Vault>,
    clearances: cloud_human::Clearances,
    #[cfg(target_os = "macos")]
    profile: PathBuf,
    /// The browser check a protected route may ask for (`cloud_human`).
    human: std::sync::Arc<HumanGate>,
    /// Opens the check's page (the system browser; a lane build logs it).
    opener: std::sync::Arc<dyn Fn(&str) -> bool + Send + Sync>,
    /// How often the check's result is asked for, and for how long.
    poll: std::time::Duration,
    patience: std::time::Duration,
    /// Told when Powermove refuses the stored session (`session_ended`).
    ended: Option<async_channel::Sender<()>>,
}
impl Http {
    pub fn new(origin: &'static str, vault: Box<dyn Vault>, profile: PathBuf) -> Self {
        Self {
            origin,
            vault,
            clearances: cloud_human::Clearances::new(&profile),
            #[cfg(target_os = "macos")]
            profile,
            human: Default::default(),
            #[cfg(target_os = "macos")]
            opener: std::sync::Arc::new(crate::platform::open_url),
            #[cfg(target_os = "linux")]
            opener: std::sync::Arc::new(open_browser),
            poll: std::time::Duration::from_millis(1500),
            patience: std::time::Duration::from_secs(180),
            ended: None,
        }
    }
    /// Where the app hears that the session ended.
    pub(crate) fn with_ended(mut self, ended: async_channel::Sender<()>) -> Self {
        self.ended = Some(ended);
        self
    }
    /// Powermove refused the stored session (401): forgotten, as Sign Out
    /// does, and the app is told, so every surface shows signed out. Never a
    /// dead account left on screen.
    fn session_ended(&mut self, rejected: pm_agents::inference::Session) {
        if self.session() != Some(rejected) {
            return;
        }
        let _ = self.forget();
        if let Some(ended) = &self.ended {
            let _ = ended.try_send(());
        }
    }
    /// The gate the sign-in sheet watches and cancels.
    pub(crate) fn with_gate(mut self, gate: std::sync::Arc<HumanGate>) -> Self {
        self.human = gate;
        self
    }
    /// Tests: the browser stand-in and a quick poll.
    #[cfg(test)]
    pub(crate) fn with_browser(
        mut self,
        opener: impl Fn(&str) -> bool + Send + Sync + 'static,
        poll: std::time::Duration,
        patience: std::time::Duration,
    ) -> Self {
        self.opener = std::sync::Arc::new(opener);
        self.poll = poll;
        self.patience = patience;
        self
    }
    /// One request; a failure names only the registry's error code
    /// (`api:handle_taken`) or the transport, never a body or a token.
    pub(crate) fn call(
        &mut self,
        method: &str,
        path: &str,
        body: Option<Value>,
        auth: bool,
    ) -> pm_services::Result<Value> {
        let kind = body.as_ref().map(|_| "application/json".to_owned());
        let bytes = body.map(|b| b.to_string().into_bytes()).unwrap_or_default();
        self.send(method, path, bytes, kind, auth)
    }
    fn send(
        &mut self,
        method: &str,
        path: &str,
        body: Vec<u8>,
        kind: Option<String>,
        auth: bool,
    ) -> pm_services::Result<Value> {
        let session = if auth {
            Some(
                self.session().ok_or_else(|| {
                    ServiceError::message(ServiceErrorCode::PermissionDenied, "api:unauthorized")
                })?,
            )
        } else {
            None
        };
        let bearer = session.as_ref().map(|s| s.token.as_str());
        let sent = self.send_as(method, path, body, kind, bearer, REQUEST_DEADLINE);
        // The stored session refused (Sign Out's own revoke never comes
        // through here: it sends the token it already forgot).
        if let Some(rejected) = session
            && let Err(error) = &sent
            && error.code == ServiceErrorCode::PermissionDenied
            && error.to_string() == "api:unauthorized"
        {
            self.session_ended(rejected);
        }
        sent
    }
    /// One request with `bearer` (or none), given up after `deadline`.
    fn send_as(
        &mut self,
        method: &str,
        path: &str,
        body: Vec<u8>,
        kind: Option<String>,
        bearer: Option<&str>,
        deadline: std::time::Duration,
    ) -> pm_services::Result<Value> {
        #[cfg(all(target_os = "macos", debug_assertions))]
        if review_cloud() {
            return review::answer(method, path, &body);
        }
        let response = self.fetch(method, path, &body, &kind, bearer, None, deadline)?;
        // A protected route asks for a human: the browser check once, then
        // the request once more with its clearance (never a loop).
        let response = match cloud_human::challenge(response.status, &response.body) {
            Some(challenge) => {
                let clearance = match self.clearances.get(self.origin, &challenge.scope, now_ms()) {
                    Some(clearance) => clearance,
                    None => {
                        let clearance = self.verify_human(&challenge.ticket)?;
                        self.clearances.put(self.origin, &challenge.scope, &clearance, now_ms());
                        clearance
                    }
                };
                let retried = self.fetch(
                    method,
                    path,
                    &body,
                    &kind,
                    bearer,
                    Some(&clearance),
                    deadline,
                )?;
                if retried.status == 403 {
                    self.clearances.forget(self.origin, &challenge.scope);
                }
                retried
            }
            None => response,
        };
        let value: Value = serde_json::from_slice(&response.body).unwrap_or(Value::Null);
        if (200..300).contains(&response.status) {
            return Ok(value);
        }
        let code = value["error"]
            .as_str()
            .or_else(|| value["error"]["code"].as_str())
            .filter(|c| c.len() <= 40 && c.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'))
            .unwrap_or("unknown");
        let kind = match response.status {
            401 | 403 => ServiceErrorCode::PermissionDenied,
            404 | 410 => ServiceErrorCode::NotFound,
            408 | 502..=504 => ServiceErrorCode::Offline,
            400 | 409 | 422 => ServiceErrorCode::InvalidInput,
            _ => ServiceErrorCode::Unavailable,
        };
        Err(ServiceError::message(kind, format!("api:{code}")))
    }
    /// One request to the registry's own origin (the only place a bearer or
    /// a human clearance is ever sent).
    #[allow(clippy::too_many_arguments)]
    fn fetch(
        &self,
        method: &str,
        path: &str,
        body: &[u8],
        kind: &Option<String>,
        bearer: Option<&str>,
        human: Option<&str>,
        deadline: std::time::Duration,
    ) -> pm_services::Result<pm_runtime_v8::FetchResponse> {
        let mut headers = vec![(
            "X-Powermove-Client".to_owned(),
            format!("desktop/{}", env!("CARGO_PKG_VERSION")),
        )];
        if let Some(kind) = kind {
            headers.push(("Content-Type".into(), kind.clone()));
        }
        if let Some(token) = bearer {
            headers.push(("Authorization".into(), format!("Bearer {token}")));
        }
        if let Some(clearance) = human {
            headers.push(("X-Powermove-Human".into(), clearance.to_owned()));
        }
        #[cfg(target_os = "linux")]
        return fetch(self.origin, method, path, headers, body, deadline);
        #[cfg(target_os = "macos")]
        pm_compat_runner::net::send(
            pm_runtime_v8::FetchRequest {
                url: format!("{}{}", self.origin.trim_end_matches('/'), path),
                method: method.into(),
                headers,
                body: body.to_vec(),
                max_response_bytes: 1024 * 1024,
                deadline: std::time::Instant::now() + deadline,
            },
            pm_compat_runner::net::Reach::Origin(self.origin.into()),
        )
        .map_err(|_| ServiceError::message(ServiceErrorCode::Offline, "network"))
    }
    /// The browser check: its page opens with the ticket only, and its result
    /// is asked for until it passes, fails, the sheet cancels it or three
    /// minutes go by.
    fn verify_human(&mut self, ticket: &str) -> pm_services::Result<String> {
        let unverified =
            || ServiceError::message(ServiceErrorCode::PermissionDenied, "api:human_unverified");
        let page = url::Url::parse_with_params(
            &format!("{}/v1/human", self.origin.trim_end_matches('/')),
            [("ticket", ticket)],
        )
        .map_err(|_| unverified())?;
        let gate = self.human.clone();
        gate.start();
        struct End<'a>(&'a HumanGate);
        impl Drop for End<'_> {
            fn drop(&mut self) {
                self.0.end();
            }
        }
        let _end = End(&gate);
        if !(self.opener)(page.as_str()) {
            return Err(unverified());
        }
        let ask = json!({ "ticket": ticket }).to_string().into_bytes();
        let kind = Some("application/json".to_owned());
        let until = std::time::Instant::now() + self.patience;
        while std::time::Instant::now() < until {
            // Wait, a slice at a time, so Cancel stops it at once.
            let next = std::time::Instant::now() + self.poll;
            while std::time::Instant::now() < next {
                if gate.cancelled() {
                    return Err(ServiceError::message(
                        ServiceErrorCode::PermissionDenied,
                        "api:human_cancelled",
                    ));
                }
                std::thread::sleep(std::time::Duration::from_millis(50).min(self.poll));
            }
            let Ok(result) = self.fetch(
                "POST",
                "/v1/human/result",
                &ask,
                &kind,
                None,
                None,
                std::time::Duration::from_secs(10),
            ) else {
                continue;
            };
            match result.status {
                204 => continue,
                200..=299 => {
                    let value: Value = serde_json::from_slice(&result.body).unwrap_or_default();
                    return value["clearance"]
                        .as_str()
                        .filter(|c| !c.is_empty() && c.len() <= 2048)
                        .map(str::to_owned)
                        .ok_or_else(unverified);
                }
                _ => break,
            }
        }
        Err(unverified())
    }
    /// `POST` of git loose objects as `multipart/form-data`, one part per
    /// object named by its id (the registry's upload route).
    pub(crate) fn multipart(
        &mut self,
        path: &str,
        parts: &[(String, Vec<u8>)],
    ) -> pm_services::Result<Value> {
        let boundary = format!("powermove-{:016x}", now_ms());
        let mut body = Vec::new();
        for (sha, bytes) in parts {
            body.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{sha}\"; filename=\"{sha}\"\r\nContent-Type: application/x-git-loose-object\r\n\r\n").as_bytes());
            body.extend_from_slice(bytes);
            body.extend_from_slice(b"\r\n");
        }
        body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
        self.send(
            "POST",
            path,
            body,
            Some(format!("multipart/form-data; boundary={boundary}")),
            true,
        )
    }
    #[cfg(target_os = "macos")]
    fn cache_path(&self) -> PathBuf {
        self.profile.join("cloud/account.json")
    }
    /// A session that could not be removed must not silently survive sign-out.
    fn forget(&mut self) -> pm_services::Result<()> {
        #[cfg(target_os = "macos")]
        let _ = std::fs::remove_file(self.cache_path());
        self.vault
            .delete()
            .map_err(|_| ServiceError::message(ServiceErrorCode::Unavailable, "keychain"))
    }
    pub fn signed_in(&self) -> bool {
        stored_token(self.vault.as_ref(), self.origin).is_some()
    }
    /// The session Aero runs on, with the origin it belongs to. A
    /// development review account has no inference origin ("review").
    fn session(&self) -> Option<pm_agents::inference::Session> {
        let token = stored_token(self.vault.as_ref(), self.origin)?;
        #[cfg(all(target_os = "macos", debug_assertions))]
        if review_cloud() {
            return Some(pm_agents::inference::Session {
                origin: "review".into(),
                token: token.expose().to_owned(),
            });
        }
        Some(pm_agents::inference::Session {
            origin: self.origin.into(),
            token: token.expose().to_owned(),
        })
    }
    /// `DELETE /v1/me`, then the session is forgotten.
    pub fn delete_account(&mut self) -> pm_services::Result<()> {
        self.call("DELETE", "/v1/me", None, true)?;
        self.forget()
    }
    /// `GET /v2/billing`: the plan, this period's credits and what can be
    /// bought. A backend without the route says Missing.
    fn billing(&mut self) -> pm_services::Result<BillingAnswer> {
        match self.call("GET", pm_agents::inference::BILLING, None, true) {
            Ok(value) => pm_agents::inference::parse_billing(200, value.to_string().as_bytes())
                .map_err(|e| ServiceError::message(ServiceErrorCode::InvalidData, e)),
            Err(error) if error.code == ServiceErrorCode::NotFound => Ok(BillingAnswer::Missing),
            Err(error) if error.code == ServiceErrorCode::PermissionDenied => {
                Ok(BillingAnswer::SignedOut)
            }
            Err(error) => Err(error),
        }
    }
    /// `POST /v2/billing/checkout` or `/portal`: the Stripe page to open,
    /// when it is one of Stripe's (or, in a development build, the local
    /// stack's own page).
    fn billing_page(&mut self, page: &str, plan: Option<&str>) -> pm_services::Result<String> {
        let body = plan.map(|plan| json!({ "plan": plan }));
        let path = format!("{}/{page}", pm_agents::inference::BILLING);
        let value = self.call("POST", &path, body.or(Some(json!({}))), true)?;
        value["url"]
            .as_str()
            .and_then(billing_url)
            .ok_or_else(|| ServiceError::message(ServiceErrorCode::InvalidData, "billing_url"))
    }
    /// `POST /v1/support/ticket`: a one-time ticket (two minutes, single use) that signs this account in to the
    /// support page.
    fn support_ticket(&mut self) -> pm_services::Result<String> {
        let value = self.call("POST", "/v1/support/ticket", Some(json!({})), true)?;
        value["ticket"]
            .as_str()
            .filter(|t| {
                t.len() == 43
                    && t.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            })
            .map(str::to_owned)
            .ok_or_else(|| ServiceError::message(ServiceErrorCode::InvalidData, "support_ticket"))
    }
    /// Remember Installs: what the Store installed or removed on this Mac.
    pub fn record_install(&mut self, repo: &str, release: Option<&str>) -> pm_services::Result<()> {
        match release {
            Some(release) => self
                .call(
                    "POST",
                    "/v1/installs",
                    Some(json!({"repoId":repo,"releaseId":release})),
                    true,
                )
                .map(drop),
            None => self
                .call("DELETE", &format!("/v1/installs/{repo}"), None, true)
                .map(drop),
        }
    }
}
impl CloudHost for Http {
    fn origin(&self) -> &str {
        self.origin
    }
    fn exchange(&mut self, exchange: Exchange) -> pm_services::Result<SessionPayload> {
        let body = json!({"state":exchange.state.expose(),"token":exchange.token.expose(),
            "verifier":exchange.verifier.expose()});
        self.call("POST", "/v1/auth/desktop/exchange", Some(body), false)
            .map(SessionPayload::new)
    }
    fn verify_email(&mut self, email: &str, code: &Secret) -> pm_services::Result<SessionPayload> {
        let body = json!({"email":email,"otp":code.expose()});
        self.call("POST", "/v1/auth/email/verify", Some(body), false)
            .map(SessionPayload::new)
    }
    fn send_email(&mut self, email: &str) -> pm_services::Result<()> {
        self.call(
            "POST",
            "/v1/auth/email/send",
            Some(json!({ "email": email })),
            false,
        )
        .map(drop)
    }
    fn save_session(&mut self, session: SessionPayload, _: &str) -> pm_services::Result<()> {
        let session = session.expose();
        let (Some(token), Some(expires)) =
            (session["token"].as_str(), session["expiresAt"].as_str())
        else {
            return Err(ServiceError::message(
                ServiceErrorCode::InvalidData,
                "session",
            ));
        };
        let sealed =
            json!({"origin":self.origin.trim_end_matches('/'),"token":token,"expiresAt":expires});
        self.vault
            .write(sealed.to_string().as_bytes())
            .map_err(|e| ServiceError::message(ServiceErrorCode::Unavailable, e))
    }
    fn refresh_account(&mut self) -> pm_services::Result<Option<Account>> {
        if !self.signed_in() {
            return Ok(None);
        }
        let me = match self.call("GET", "/v1/me", None, true) {
            Ok(me) => me,
            // The registry ended the session.
            Err(error) if error.to_string() == "api:unauthorized" => return Ok(None),
            Err(error) => return Err(error),
        };
        // Telemetry joins this install to the account's others by its
        // opaque id (never the e-mail).
        if (!cfg!(target_os = "linux") || pm_telemetry::enabled())
            && let Some(id) = me["user"]["id"].as_str()
        {
            pm_telemetry::identify(id);
        }
        let account = Account {
            email: me["user"]["email"].as_str().unwrap_or_default().to_owned(),
            handle: me["publisher"]["handle"].as_str().map(str::to_owned),
            image: me["user"]["image"].as_str().map(str::to_owned),
            remember_installs: me["settings"]["rememberInstalls"].as_bool().unwrap_or(true),
        };
        #[cfg(target_os = "macos")]
        {
            let cache = self.cache_path();
            if let Some(parent) = cache.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::write(
                cache,
                json!({"origin":self.origin,"account":account}).to_string(),
            );
        }
        Ok(Some(account))
    }
    fn claim_handle(&mut self, handle: &str) -> pm_services::Result<()> {
        self.call(
            "POST",
            "/v1/me/handle",
            Some(json!({ "handle": handle })),
            true,
        )
        .map(drop)
    }
    fn remember_installs(&mut self, remember: bool) -> pm_services::Result<()> {
        self.call(
            "PATCH",
            "/v1/me/settings",
            Some(json!({ "rememberInstalls": remember })),
            true,
        )
        .map(drop)
    }
    /// This Mac forgets the session first, so Sign Out never waits on the
    /// network; then the registry is told, best effort, with the token it
    /// held (an env session's too: it is gone for the life of the process).
    fn sign_out(&mut self) -> pm_services::Result<()> {
        let token = stored_token(self.vault.as_ref(), self.origin);
        let forgotten = self.forget();
        if let Some(token) = token {
            let _ = self.send_as(
                "POST",
                "/v1/auth/sign-out",
                Vec::new(),
                None,
                Some(token.expose()),
                REVOKE_DEADLINE,
            );
        }
        forgotten
    }
}
/// The account cached for offline display, when it belongs to `origin`.
#[cfg(target_os = "macos")]
fn cached(profile: &Path, origin: &str) -> Option<Account> {
    let value: Value =
        serde_json::from_slice(&std::fs::read(profile.join("cloud/account.json")).ok()?).ok()?;
    (value["origin"] == origin)
        .then(|| serde_json::from_value(value["account"].clone()).ok())
        .flatten()
}

#[derive(Default)]
struct Billed {
    state: Option<Result<Option<Billing>, ()>>,
    /// Checkout or the Portal is open in the browser.
    waiting: Option<&'static str>,
    /// The page that is open: a repeat click opens it again, never a second
    /// Checkout.
    page: Option<String>,
    /// The last Subscribe or Manage Billing that failed, in words.
    error: Option<String>,
    read_at: Option<std::time::Instant>,
    reading: bool,
}

/// Settings › Account's plan card and credits (`pm_builtins` builds the rows).
fn billing_fact(billed: &Billed) -> Value {
    use pm_agents::inference::{Status, short_day};
    let billing = match &billed.state {
        None => return json!({"state":"loading"}),
        Some(Err(())) => return json!({"state":"error"}),
        Some(Ok(None)) => return json!({"state":"missing"}),
        Some(Ok(Some(billing))) => billing,
    };
    json!({"state":"ready","subscribed":billing.subscribed(),
        "plan":billing.plan.as_ref().map(|p| json!({"id":p.id,"name":p.name,"priceCents":p.price_cents})),
        "status":billing.status.map(|s| match s {
            Status::Active => "active",
            Status::PastDue => "past_due",
            Status::Canceled => "canceled",
        }),
        "cancelAtPeriodEnd":billing.cancel_at_period_end,
        "credits":{"included":billing.included,"used":billing.used,"remaining":billing.remaining},
        // One pool: what transcription used of it, beside inference.
        "usage":{"inference":billing.used.saturating_sub(billing.transcription),"transcription":billing.transcription.min(billing.used)},
        "resets":billing.resets().map(short_day),
        // The period's length in days: the daily chart's slots.
        "periodDays":billing.period.map(|(start, end)| {
            let days = |d: pm_agents::inference::Day| pm_services::surfaces::store::civil_days(d);
            (days(end) - days(start)).max(0)
        }),
        "daily":billing.daily.iter().map(|(day, credits)| json!([short_day(*day), credits])).collect::<Vec<_>>(),
        "plans":billing.plans.iter().map(|p| json!({"id":p.id,"name":p.name,"priceCents":p.price_cents,"credits":p.credits})).collect::<Vec<_>>(),
        "upgrade":billing.upgrade().map(|p| json!({"id":p.id,"name":p.name,"credits":p.credits})),
        // Extra usage: what is left (it never expires), whether Aero can
        // spend it now, and the pack Add Extra Usage… buys (only on an active
        // plan, the only one that can buy it).
        "extra":billing.extra.map(|e| json!({"remaining":e.remaining,"usable":e.usable,"paused":e.paused})),
        "extraPack":billing.extra_pack.filter(|_| billing.status == Some(Status::Active)
            && !billing.extra.is_some_and(|e| e.paused))
            .map(|p| json!({"credits":p.credits,"priceCents":p.price_cents,"maxQuantity":p.max_quantity})),
        "waiting":billed.waiting,"error":billed.error})
}
/// The Powermove account as Aero reads it: the session, asked of the
/// account's own worker each time (never cached), so a sign-out or another
/// account is seen by the next request. Called on workers, never on main.
#[derive(Clone)]
pub struct AeroAccount(ServiceWorker<Http>);
impl std::fmt::Debug for AeroAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AeroAccount")
    }
}
impl pm_agents::inference::PowermoveAccount for AeroAccount {
    fn ended_for(&self, rejected: &pm_agents::inference::Session) {
        let rejected = rejected.clone();
        // Compare and forget on the same worker that signs in and signs out.
        let _ = self.0.submit(move |host| {
            host.session_ended(rejected);
            Ok(())
        });
    }
    fn session(&self) -> Option<pm_agents::inference::Session> {
        let pending = self.0.submit(|host| Ok(host.session())).ok()?;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            match pending.try_take() {
                Ok(Some(session)) => return session,
                Ok(None) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                _ => return None,
            }
        }
    }
}
/// The Stripe page a billing call may open: Checkout or the Portal on
/// Stripe's own hosts over https, or a local stack's page in a build that
/// may use one. Kept canonical; nothing else is ever opened.
fn billing_url(raw: &str) -> Option<String> {
    let url = url::Url::parse(raw).ok()?;
    // Stripe's own Checkout links carry a `#…` fragment the page needs, so a
    // fragment is allowed on Stripe's hosts only.
    let plain = url.username().is_empty() && url.password().is_none();
    let stripe = url.scheme() == "https"
        && url.port().is_none()
        && matches!(
            url.host_str(),
            Some("checkout.stripe.com" | "billing.stripe.com")
        );
    let local = pm_agents::inference::LOCAL_ORIGINS
        && url.fragment().is_none()
        && url.scheme() == "http"
        && matches!(url.host_str(), Some("127.0.0.1" | "localhost"))
        && url.port().is_some();
    (plain && (stripe || local)).then(|| url.to_string())
}
pub(crate) fn code_error(code: &str, verifying: bool) -> String {
    if matches!(code, "api:human_unverified" | "api:human_cancelled") {
        return "Verification wasn’t completed. Try again.".into();
    }
    let error = match (verifying, code) {
        (_, "api:rate_limited") => AuthError::RateLimited,
        (_, "api:client_too_old") => AuthError::OldClient,
        (_, "network") => AuthError::Offline,
        (false, _) => AuthError::EmailRejected,
        (true, "api:unauthorized" | "api:bad_request") => AuthError::WrongCode,
        (true, "api:gone") => AuthError::ExpiredCode,
        (true, _) => AuthError::CheckCode,
    };
    copy::auth_error(error, "", "")
}

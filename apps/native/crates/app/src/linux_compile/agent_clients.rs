//! Linux controller Settings › Agents › Other Agent Apps.
//!
//! Registration, consent-file safety and the config writers stay in the
//! legacy-carried `linux::agent_clients` module (C27e removes that editor, not
//! these security primitives). This controller owns the prompts and publishes
//! the resulting facts to the application Settings runtime.
use crate::platform::PlatformIo;
use crate::seams::alert::{Alert, AlertHost, Button};
use crate::seams::window::WindowRef;
use crate::session::Controller;
use gpui::{App, AsyncApp, Context, Global, Window};
use pm_mcp::registration::{Action, Prepared, Registration, RegistrationConsent, Review};
use pm_services::surfaces::client_consent::{Answer, RecordWork};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::PathBuf};

use crate::linux::agent_clients::ProfileConsent;

struct Approved;
impl RegistrationConsent for Approved {
    fn ask(&self, _: &Review) -> pm_mcp::Result<pm_mcp::registration::Consent> {
        Ok(pm_mcp::registration::Consent::Approved)
    }
}

struct Clients {
    profile: PathBuf,
    info: Value,
    notes: BTreeMap<String, String>,
    busy: Option<String>,
    revision: u64,
}
impl Global for Clients {}

fn dev_home() -> Option<PathBuf> {
    #[cfg(debug_assertions)]
    if let Some(dev) = std::env::var_os("PM_DEV_AGENT_HOME") {
        return Some(PathBuf::from(dev));
    }
    std::env::var_os("HOME").map(PathBuf::from)
}

#[cfg(test)]
fn system(_profile: &std::path::Path) -> Result<Registration, String> {
    Err("Other agent apps are unavailable in headless tests.".into())
}

#[cfg(not(test))]
fn system(profile: &std::path::Path) -> Result<Registration, String> {
    let home = dev_home().ok_or("Powermove’s home folder is unknown.")?;
    let applications = if std::env::var_os("PM_DEV_AGENT_HOME").is_some() && cfg!(debug_assertions)
    {
        home.join("Applications")
    } else {
        PathBuf::from("/Applications")
    };
    let executable = std::env::current_exe().map_err(|error| error.to_string())?;
    crate::linux::agent_clients::registration(profile, &home, &applications, executable)
}

pub(crate) fn ensure(profile: PathBuf, cx: &mut App) {
    if cx.has_global::<Clients>() {
        return;
    }
    cx.set_global(Clients {
        profile,
        info: Value::Null,
        notes: BTreeMap::new(),
        busy: None,
        revision: 1,
    });
    refresh(cx);
}

pub(crate) fn refresh(cx: &mut App) {
    let Some(profile) = cx
        .try_global::<Clients>()
        .map(|clients| clients.profile.clone())
    else {
        return;
    };
    let task = cx
        .background_executor()
        .spawn(async move { system(&profile).map(|registration| registration.inspect()) });
    cx.spawn(async move |cx: &mut AsyncApp| {
        let info = task.await;
        cx.update(|cx| {
            if !cx.has_global::<Clients>() {
                return;
            }
            let clients = cx.global_mut::<Clients>();
            match info {
                Ok(info) => clients.info = info,
                Err(error) => {
                    clients.info = Value::Null;
                    clients.notes.insert("other".into(), error);
                }
            }
            changed(cx);
        });
    })
    .detach();
}

fn changed(cx: &mut App) {
    if let Some(clients) = cx.has_global::<Clients>().then(|| cx.global_mut::<Clients>()) {
        clients.revision += 1;
    }
    // Facts are read by each controller's application-runtime update. Defer:
    // a Settings action reaches here while its controller is already updating.
    cx.defer(|cx| {
        for controller in crate::entry::editors(cx) {
            controller.update(cx, |controller, cx| {
                controller.update_builtins(cx);
                controller.update_application_builtins(cx);
            });
        }
    });
}

pub(crate) fn fact(cx: &App) -> Value {
    let Some(clients) = cx.try_global::<Clients>() else {
        return Value::Null;
    };
    json!({"revision":clients.revision,"clients":clients.info["clients"],"notes":clients.notes,"busy":clients.busy})
}

fn client_name(info: &Value, id: &str) -> String {
    info["clients"]
        .as_array()
        .and_then(|clients| {
            clients
                .iter()
                .find(|client| client["id"].as_str() == Some(id))
                .cloned()
        })
        .and_then(|client| client["name"].as_str().map(str::to_owned))
        .unwrap_or_else(|| id.to_owned())
}

fn note(id: &str, note: String, cx: &mut App) {
    if let Some(clients) = cx.has_global::<Clients>().then(|| cx.global_mut::<Clients>()) {
        clients.notes.insert(id.to_owned(), note);
    }
    changed(cx);
}

fn run(id: String, add: bool, registration: Registration, plan: Prepared, cx: &mut App) {
    if let Some(clients) = cx.has_global::<Clients>().then(|| cx.global_mut::<Clients>()) {
        clients.busy = Some(id.clone());
    }
    changed(cx);
    let task = cx.background_executor().spawn(async move {
        registration
            .apply(plan, Some(&Approved))
            .map(|applied| if add { applied.next } else { "Removed.".into() })
            .map_err(|error| error.to_string())
    });
    cx.spawn(async move |cx: &mut AsyncApp| {
        let outcome = task.await.unwrap_or_else(|error| error);
        cx.update(|cx| {
            if let Some(clients) = cx.has_global::<Clients>().then(|| cx.global_mut::<Clients>()) {
                clients.busy = None;
                clients.notes.insert(id, outcome);
            }
            refresh(cx);
        });
    })
    .detach();
}

impl Controller {
    /// Add/remove rows write another application's configuration only after
    /// an explicit controller-hosted alert names exactly that change.
    pub(crate) fn compile_agent_client_request(
        &mut self,
        id: String,
        add: bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        ensure(self.profile.clone(), cx);
        if cx.global::<Clients>().busy.is_some() {
            return;
        }
        let profile = cx.global::<Clients>().profile.clone();
        let action = if add {
            Action::Connect
        } else {
            Action::Disconnect
        };
        let prepared = system(&profile).and_then(|registration| {
            registration
                .prepare(&id, action)
                .map(|plan| (registration, plan))
                .map_err(|error| error.to_string())
        });
        let (registration, plan) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                note(&id, error, cx);
                return;
            }
        };
        let name = client_name(&cx.global::<Clients>().info, &id);
        let review = plan.review();
        let change = if !review.changes {
            "No settings change is needed.".to_owned()
        } else if add {
            format!(
                "Powermove will add or update only its own entry in {} so it runs {} with this profile.",
                review.path.display(),
                review.command.display()
            )
        } else {
            format!(
                "Powermove will remove only its own entry from {}.",
                review.path.display()
            )
        };
        let (title, detail, confirm) = if add {
            (
                format!("Add Powermove to {name}?"),
                format!(
                    "{change}\n\n{name} can then use Powermove’s tools. Powermove changes only its own entry in {name}’s settings."
                ),
                "Add Powermove",
            )
        } else {
            (
                format!("Remove Powermove from {name}?"),
                format!("{change}\n\nPowermove removes only its own entry from {name}’s settings."),
                "Remove Powermove",
            )
        };
        let alert = Alert::new(
            title,
            detail,
            vec![
                Button::new(confirm, true).default(),
                Button::new("Cancel", false).cancel(),
            ],
        );
        let owner = WindowRef::new(self.shell_window_id(cx));
        let answer = self
            .compile_alert_host
            .borrow_mut()
            .show(&owner, alert, cx)
            .answer;
        cx.spawn(async move |this, cx| {
            let accepted = answer
                .recv()
                .await
                .ok()
                .flatten()
                .is_some_and(|outcome| outcome.action);
            let _ = this.update(cx, |controller, cx| {
                controller.finish_agent_client_request(id, add, accepted, registration, plan, cx);
            });
        })
        .detach();
    }

    fn finish_agent_client_request(
        &mut self,
        id: String,
        add: bool,
        accepted: bool,
        registration: Registration,
        plan: Prepared,
        cx: &mut Context<Self>,
    ) {
        if add && id == "claude-desktop" {
            let profile = cx.global::<Clients>().profile.clone();
            let answer = if accepted {
                Answer::Added
            } else {
                Answer::Declined
            };
            let mut store = ProfileConsent(profile);
            let recorded = if accepted {
                pm_services::surfaces::client_consent::RecordReply {
                    ticket: pm_services::surfaces::Flight::default().start(),
                    result: store.record_explicit_add(
                        pm_services::surfaces::client_consent::STORE_KEY,
                    ),
                }
            } else {
                RecordWork {
                    ticket: pm_services::surfaces::Flight::default().start(),
                    answer,
                }
                .run(&mut store)
            };
            if accepted {
                match recorded.result {
                    Ok(recorded) if recorded.answer == Answer::Added => {}
                    Ok(_) => {
                        note(
                            &id,
                            "Claude Desktop consent is not recorded as added.".into(),
                            cx,
                        );
                        return;
                    }
                    Err(error) => {
                        note(
                            &id,
                            format!("Could not record Claude Desktop consent: {error}"),
                            cx,
                        );
                        return;
                    }
                }
            }
        }
        if accepted {
            run(id, add, registration, plan, cx);
        }
    }

    /// Settings' manual-setup row copies the exact MCP server stanza, with
    /// this isolated profile in argv when one is in use.
    pub(crate) fn compile_copy_agent_client_setup(&mut self, cx: &mut Context<Self>) {
        ensure(self.profile.clone(), cx);
        let profile = cx
            .try_global::<Clients>()
            .map(|clients| clients.profile.clone());
        let inspection = profile
            .as_ref()
            .and_then(|profile| system(profile).ok())
            .map(|registration| registration.inspect());
        let executable = inspection
            .as_ref()
            .and_then(|info| info["command"].as_str().map(str::to_owned))
            .map(PathBuf::from)
            .or_else(|| std::env::current_exe().ok());
        let Some(executable) = executable else {
            return;
        };
        let args = inspection
            .as_ref()
            .map(|info| info["args"].clone())
            .filter(|args| args.is_array())
            .unwrap_or_else(|| {
                let mut args = vec![json!(pm_services::surfaces::agent_clients::MCP_FLAG)];
                if let Some(profile) = profile.as_ref() {
                    args.push(json!("--profile"));
                    args.push(json!(profile.to_string_lossy()));
                }
                json!(args)
            });
        let text = serde_json::to_string_pretty(&json!({"mcpServers":{"powermove":{
            "command": executable,
            "args": args
        }}}))
        .unwrap_or_default();
        crate::platform::linux::io(cx).write_clipboard_text(&text);
        note("other", "Copied.".into(), cx);
    }
}

//! Linux Settings › Agents › Other Agent Apps. Registration itself stays in
//! `pm-mcp`; this module supplies inspection facts, explicit consent, and the
//! clipboard setup action for the Linux shell.
use crate::platform::PlatformIo;
use gpui::{App, AsyncApp, Context, Global, Window};
use pm_mcp::registration::{Action, Consent, Prepared, Registration, RegistrationConsent, Review};
use pm_services::surfaces::client_consent::{Answer, ConsentStore, RecordWork, Recorded};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};

fn home() -> Option<PathBuf> {
    #[cfg(debug_assertions)]
    if let Some(dev) = std::env::var_os("PM_DEV_AGENT_HOME") {
        return Some(PathBuf::from(dev));
    }
    std::env::var_os("HOME").map(PathBuf::from)
}

fn claude_cli_environment(
    home: &Path,
    claude_config_dir: Option<&std::ffi::OsStr>,
) -> BTreeMap<String, String> {
    let mut vars = BTreeMap::from([("HOME".to_owned(), home.display().to_string())]);
    if let Some(config) = claude_config_dir.filter(|value| !value.is_empty()) {
        vars.insert(
            "CLAUDE_CONFIG_DIR".to_owned(),
            config.to_string_lossy().into_owned(),
        );
    }
    vars
}

pub(crate) fn registration(
    profile: &Path,
    home: &Path,
    applications: &Path,
    executable: PathBuf,
) -> Result<Registration, String> {
    let mut registration = Registration::new(
        home.to_owned(),
        profile.to_owned(),
        executable,
        applications.to_owned(),
    )
    .map_err(|e| e.to_string())?;
    let environment = pm_agents::launch::Environment::current(profile.to_owned(), vec![], vec![]);
    if let Some(claude) = environment.binary(pm_agents::runtime::Runtime::Claude) {
        let vars = claude_cli_environment(home, std::env::var_os("CLAUDE_CONFIG_DIR").as_deref());
        registration.claude_cli = Some(Arc::new(pm_mcp::registration_cli::NativeClaudeCli::new(
            claude,
            home.to_owned(),
            vars,
        )));
    }
    Ok(registration)
}

fn system(profile: &Path) -> Result<Registration, String> {
    let home = home().ok_or("Powermove’s home folder is unknown.")?;
    let applications = if std::env::var_os("PM_DEV_AGENT_HOME").is_some() && cfg!(debug_assertions)
    {
        home.join("Applications")
    } else {
        PathBuf::from("/Applications")
    };
    let executable = std::env::current_exe().map_err(|e| e.to_string())?;
    registration(profile, &home, &applications, executable)
}

struct Approved;
impl RegistrationConsent for Approved {
    fn ask(&self, _: &Review) -> pm_mcp::Result<Consent> {
        Ok(Consent::Approved)
    }
}

#[cfg(target_os = "linux")]
fn open_directory(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::{fd::FromRawFd, unix::ffi::OsStrExt};
    let path = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid path"))?;
    let fd = unsafe {
        libc::open(
            path.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { std::fs::File::from_raw_fd(fd) })
}

#[cfg(target_os = "linux")]
fn open_child_no_follow(
    directory: &std::fs::File,
    name: &str,
    flags: i32,
    mode: u32,
) -> std::io::Result<std::fs::File> {
    use std::os::fd::{AsRawFd, FromRawFd};
    let name = std::ffi::CString::new(name)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid name"))?;
    let fd = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            mode,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(unsafe { std::fs::File::from_raw_fd(fd) })
}

#[cfg(target_os = "linux")]
fn read_child_no_follow(directory: &std::fs::File, name: &str) -> std::io::Result<Option<Vec<u8>>> {
    use std::io::Read as _;
    let mut file = match open_child_no_follow(directory, name, libc::O_RDONLY | libc::O_NONBLOCK, 0) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "consent record is not a regular file",
        ));
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

/// Replace `name` atomically without ever opening a symlink at that path.
/// The temporary file is private, in the same directory, and renamed over the
/// destination only after its contents are durable.
#[cfg(target_os = "linux")]
fn write_child_atomic_no_follow(
    directory: &std::fs::File,
    name: &str,
    bytes: &[u8],
) -> std::io::Result<()> {
    use std::io::Write as _;
    use std::os::fd::AsRawFd;
    let unique = format!(
        ".{name}.tmp-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    );
    let result = (|| {
        let mut file = open_child_no_follow(
            directory,
            &unique,
            libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY,
            0o600,
        )?;
        file.write_all(bytes)?;
        file.sync_all()?;
        let from = std::ffi::CString::new(unique.as_str()).unwrap();
        let to = std::ffi::CString::new(name).unwrap();
        if unsafe {
            libc::renameat(
                directory.as_raw_fd(),
                from.as_ptr(),
                directory.as_raw_fd(),
                to.as_ptr(),
            )
        } != 0
        {
            return Err(std::io::Error::last_os_error());
        }
        directory.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let unique = std::ffi::CString::new(unique).unwrap();
        unsafe {
            libc::unlinkat(directory.as_raw_fd(), unique.as_ptr(), 0);
        }
    }
    result
}

pub(crate) struct ProfileConsent(pub PathBuf);
impl ProfileConsent {
    fn record(
        &mut self,
        key: &str,
        answer: Answer,
        replace_declined: bool,
    ) -> pm_services::Result<Recorded> {
        let directory = open_directory(&self.0)?;
        let bytes = read_child_no_follow(&directory, "agent-clients.json")?;
        let mut stored: Value = bytes
            .as_deref()
            .and_then(|bytes| serde_json::from_slice(bytes).ok())
            .unwrap_or_else(|| json!({}));
        if let Ok(previous) = serde_json::from_value::<Answer>(stored[key].clone()) {
            let explicit_reapproval = replace_declined
                && answer == Answer::Added
                && previous == Answer::Declined;
            if !explicit_reapproval {
                return Ok(Recorded {
                    answer: previous,
                    fresh: false,
                });
            }
        }
        stored[key] = serde_json::to_value(answer).unwrap_or_default();
        write_child_atomic_no_follow(
            &directory,
            "agent-clients.json",
            stored.to_string().as_bytes(),
        )?;
        Ok(Recorded {
            answer,
            fresh: true,
        })
    }

    /// A later explicit Settings approval supersedes an earlier Cancel. The
    /// file replacement itself remains atomic; Cancel still uses record_once
    /// and never overwrites an existing approval.
    pub(crate) fn record_explicit_add(&mut self, key: &str) -> pm_services::Result<Recorded> {
        self.record(key, Answer::Added, true)
    }
}
impl ConsentStore for ProfileConsent {
    fn record_once(&mut self, key: &str, answer: Answer) -> pm_services::Result<Recorded> {
        self.record(key, answer, false)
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

pub(crate) fn init(profile: PathBuf, cx: &mut App) {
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
    let profile = cx.global::<Clients>().profile.clone();
    let task = cx
        .background_executor()
        .spawn(async move { system(&profile).map(|registration| registration.inspect()) });
    cx.spawn(async move |cx: &mut AsyncApp| {
        let info = task.await;
        cx.update(|cx| {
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
    cx.global_mut::<Clients>().revision += 1;
    cx.defer(super::routing::publish_agent_client_facts);
}

pub(crate) fn fact(cx: &App) -> Value {
    let Some(clients) = cx.try_global::<Clients>() else {
        return Value::Null;
    };
    json!({"revision":clients.revision,"clients":clients.info["clients"],"notes":clients.notes,"busy":clients.busy})
}

/// Every mutation is explicitly confirmed in a keyboard-operable platform
/// prompt before a client config is written. Claude Desktop's answer is also
/// recorded in the profile before registration runs.
pub(crate) fn request(id: String, add: bool, window: &mut Window, cx: &mut Context<super::Editor>) {
    if !cx.has_global::<Clients>() || cx.global::<Clients>().busy.is_some() {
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
            cx.global_mut::<Clients>().notes.insert(id, error);
            changed(cx);
            return;
        }
    };
    let client = cx.global::<Clients>().info["clients"]
        .as_array()
        .and_then(|clients| {
            clients
                .iter()
                .find(|client| client["id"].as_str() == Some(id.as_str()))
                .cloned()
        })
        .unwrap_or_else(|| json!({"name": id.clone()}));
    let name = client["name"].as_str().unwrap_or(id.as_str());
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
    let answer = window.prompt(
        gpui::PromptLevel::Warning,
        &title,
        Some(&detail),
        &[confirm, "Cancel"],
        cx,
    );
    let handle = window.window_handle();
    cx.spawn(async move |editor, cx| {
        let accepted = answer.await.ok() == Some(0);
        let _ = handle.update(cx, |_, _, cx| {
            editor.update(cx, |_, cx| {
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
                            result: store
                                .record_explicit_add(pm_services::surfaces::client_consent::STORE_KEY),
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
                                cx.global_mut::<Clients>().notes.insert(
                                    id.clone(),
                                    "Claude Desktop consent is not recorded as added.".into(),
                                );
                                changed(cx);
                                return;
                            }
                            Err(error) => {
                                cx.global_mut::<Clients>().notes.insert(
                                    id.clone(),
                                    format!("Could not record Claude Desktop consent: {error}"),
                                );
                                changed(cx);
                                return;
                            }
                        }
                    }
                }
                if accepted {
                    run(id, add, cx, registration, plan);
                }
            })
        });
    })
    .detach();
}

fn run(id: String, add: bool, cx: &mut App, registration: Registration, plan: Prepared) {
    let clients = cx.global_mut::<Clients>();
    clients.busy = Some(id.clone());
    changed(cx);
    let task = cx.background_executor().spawn({
        let id = id.clone();
        async move {
            let _ = id;
            registration
                .apply(plan, Some(&Approved))
                .map(|applied| if add { applied.next } else { "Removed.".into() })
                .map_err(|error| error.to_string())
        }
    });
    cx.spawn(async move |cx: &mut AsyncApp| {
        let note = task.await.unwrap_or_else(|error| error);
        cx.update(|cx| {
            let clients = cx.global_mut::<Clients>();
            clients.busy = None;
            clients.notes.insert(id, note);
            refresh(cx);
        });
    })
    .detach();
}

pub(crate) fn copy_setup(cx: &mut App) {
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
    if cx.has_global::<Clients>() {
        cx.global_mut::<Clients>()
            .notes
            .insert("other".into(), "Copied.".into());
        changed(cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn claude_consent_is_atomic_private_and_does_not_follow_a_link() {
        let temporary = tempfile::tempdir().unwrap();
        let profile = temporary.path().join("profile");
        std::fs::create_dir(&profile).unwrap();
        let outside = temporary.path().join("outside.json");
        std::fs::write(&outside, b"preserve").unwrap();
        symlink(&outside, profile.join("agent-clients.json")).unwrap();

        let mut store = ProfileConsent(profile.clone());
        assert!(
            store
                .record_once("externalClients.claudeDesktop", Answer::Added)
                .is_err(),
            "an existing symlinked consent record is untrusted"
        );
        assert_eq!(std::fs::read(&outside).unwrap(), b"preserve");

        std::fs::remove_file(profile.join("agent-clients.json")).unwrap();
        let recorded = store
            .record_once("externalClients.claudeDesktop", Answer::Added)
            .unwrap();
        assert!(recorded.fresh);
        let path = profile.join("agent-clients.json");
        assert!(
            !std::fs::symlink_metadata(&path)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let stored: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(stored["externalClients.claudeDesktop"], "added");
    }

    #[test]
    fn claude_cli_environment_carries_claude_config_dir() {
        let temporary = tempfile::tempdir().unwrap();
        let home = temporary.path().join("home");
        let config = temporary.path().join("claude-config");
        let vars = claude_cli_environment(&home, Some(config.as_os_str()));
        assert_eq!(vars["HOME"], home.display().to_string());
        assert_eq!(vars["CLAUDE_CONFIG_DIR"], config.display().to_string());
    }

    #[test]
    fn explicit_settings_approval_replaces_cancel_but_cancel_never_replaces_approval() {
        let root = std::env::temp_dir().join(pm_kernel::new_id("agent-consent-test"));
        std::fs::create_dir_all(&root).unwrap();
        let mut store = ProfileConsent(root.clone());
        let first = store
            .record_once(pm_services::surfaces::client_consent::STORE_KEY, Answer::Declined)
            .unwrap();
        assert!(first.fresh);
        let approved = store
            .record_explicit_add(pm_services::surfaces::client_consent::STORE_KEY)
            .unwrap();
        assert!(approved.fresh);
        assert_eq!(approved.answer, Answer::Added);
        let cancel = store
            .record_once(pm_services::surfaces::client_consent::STORE_KEY, Answer::Declined)
            .unwrap();
        assert!(!cancel.fresh);
        assert_eq!(cancel.answer, Answer::Added);
        let _ = std::fs::remove_dir_all(root);
    }
}

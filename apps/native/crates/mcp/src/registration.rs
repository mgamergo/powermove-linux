//! Explicit native registration, never launch-time setup. Review is read-only;
//! Claude Desktop changes require a host consent decision before any write.
use crate::{Error, Result};
use serde_json::{Value, json};
use std::os::{
    fd::AsRawFd,
    unix::fs::{OpenOptionsExt, PermissionsExt},
};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
};
const FLAG: &str = "--powermove-mcp";
const LIMIT: u64 = 16 * 1024 * 1024;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Connect,
    Disconnect,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Format {
    Servers,
    Vscode,
    Opencode,
    Codex,
    ClaudeCode,
}

#[cfg(target_os = "linux")]
const CLAUDE_DESKTOP_CONFIG: &str = ".config/Claude/claude_desktop_config.json";
#[cfg(target_os = "macos")]
const CLAUDE_DESKTOP_CONFIG: &str = "Library/Application Support/Claude/claude_desktop_config.json";
#[cfg(target_os = "linux")]
const CLAUDE_DESKTOP_INSTALLED: &[&str] = &[".config/Claude"];
#[cfg(target_os = "macos")]
const CLAUDE_DESKTOP_INSTALLED: &[&str] = &[
    "/Applications/Claude.app",
    "Applications/Claude.app",
    "Library/Application Support/Claude",
];
#[cfg(target_os = "linux")]
const VSCODE_CONFIG: &str = ".config/Code/User/mcp.json";
#[cfg(target_os = "macos")]
const VSCODE_CONFIG: &str = "Library/Application Support/Code/User/mcp.json";
#[cfg(target_os = "linux")]
const VSCODE_INSTALLED: &[&str] = &[".config/Code/User"];
#[cfg(target_os = "macos")]
const VSCODE_INSTALLED: &[&str] = &[
    "/Applications/Visual Studio Code.app",
    "Library/Application Support/Code/User",
];

struct Spec {
    id: &'static str,
    name: &'static str,
    detail: &'static str,
    config: &'static str,
    format: Format,
    installed: &'static [&'static str],
    restart: &'static str,
}
const SPECS: &[Spec] = &[
    Spec {
        id: "claude-code",
        name: "Claude Code",
        detail: "Your Claude plan, in the terminal or your editor.",
        config: ".claude.json",
        format: Format::ClaudeCode,
        installed: &[".claude.json", ".claude"],
        restart: "Start a new Claude Code session to use it.",
    },
    Spec {
        id: "codex",
        name: "Codex",
        detail: "Your ChatGPT plan, in the Codex app or CLI.",
        config: ".codex/config.toml",
        format: Format::Codex,
        installed: &[".codex", "/Applications/Codex.app"],
        restart: "Start a new Codex session to use it.",
    },
    Spec {
        id: "claude-desktop",
        name: "Claude",
        detail: "Your Claude plan, in the Claude app.",
        config: CLAUDE_DESKTOP_CONFIG,
        format: Format::Servers,
        installed: CLAUDE_DESKTOP_INSTALLED,
        restart: "Quit and reopen Claude to use it.",
    },
    Spec {
        id: "gemini-cli",
        name: "Gemini CLI",
        detail: "Your Google account or Gemini plan.",
        config: ".gemini/settings.json",
        format: Format::Servers,
        installed: &[".gemini"],
        restart: "Start a new Gemini CLI session to use it.",
    },
    Spec {
        id: "cursor",
        name: "Cursor",
        detail: "Your Cursor plan.",
        config: ".cursor/mcp.json",
        format: Format::Servers,
        installed: &["/Applications/Cursor.app", ".cursor"],
        restart: "Restart Cursor to use it.",
    },
    Spec {
        id: "vscode",
        name: "VS Code",
        detail: "GitHub Copilot’s agent mode.",
        config: VSCODE_CONFIG,
        format: Format::Vscode,
        installed: VSCODE_INSTALLED,
        restart: "Reload VS Code to use it.",
    },
    Spec {
        id: "windsurf",
        name: "Windsurf",
        detail: "Your Windsurf plan.",
        config: ".codeium/windsurf/mcp_config.json",
        format: Format::Servers,
        installed: &["/Applications/Windsurf.app", ".codeium/windsurf"],
        restart: "Restart Windsurf to use it.",
    },
    Spec {
        id: "lm-studio",
        name: "LM Studio",
        detail: "Models on this Mac, in LM Studio’s chat.",
        config: ".lmstudio/mcp.json",
        format: Format::Servers,
        installed: &["/Applications/LM Studio.app", ".lmstudio"],
        restart: "Turn Powermove on under Integrations in LM Studio’s chat.",
    },
    Spec {
        id: "opencode",
        name: "OpenCode",
        detail: "Any provider you use in OpenCode.",
        config: ".config/opencode/opencode.json",
        format: Format::Opencode,
        installed: &[".config/opencode"],
        restart: "Start a new OpenCode session to use it.",
    },
];
/// A safe review record contains no existing configuration or credentials.
#[derive(Clone, Debug)]
pub struct Review {
    pub client_id: String,
    pub path: PathBuf,
    pub command: PathBuf,
    pub action: Action,
    pub changes: bool,
}
pub enum Consent {
    Approved,
    Denied,
}
pub trait RegistrationConsent: Send + Sync {
    fn ask(&self, review: &Review) -> Result<Consent>;
}
pub trait ClaudeCli: Send + Sync {
    fn run_mcp(&self, args: &[String]) -> Result<()>;
}
pub struct Registration {
    home: PathBuf,
    profile: PathBuf,
    executable: PathBuf,
    applications: PathBuf,
    #[cfg(target_os = "linux")]
    claude_config_dir: Option<PathBuf>,
    #[cfg(target_os = "linux")]
    codex_home: Option<PathBuf>,
    pub claude_cli: Option<Arc<dyn ClaudeCli>>,
}
pub struct Prepared {
    review: Review,
    before: Option<Vec<u8>>,
    after: Option<Vec<u8>>,
    custom: bool,
    connected: bool,
    issuer: String,
}
impl Prepared {
    pub fn review(&self) -> &Review {
        &self.review
    }
}
#[derive(Debug)]
pub struct Applied {
    pub changed: bool,
    pub archive: Option<PathBuf>,
    pub next: String,
}

#[cfg(target_os = "linux")]
fn config_relative(home: &Path, relative: &str) -> PathBuf {
    let Some(rest) = relative.strip_prefix(".config/") else {
        return home.join(relative);
    };
    let real_home = std::env::var_os("HOME").map(PathBuf::from);
    let registration_is_real_home =
        real_home
            .as_ref()
            .is_some_and(|real| match (real.canonicalize(), home.canonicalize()) {
                (Ok(real), Ok(home)) => real == home,
                _ => false,
            });
    if registration_is_real_home
        && let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    {
        return xdg.join(rest);
    }
    home.join(relative)
}

#[cfg(target_os = "linux")]
fn nonempty_env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
}

#[cfg(target_os = "linux")]
fn registration_executable(executable: PathBuf) -> PathBuf {
    let Some(appimage) = std::env::var_os("APPIMAGE").map(PathBuf::from) else {
        return executable;
    };
    if !appimage.is_file() {
        return executable;
    }
    if appimage.is_absolute() {
        appimage
    } else {
        appimage.canonicalize().unwrap_or(executable)
    }
}
#[cfg(not(target_os = "linux"))]
fn registration_executable(executable: PathBuf) -> PathBuf {
    executable
}

fn launch_args(profile: &Path) -> Vec<String> {
    #[cfg(target_os = "linux")]
    {
        return vec![
            FLAG.into(),
            "--profile".into(),
            profile.to_string_lossy().into_owned(),
        ];
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = profile;
        vec![FLAG.into()]
    }
}

fn claude_remove_args() -> Vec<String> {
    ["remove", "--scope", "user", "powermove"]
        .map(str::to_owned)
        .into()
}

fn claude_add_args(executable: &Path, profile: &Path) -> Vec<String> {
    let mut command = vec![
        "add".into(),
        "--scope".into(),
        "user".into(),
        "powermove".into(),
        "--".into(),
        executable.to_string_lossy().into_owned(),
    ];
    command.extend(launch_args(profile));
    command
}

fn validate_claude_add_args(args: &[String], executable: &Path, profile: &Path) -> Result<()> {
    let fixed = ["add", "--scope", "user", "powermove", "--"];
    let valid = executable.to_str().is_some()
        && profile.to_str().is_some()
        && args.len() == fixed.len() + 1 + launch_args(profile).len()
        && args[..fixed.len()] == fixed.map(str::to_owned)[..]
        && args[fixed.len()] == executable.to_str().unwrap()
        && args[fixed.len() + 1..] == launch_args(profile)[..];
    if !valid {
        return Err(Error::invalid(
            "Refusing Claude Code registration: the computed launch arguments do not exactly match the reviewed Powermove launch.",
        ));
    }
    Ok(())
}

fn validate_claude_remove_args(args: &[String]) -> Result<()> {
    if args != ["remove", "--scope", "user", "powermove"] {
        return Err(Error::invalid(
            "Refusing Claude Code registration: the computed removal arguments do not match the reviewed Powermove connection.",
        ));
    }
    Ok(())
}

impl Registration {
    pub fn new(
        home: PathBuf,
        profile: PathBuf,
        executable: PathBuf,
        applications: PathBuf,
    ) -> Result<Self> {
        if [&home, &profile, &executable, &applications]
            .iter()
            .any(|p| !p.is_absolute())
        {
            return Err(Error::invalid("Powermove’s location is unknown."));
        }
        Ok(Self {
            home: home.canonicalize()?,
            profile: profile.canonicalize()?,
            executable: registration_executable(executable),
            applications,
            #[cfg(target_os = "linux")]
            claude_config_dir: nonempty_env_path("CLAUDE_CONFIG_DIR"),
            #[cfg(target_os = "linux")]
            codex_home: nonempty_env_path("CODEX_HOME"),
            claude_cli: None,
        })
    }

    /// Tests and native hosts may supply the provider-specific locations they
    /// captured at launch. Precedence matches user MCP loading: explicit
    /// CLAUDE_CONFIG_DIR/CODEX_HOME first, then HOME.
    #[cfg(target_os = "linux")]
    pub fn with_config_environment(
        mut self,
        claude_config_dir: Option<PathBuf>,
        codex_home: Option<PathBuf>,
    ) -> Self {
        self.claude_config_dir = claude_config_dir.filter(|p| !p.as_os_str().is_empty());
        self.codex_home = codex_home.filter(|p| !p.as_os_str().is_empty());
        self
    }
    fn issuer(&self) -> String {
        pm_model::hash::sha256_hex(
            format!(
                "{}\0{}\0{}",
                self.home.display(),
                self.profile.display(),
                self.executable.display()
            )
            .as_bytes(),
        )
    }
    fn spec(id: &str) -> Result<&'static Spec> {
        SPECS
            .iter()
            .find(|s| s.id == id)
            .ok_or_else(|| Error::invalid("Unknown agent app."))
    }
    fn file(&self, spec: &Spec) -> PathBuf {
        #[cfg(target_os = "linux")]
        {
            if spec.id == "claude-code"
                && let Some(config) = &self.claude_config_dir
            {
                return config.join(".claude.json");
            }
            if spec.id == "codex"
                && let Some(codex) = &self.codex_home
            {
                return codex.join("config.toml");
            }
            config_relative(&self.home, spec.config)
        }
        #[cfg(not(target_os = "linux"))]
        {
            self.home.join(spec.config)
        }
    }
    pub fn inspect(&self) -> Value {
        json!({"clients":SPECS.iter().map(|s|{
   let installed=s.installed.iter().any(|p|{
    let file=if let Some(name)=p.strip_prefix("/Applications/"){self.applications.join(name)}else{
     #[cfg(target_os = "linux")]
     {
      if *p == ".codex" && let Some(codex) = &self.codex_home {
       codex.clone()
      } else if *p == ".claude" && let Some(config) = &self.claude_config_dir {
       config.clone()
      } else {
       config_relative(&self.home,p)
      }
     }
     #[cfg(not(target_os = "linux"))]
     { self.home.join(p) }
    };
    fs::symlink_metadata(file).is_ok()
   });
   let (state,custom)=if !installed {("not-installed",false)}else{match read(&self.file(s)).and_then(|v|state(s,v.as_deref(),&self.executable,&self.profile,&self.file(s),ownership_receipt(&self.profile,s.id))){Ok((true,custom))=>("connected",custom),Ok((false,_))=>("available",false),Err(_)=>("unreadable",false)}};
   json!({"id":s.id,"name":s.name,"detail":s.detail,"state":state,"custom":custom,"configPath":self.file(s)})
  }).collect::<Vec<_>>(),"command":self.executable,"args":launch_args(&self.profile)})
    }
    pub fn prepare(&self, id: &str, action: Action) -> Result<Prepared> {
        let spec = Self::spec(id)?;
        let path = self.file(spec);
        let before = read(&path).map_err(|_| unreadable(spec, &path))?;
        let (connected, custom) = state(
            spec,
            before.as_deref(),
            &self.executable,
            &self.profile,
            &path,
            ownership_receipt(&self.profile, spec.id),
        )
        .map_err(|_| unreadable(spec, &path))?;
        if action == Action::Disconnect && custom {
            return Err(Error::invalid(format!(
                "This connection was set up by hand. Remove it in {}’s settings.",
                spec.name
            )));
        }
        let changes = match action {
            Action::Connect => !custom,
            Action::Disconnect => connected,
        };
        let after = if !changes || spec.format == Format::ClaudeCode {
            before.clone()
        } else {
            Some(
                transform(
                    spec,
                    before.as_deref(),
                    &self.executable,
                    &self.profile,
                    action,
                )
                .map_err(|_| unreadable(spec, &path))?,
            )
        };
        Ok(Prepared {
            review: Review {
                client_id: id.into(),
                path,
                command: self.executable.clone(),
                action,
                changes,
            },
            before,
            after,
            custom,
            connected,
            issuer: self.issuer(),
        })
    }
    /// The caller must bind a real native confirmation host for Claude Desktop.
    /// A missing/denied consent never creates directories, archives or receipts.
    pub fn apply(
        &self,
        plan: Prepared,
        consent: Option<&dyn RegistrationConsent>,
    ) -> Result<Applied> {
        if plan.issuer != self.issuer() {
            return Err(Error::invalid(
                "Registration review belongs to another native host",
            ));
        }
        let spec = Self::spec(&plan.review.client_id)?;
        if !plan.review.changes {
            return Ok(Applied {
                changed: false,
                archive: None,
                next: if plan.custom {
                    "Already set up.".into()
                } else {
                    spec.restart.into()
                },
            });
        }
        if spec.id == "claude-desktop" && plan.review.action == Action::Connect {
            let consent = consent.ok_or_else(|| {
                Error::unavailable("explicit native Claude Desktop registration consent (S070)")
            })?;
            if matches!(consent.ask(&plan.review)?, Consent::Denied) {
                return Err(Error::invalid(
                    "Claude Desktop registration was not approved",
                ));
            }
        }
        // Other clients arrive only from an explicit connect/disconnect action.
        // Re-check after consent: a dialog can remain open while settings change.
        if read(&plan.review.path)? != plan.before {
            return Err(conflict(
                "Client settings changed. Review registration again before changing them.",
            ));
        }
        if spec.format == Format::ClaudeCode {
            // These exact invocations are validated before the lock, archive or
            // any CLI exchange: a bad launcher never produces a side effect.
            if plan.review.action == Action::Disconnect || plan.connected {
                validate_claude_remove_args(&claude_remove_args())?;
            }
            if plan.review.action == Action::Connect {
                validate_claude_add_args(
                    &claude_add_args(&self.executable, &self.profile),
                    &self.executable,
                    &self.profile,
                )?;
            }
        }
        let lock_parent = directory(&self.profile.join("mcp"), true)?;
        let lock = open_at(
            &lock_parent,
            "client-registration.lock",
            libc::O_CREAT | libc::O_RDWR,
            0o600,
        )?;
        lock.lock()?;
        if read(&plan.review.path)? != plan.before {
            return Err(conflict(
                "Client settings changed. Review registration again before changing them.",
            ));
        }
        if spec.format == Format::ClaudeCode {
            let cli = self
                .claude_cli
                .as_deref()
                .ok_or_else(|| Error::unavailable("native Claude Code CLI registration adapter"))?;
            let archive = archive_copy(&self.profile, &plan.before)?;
            if plan.review.action == Action::Disconnect || plan.connected {
                let command = claude_remove_args();
                validate_claude_remove_args(&command)?;
                cli.run_mcp(&command)?;
            }
            if plan.review.action == Action::Connect {
                let command = claude_add_args(&self.executable, &self.profile);
                cli.run_mcp(&command)?;
            }
            let observed_bytes = read(&plan.review.path)?;
            let observed = object(observed_bytes.as_deref())?;
            let entry = &observed["mcpServers"]["powermove"];
            let matches = if plan.review.action == Action::Disconnect {
                observed["mcpServers"].get("powermove").is_none()
            } else {
                own(spec.format, entry, &self.executable, &self.profile)
                    && entry["command"].as_str() == self.executable.to_str()
            };
            if !matches {
                return Err(conflict(
                    "Claude Code did not publish the requested Powermove connection.",
                ));
            }
            if plan.review.action == Action::Connect {
                let hash =
                    managed_entry_hash(spec, observed_bytes.as_deref())?.ok_or_else(|| {
                        conflict("Claude Code did not publish the requested Powermove connection.")
                    })?;
                write_ownership_receipt(
                    &self.profile,
                    spec.id,
                    &self.executable,
                    &plan.review.path,
                    &hash,
                )?;
            } else {
                remove_ownership_receipt(&self.profile, spec.id);
            }
            return Ok(Applied {
                changed: true,
                archive,
                next: spec.restart.into(),
            });
        }
        let after = plan.after.as_ref().expect("file-format plan");
        let archive = publish(&plan.review.path, plan.before.as_deref(), after)?;
        if plan.review.action == Action::Connect {
            let hash = managed_entry_hash(spec, Some(after))?
                .ok_or_else(|| conflict("Powermove did not publish the requested connection."))?;
            write_ownership_receipt(
                &self.profile,
                spec.id,
                &self.executable,
                &plan.review.path,
                &hash,
            )?;
        } else {
            remove_ownership_receipt(&self.profile, spec.id);
        }
        if spec.id == "claude-desktop" {
            // Explicit disconnect/connection remains intentional across launch/update.
            let receipt = self.profile.join("mcp/claude-desktop-registration.json");
            let before = read(&receipt)?;
            publish(&receipt, before.as_deref(), b"{\"registered\":true}\n")?;
        }
        Ok(Applied {
            changed: true,
            archive,
            next: spec.restart.into(),
        })
    }
}
fn unreadable(spec: &Spec, file: &Path) -> Error {
    Error::invalid(format!(
        "Powermove can’t safely edit {}’s settings ({}), for example because they contain comments. Use Copy setup and add it there yourself.",
        spec.name,
        file.display()
    ))
}
fn read(path: &Path) -> Result<Option<Vec<u8>>> {
    let file = match crate::creative::bounded_fs::open(path, false) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() > LIMIT {
        return Err(Error::invalid("Unsupported configuration"));
    }
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err(Error::invalid("Unsupported configuration"));
    }
    Ok(Some(bytes))
}
fn object(bytes: Option<&[u8]>) -> Result<Value> {
    let Some(bytes) = bytes else {
        return Ok(json!({}));
    };
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(json!({}));
    }
    let value: Value =
        serde_json::from_slice(bytes).map_err(|_| Error::invalid("Invalid configuration"))?;
    if !value.is_object() {
        return Err(Error::invalid("Invalid configuration"));
    }
    Ok(value)
}

fn canonical_json(value: &Value) -> String {
    match value {
        Value::Array(items) => format!(
            "[{}]",
            items
                .iter()
                .map(canonical_json)
                .collect::<Vec<_>>()
                .join(",")
        ),
        Value::Object(map) => {
            let mut entries = map
                .iter()
                .map(|(key, value)| {
                    format!(
                        "{}:{}",
                        serde_json::to_string(key).unwrap(),
                        canonical_json(value)
                    )
                })
                .collect::<Vec<_>>();
            entries.sort();
            format!("{{{}}}", entries.join(","))
        }
        _ => value.to_string(),
    }
}

fn canonical_toml(item: &toml_edit::Item) -> Value {
    fn toml_value(value: &toml_edit::Value) -> Value {
        match value {
            toml_edit::Value::String(value) => json!(value.value()),
            toml_edit::Value::Integer(value) => json!(value.value()),
            toml_edit::Value::Float(value) => json!(value.value()),
            toml_edit::Value::Boolean(value) => json!(value.value()),
            toml_edit::Value::Datetime(value) => json!(value.value().to_string()),
            toml_edit::Value::Array(values) => {
                Value::Array(values.iter().map(toml_value).collect())
            }
            toml_edit::Value::InlineTable(table) => Value::Object(
                table
                    .iter()
                    .map(|(key, value)| (key.into(), toml_value(value)))
                    .collect(),
            ),
        }
    }
    if let Some(table) = item.as_table_like() {
        return Value::Object(
            table
                .iter()
                .map(|(key, item)| (key.into(), canonical_toml(item)))
                .collect(),
        );
    }
    item.as_value().map(toml_value).unwrap_or(Value::Null)
}

fn managed_entry_hash(spec: &Spec, bytes: Option<&[u8]>) -> Result<Option<String>> {
    if spec.format == Format::Codex {
        let text = std::str::from_utf8(bytes.unwrap_or_default())
            .map_err(|_| Error::invalid("Unsupported configuration"))?;
        let document: toml_edit::DocumentMut = text
            .parse()
            .map_err(|_| Error::invalid("Invalid configuration"))?;
        let Some(servers) = document.get("mcp_servers") else {
            return Ok(None);
        };
        if !servers.is_table_like() {
            return Err(Error::invalid("Invalid configuration"));
        }
        let Some(entry) = servers.get("powermove") else {
            return Ok(None);
        };
        if entry.is_none() {
            return Ok(None);
        }
        return Ok(Some(pm_model::hash::sha256_hex(
            canonical_json(&canonical_toml(entry)).as_bytes(),
        )));
    }
    let config = object(bytes)?;
    let Some(servers) = config.get(key(spec.format)) else {
        return Ok(None);
    };
    let servers = servers
        .as_object()
        .ok_or_else(|| Error::invalid("Invalid configuration"))?;
    Ok(servers
        .get("powermove")
        .map(|entry| pm_model::hash::sha256_hex(canonical_json(entry).as_bytes())))
}

fn ownership_identity(executable: &Path, profile: &Path) -> String {
    pm_model::hash::sha256_hex(
        format!(
            "powermove-client-registration-v1\0{}\0{}\0{}",
            executable.display(),
            profile.display(),
            launch_args(profile).join("\0")
        )
        .as_bytes(),
    )
}

fn ownership_path(profile: &Path, client: &str) -> PathBuf {
    profile
        .join("mcp")
        .join(format!("client-ownership-{client}.json"))
}

fn hex64(value: &Value) -> Option<&str> {
    value
        .as_str()
        .filter(|text| text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn ownership_receipt(profile: &Path, client: &str) -> Option<(String, String, String)> {
    let bytes = read(&ownership_path(profile, client)).ok().flatten()?;
    let receipt: Value = serde_json::from_slice(&bytes).ok()?;
    if receipt["version"] != 1 || receipt["client"] != client {
        return None;
    }
    Some((
        hex64(&receipt["identity"])?.to_owned(),
        hex64(&receipt["managedEntryHash"])?.to_owned(),
        hex64(&receipt["configPathHash"])?.to_owned(),
    ))
}
fn key(format: Format) -> &'static str {
    match format {
        Format::Vscode => "servers",
        Format::Opencode => "mcp",
        _ => "mcpServers",
    }
}
fn command_owned(value: &Value, executable: &Path) -> bool {
    value.as_str().is_some_and(|command| {
        #[cfg(target_os = "macos")]
        {
            let _ = executable;
            let pattern =
                r"/Powermove(?: [^/]*)?\.app/Contents/MacOS/(?:Powermove|powermove-native)$";
            return regex::Regex::new(pattern).unwrap().is_match(command);
        }
        #[cfg(target_os = "linux")]
        {
            // Exact ownership only: the launcher path this registration
            // writes, or the canonical executable it resolves to. A suffix
            // match would claim a hand-written installation merely because it
            // also ends in `powermove-native`.
            if Some(command) == executable.to_str() {
                return true;
            }
            return executable
                .canonicalize()
                .ok()
                .and_then(|path| path.to_str().map(str::to_owned))
                .is_some_and(|canonical| command == canonical);
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            let _ = executable;
            false
        }
    })
}
fn own(format: Format, entry: &Value, executable: &Path, profile: &Path) -> bool {
    let Some(map) = entry.as_object() else {
        return false;
    };
    let args = launch_args(profile);
    if format == Format::Opencode {
        return entry["command"].as_array().is_some_and(|a| {
            a.len() == args.len() + 1
                && command_owned(&a[0], executable)
                && a[1..]
                    .iter()
                    .zip(args.iter())
                    .all(|(actual, expected)| actual == expected)
        });
    }
    let allowed = if matches!(format, Format::Vscode | Format::ClaudeCode) {
        &["type", "command", "args", "env"][..]
    } else {
        &["command", "args"][..]
    };
    command_owned(&entry["command"], executable)
        && entry["args"] == json!(args)
        && map.keys().all(|k| allowed.contains(&k.as_str()))
        && entry
            .get("env")
            .is_none_or(|e| e.as_object().is_some_and(|m| m.is_empty()))
}
fn state(
    spec: &Spec,
    bytes: Option<&[u8]>,
    executable: &Path,
    profile: &Path,
    config_path: &Path,
    receipt: Option<(String, String, String)>,
) -> Result<(bool, bool)> {
    let Some(hash) = managed_entry_hash(spec, bytes)? else {
        return Ok((false, false));
    };
    let owned = receipt.is_some_and(|(identity, managed, config_hash)| {
        identity == ownership_identity(executable, profile)
            && managed == hash
            && config_hash == pm_model::hash::sha256_hex(config_path.to_string_lossy().as_bytes())
    });
    Ok((true, !owned))
}

fn codex_eol(text: &str) -> &'static str {
    if text.contains("\r\n") { "\r\n" } else { "\n" }
}

fn codex_entry_text(exe: &Path, profile: &Path, eol: &str) -> String {
    let args = launch_args(profile)
        .iter()
        .map(|arg| serde_json::to_string(arg).unwrap())
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "[mcp_servers.powermove]{eol}command = {}{eol}args = [{}]{eol}# The hidden editor takes a while to start the first time.{eol}startup_timeout_sec = 60{eol}",
        serde_json::to_string(&exe.to_string_lossy()).unwrap(),
        args
    )
}

fn codex_newline_before(bytes: &[u8], pos: usize) -> usize {
    if pos >= 2 && &bytes[pos - 2..pos] == b"\r\n" {
        return 2;
    }
    if pos >= 1 && bytes[pos - 1] == b'\n' {
        return 1;
    }
    0
}

fn codex_table_removal_range(
    text: &str,
    header: std::ops::Range<usize>,
) -> Option<std::ops::Range<usize>> {
    let bytes = text.as_bytes();
    let mut start = header.start;
    while start > 0 && bytes[start - 1] != b'\n' {
        start -= 1;
    }
    let mut remove_start = start;
    remove_start -= codex_newline_before(bytes, remove_start);
    let mut end = text.len();
    let mut line = start;
    while line < text.len() {
        let Some(next) = bytes[line..]
            .iter()
            .position(|byte| *byte == b'\n')
            .map(|n| line + n + 1)
        else {
            break;
        };
        line = next;
        if line >= text.len() {
            break;
        }
        let mut first = line;
        while first < text.len() && matches!(bytes[first], b' ' | b'\t') {
            first += 1;
        }
        if bytes.get(first) == Some(&b'[') {
            end = line;
            break;
        }
    }
    Some(remove_start..end)
}

fn transform(
    spec: &Spec,
    before: Option<&[u8]>,
    exe: &Path,
    profile: &Path,
    action: Action,
) -> Result<Vec<u8>> {
    if spec.format == Format::Codex {
        let text = std::str::from_utf8(before.unwrap_or_default())
            .map_err(|_| Error::invalid("Unsupported configuration"))?;
        let document: toml_edit::Document<String> = text
            .parse()
            .map_err(|_| Error::invalid("Invalid configuration"))?;
        if document
            .get("mcp_servers")
            .is_some_and(|servers| !servers.is_table_like())
        {
            return Err(Error::invalid("Invalid configuration"));
        }
        let entry = document
            .get("mcp_servers")
            .and_then(|servers| servers.get("powermove"));
        if action == Action::Connect {
            // Splice only the managed bytes into the original file. In
            // particular, CRLF and the presence or absence of a final newline
            // outside that splice survive byte-for-byte.
            let eol = codex_eol(text);
            let mut out = text.as_bytes().to_vec();
            if !out.is_empty() {
                out.extend_from_slice(eol.as_bytes());
            }
            out.extend_from_slice(codex_entry_text(exe, profile, eol).as_bytes());
            return Ok(out);
        }
        if let Some(range) = entry
            .and_then(toml_edit::Item::as_table)
            .and_then(toml_edit::Table::span)
            .and_then(|span| codex_table_removal_range(text, span))
        {
            let mut out = text.as_bytes().to_vec();
            out.drain(range);
            return Ok(out);
        }
        // A user can rewrite the managed entry as dotted or inline TOML while
        // preserving its semantic hash. That rare form has no single table
        // span; use the format-preserving document editor for just this case.
        let mut document: toml_edit::DocumentMut = text
            .parse()
            .map_err(|_| Error::invalid("Invalid configuration"))?;
        if let Some(servers) = document
            .get_mut("mcp_servers")
            .and_then(toml_edit::Item::as_table_like_mut)
        {
            servers.remove("powermove");
        }
        return Ok(document.to_string().into_bytes());
    }
    let mut config = object(before)?;
    let name = key(spec.format);
    if config.get(name).is_none() {
        config[name] = json!({})
    }
    let servers = config[name]
        .as_object_mut()
        .ok_or_else(|| Error::invalid("Invalid configuration"))?;
    if action == Action::Disconnect {
        servers.remove("powermove");
    } else {
        let args = launch_args(profile);
        servers.insert(
            "powermove".into(),
            match spec.format {
                Format::Vscode => json!({"type":"stdio","command":exe,"args":args}),
                Format::Opencode => {
                    let mut command = vec![json!(exe)];
                    command.extend(args.iter().map(|arg| json!(arg)));
                    json!({"type":"local","command":command,"enabled":true})
                }
                _ => json!({"command":exe,"args":args}),
            },
        );
    }
    let mut out = serde_json::to_vec_pretty(&config).unwrap();
    out.push(b'\n');
    Ok(out)
}
fn write_ownership_receipt(
    profile: &Path,
    client: &str,
    executable: &Path,
    config_path: &Path,
    hash: &str,
) -> Result<()> {
    let path = ownership_path(profile, client);
    let parent_path = path
        .parent()
        .ok_or_else(|| Error::invalid("Invalid registration receipt path"))?;
    let parent = directory(parent_path, true)?;
    let target = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| Error::invalid("Invalid registration receipt filename"))?;
    let temp = format!(".powermove-receipt-{}", pm_kernel::new_id("ownership"));
    let mut file = open_at(
        &parent,
        &temp,
        libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY,
        0o600,
    )?;
    let bytes = format!(
        "{}\n",
        json!({
            "version": 1,
            "client": client,
            "identity": ownership_identity(executable, profile),
            "configPathHash": pm_model::hash::sha256_hex(config_path.to_string_lossy().as_bytes()),
            "managedEntryHash": hash,
        })
    );
    let outcome = (|| -> Result<()> {
        file.write_all(bytes.as_bytes())?;
        file.sync_all()?;
        let source = std::ffi::CString::new(temp.as_str())
            .map_err(|_| Error::invalid("Invalid registration receipt filename"))?;
        let destination = std::ffi::CString::new(target)
            .map_err(|_| Error::invalid("Invalid registration receipt filename"))?;
        if unsafe {
            libc::renameat(
                parent.as_raw_fd(),
                source.as_ptr(),
                parent.as_raw_fd(),
                destination.as_ptr(),
            )
        } != 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        parent.sync_all()?;
        Ok(())
    })();
    if outcome.is_err() {
        let source = std::ffi::CString::new(temp.as_str()).unwrap();
        unsafe {
            libc::unlinkat(parent.as_raw_fd(), source.as_ptr(), 0);
        }
    }
    outcome
}

fn remove_ownership_receipt(profile: &Path, client: &str) {
    let path = ownership_path(profile, client);
    let Some(parent_path) = path.parent() else {
        return;
    };
    let Ok(parent) = directory(parent_path, false) else {
        return;
    };
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return;
    };
    let Ok(name) = std::ffi::CString::new(name) else {
        return;
    };
    if unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), 0) } == 0 {
        let _ = parent.sync_all();
    }
}

fn archive_copy(profile: &Path, before: &Option<Vec<u8>>) -> Result<Option<PathBuf>> {
    let Some(bytes) = before else { return Ok(None) };
    let path = profile
        .join("mcp")
        .join(format!("client-archive-{}", pm_kernel::new_id("config")));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(Some(path))
}
fn directory(path: &Path, create: bool) -> Result<fs::File> {
    use std::os::{fd::FromRawFd, unix::ffi::OsStrExt};
    let mut parent = fs::File::open("/")?;
    for part in path.components() {
        let std::path::Component::Normal(part) = part else {
            continue;
        };
        let part = std::ffi::CString::new(part.as_bytes())
            .map_err(|_| Error::invalid("Invalid settings directory"))?;
        if create
            && unsafe { libc::mkdirat(parent.as_raw_fd(), part.as_ptr(), 0o700) } != 0
            && std::io::Error::last_os_error().kind() != std::io::ErrorKind::AlreadyExists
        {
            return Err(std::io::Error::last_os_error().into());
        }
        let fd = unsafe {
            libc::openat(
                parent.as_raw_fd(),
                part.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        parent = unsafe { fs::File::from_raw_fd(fd) };
    }
    Ok(parent)
}
fn open_at(parent: &fs::File, name: &str, flags: i32, mode: u32) -> Result<fs::File> {
    use std::os::fd::FromRawFd;
    let name =
        std::ffi::CString::new(name).map_err(|_| Error::invalid("Invalid settings filename"))?;
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            // Keep the u32 argument promoted: Darwin's mode_t is only u16.
            mode,
        )
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(unsafe { fs::File::from_raw_fd(fd) })
}
fn publish(path: &Path, before: Option<&[u8]>, after: &[u8]) -> Result<Option<PathBuf>> {
    let parent_path = path
        .parent()
        .ok_or_else(|| Error::invalid("Invalid settings path"))?;
    let parent = directory(parent_path, true)?;
    let target = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| Error::invalid("Invalid settings filename"))?;
    let temp = format!(".powermove-archive-{}", pm_kernel::new_id("registration"));
    let mut file = open_at(
        &parent,
        &temp,
        libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY,
        0o600,
    )?;
    if before.is_some() {
        let mode = crate::creative::bounded_fs::open(path, false)?
            .metadata()?
            .permissions()
            .mode()
            & 0o777;
        file.set_permissions(fs::Permissions::from_mode(mode))?;
    }
    file.write_all(after)?;
    file.sync_all()?;
    let src = std::ffi::CString::new(temp.as_str()).unwrap();
    let dest = std::ffi::CString::new(target).unwrap();
    #[cfg(target_os = "linux")]
    let result = unsafe {
        libc::renameat2(
            parent.as_raw_fd(),
            src.as_ptr(),
            parent.as_raw_fd(),
            dest.as_ptr(),
            if before.is_some() {
                libc::RENAME_EXCHANGE
            } else {
                libc::RENAME_NOREPLACE
            },
        )
    };
    #[cfg(target_os = "macos")]
    let result = unsafe {
        libc::renameatx_np(
            parent.as_raw_fd(),
            src.as_ptr(),
            parent.as_raw_fd(),
            dest.as_ptr(),
            if before.is_some() {
                libc::RENAME_SWAP
            } else {
                libc::RENAME_EXCL
            },
        )
    };
    if result != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    let archive = if before.is_some() {
        let displaced = open_at(&parent, &temp, libc::O_RDONLY, 0)?;
        displaced.set_permissions(fs::Permissions::from_mode(0o600))?;
        let archive_path = parent_path.join(&temp);
        let actual = read(&archive_path)?;
        if actual.as_deref() != before {
            return Err(conflict(
                "Client settings changed during publication. Both configurations were retained; inspect settings before retrying.",
            ));
        }
        Some(archive_path)
    } else {
        None
    };
    parent.sync_all()?;
    Ok(archive)
}

fn conflict(message: &str) -> Error {
    Error {
        code: "configuration_conflict".into(),
        message: message.into(),
        backing: Some("native external-client registration".into()),
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    #[test]
    fn late_foreign_configuration_is_displaced_into_a_private_archive_not_lost() {
        let root = std::env::temp_dir().join(pm_kernel::new_id("registration-race"));
        std::fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let config = root.join("settings.json");
        std::fs::write(&config, b"{\"foreign\":true}\n").unwrap();
        let error = super::publish(
            &config,
            Some(b"{\"earlier\":true}\n"),
            b"{\"planned\":true}\n",
        )
        .unwrap_err();
        assert_eq!(error.code, "configuration_conflict");
        assert_eq!(std::fs::read(&config).unwrap(), b"{\"planned\":true}\n");
        let archives = std::fs::read_dir(&root)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| {
                p.file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .starts_with(".powermove-archive-")
            })
            .collect::<Vec<_>>();
        assert_eq!(archives.len(), 1);
        assert_eq!(
            std::fs::read(&archives[0]).unwrap(),
            b"{\"foreign\":true}\n"
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_appimage_path_replaces_the_mounted_executable_for_registration_and_ownership() {
        use serde_json::json;
        use std::ffi::OsString;
        struct Restore(Option<OsString>);
        impl Drop for Restore {
            fn drop(&mut self) {
                unsafe {
                    match self.0.take() {
                        Some(value) => std::env::set_var("APPIMAGE", value),
                        None => std::env::remove_var("APPIMAGE"),
                    }
                }
            }
        }
        let restore = Restore(std::env::var_os("APPIMAGE"));
        let root = std::env::temp_dir().join(pm_kernel::new_id("registration-appimage"));
        for d in ["home", "profile", "applications"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let root = root.canonicalize().unwrap();
        let image = root.join("Powermove.AppImage");
        std::fs::write(&image, b"synthetic appimage").unwrap();
        unsafe { std::env::set_var("APPIMAGE", &image) };
        let service = super::Registration::new(
            root.join("home"),
            root.join("profile"),
            root.join("mount/powermove-native"),
            root.join("applications"),
        )
        .unwrap();
        assert_eq!(service.inspect()["command"], json!(image));
        service
            .apply(
                service.prepare("cursor", super::Action::Connect).unwrap(),
                None,
            )
            .unwrap();
        let written: serde_json::Value =
            serde_json::from_slice(&std::fs::read(root.join("home/.cursor/mcp.json")).unwrap())
                .unwrap();
        assert_eq!(written["mcpServers"]["powermove"]["command"], json!(image));
        let status = service.inspect()["clients"]
            .as_array()
            .unwrap()
            .iter()
            .find(|client| client["id"] == "cursor")
            .unwrap()
            .clone();
        assert_eq!(status["state"], "connected");
        assert_eq!(status["custom"], false);
        unsafe { std::env::set_var("APPIMAGE", root.join("missing.AppImage")) };
        let mounted = super::Registration::new(
            root.join("home"),
            root.join("profile"),
            root.join("mount/powermove-native"),
            root.join("applications"),
        )
        .unwrap();
        assert_eq!(
            mounted.inspect()["command"],
            json!(root.join("mount/powermove-native"))
        );
        drop(restore);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn claude_registration_arguments_are_exactly_validated() {
        let executable = Path::new("/synthetic/Powermove");
        let profile = Path::new("/synthetic/profile");
        assert!(
            super::validate_claude_add_args(
                &super::claude_add_args(executable, profile),
                executable,
                profile,
            )
            .is_ok()
        );
        assert!(super::validate_claude_remove_args(&super::claude_remove_args()).is_ok());

        let mut wrong = super::claude_add_args(executable, profile);
        wrong.push("--unexpected".into());
        let error = super::validate_claude_add_args(&wrong, executable, profile).unwrap_err();
        assert_eq!(
            error.message,
            "Refusing Claude Code registration: the computed launch arguments do not exactly match the reviewed Powermove launch."
        );
        let error = super::validate_claude_remove_args(&["mcp".into()]).unwrap_err();
        assert_eq!(
            error.message,
            "Refusing Claude Code registration: the computed removal arguments do not match the reviewed Powermove connection."
        );
    }
}

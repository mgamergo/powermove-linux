//! Native-only pinned npm runtime installer. Registry/network and executable
//! probes are injectable; OAuth homes are not inputs to this API.
use crate::error;
use base64::{Engine, engine::general_purpose::STANDARD};
use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha512};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

pub const CODEX_VERSION: &str = "0.178.0";
pub const CLAUDE_VERSION: &str = "2.1.354";
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Runtime {
    Codex,
    Claude,
}
impl Runtime {
    pub fn name(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
        }
    }
    /// Its name in the interface.
    pub fn title(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::Claude => "Claude Code",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arch {
    Arm64,
    X64,
}
/// Select a supported runtime architecture. 32-bit ARM/x86 builds are not
/// acceptable substitutes for the reviewed 64-bit pins.
pub fn arch_for(target_arch: &str) -> io::Result<Arch> {
    match target_arch {
        "x86_64" => Ok(Arch::X64),
        "aarch64" => Ok(Arch::Arm64),
        other => Err(error(format!(
            "Unsupported platform for managed agent runtimes: {other}; only x86_64 and aarch64 are supported"
        ))),
    }
}
pub fn current_arch() -> io::Result<Arch> {
    arch_for(std::env::consts::ARCH)
}
impl Arch {
    fn name(self) -> &'static str {
        match self {
            Self::Arm64 => "arm64",
            Self::X64 => "x64",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    Macos,
    Linux,
}
pub fn current_os() -> Os {
    #[cfg(target_os = "macos")]
    {
        Os::Macos
    }
    #[cfg(target_os = "linux")]
    {
        Os::Linux
    }
}
impl Os {
    fn npm(self) -> &'static str {
        match self {
            Self::Macos => "darwin",
            Self::Linux => "linux",
        }
    }
    fn codex_triple(self, arch: Arch) -> &'static str {
        match (self, arch) {
            (Self::Macos, Arch::Arm64) => "aarch64-apple-darwin",
            (Self::Macos, Arch::X64) => "x86_64-apple-darwin",
            (Self::Linux, Arch::Arm64) => "aarch64-unknown-linux-musl",
            (Self::Linux, Arch::X64) => "x86_64-unknown-linux-musl",
        }
    }
}
#[derive(Clone, Debug)]
pub struct Pin {
    pub provider: Runtime,
    pub arch: Arch,
    pub os: Os,
    pub version: String,
    pub integrity: String,
    pub url: String,
}
impl Pin {
    pub fn package(&self) -> String {
        match self.provider {
            Runtime::Claude => format!(
                "@anthropic-ai/claude-code-{}-{}",
                self.os.npm(),
                self.arch.name()
            ),
            Runtime::Codex => "@openai/codex".into(),
        }
    }
    pub fn package_version(&self) -> String {
        match self.provider {
            Runtime::Claude => self.version.clone(),
            Runtime::Codex => format!("{}-{}-{}", self.version, self.os.npm(), self.arch.name()),
        }
    }
    fn pin_package(&self) -> String {
        match self.provider {
            Runtime::Claude => self.package(),
            Runtime::Codex => format!("@openai/codex-{}-{}", self.os.npm(), self.arch.name()),
        }
    }
    fn codex_triple(&self) -> &'static str {
        self.os.codex_triple(self.arch)
    }
    pub fn registry_url(&self) -> io::Result<String> {
        validate_version(&self.version)?;
        Ok(format!(
            "https://registry.npmjs.org/{}/{}",
            self.package().replace('/', "%2F"),
            self.package_version()
        ))
    }
}
pub trait Registry {
    fn metadata(&mut self, url: &str) -> io::Result<Value>;
    fn download(&mut self, url: &str) -> io::Result<Box<dyn Read>>;
    /// The archive's size in bytes, when the registry says (a download's
    /// progress is shown against it).
    fn length(&mut self, _url: &str) -> Option<u64> {
        None
    }
}
/// Where an install stands, for a progress bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Downloading {
        received: u64,
        total: Option<u64>,
    },
    /// Checking the archive against its pinned checksum.
    Verifying,
    /// Unpacking and checking the runtime's version.
    Installing,
}
/// An install stopped because its progress callback asked it to.
pub fn cancelled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "The download was cancelled.")
}
pub trait Probe {
    fn version(&mut self, binary: &Path) -> io::Result<String>;
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Installed {
    pub version: String,
    pub app_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integrity: Option<String>,
}
static SEQUENCE: AtomicU64 = AtomicU64::new(1);
pub(crate) fn unique() -> String {
    format!(
        "{}-{}",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    )
}
/// Replaces the file whole or not at all, saved to disk before it returns,
/// in a folder that is no link.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path.parent().ok_or_else(|| error("Missing parent"))?;
    real_dir(parent)?;
    let temporary = parent.join(format!(".write-{}", unique()));
    let mut o = OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    let mut file = o.open(&temporary)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    if let Err(err) = fs::rename(&temporary, path) {
        let _ = fs::remove_file(&temporary);
        return Err(err);
    }
    File::open(parent)?.sync_all()
}
fn existing_real_dir(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() && !m.file_type().is_symlink() => Ok(()),
        // System links such as macOS `/var` -> `/private/var` and `/tmp` are owned by
        // root; a link a user (or another process running as the user) planted is not.
        Ok(m) if m.file_type().is_symlink() && root_owned_dir_link(path, &m) => Ok(()),
        Ok(_) => Err(error("Refusing a linked or non-directory parent")),
        Err(e) => Err(e),
    }
}
pub(crate) fn real_dir(path: &Path) -> io::Result<()> {
    if let Some(parent) = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty() && *p != path)
    {
        real_dir(parent)?;
    }
    match existing_real_dir(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => match fs::create_dir(path) {
            Ok(()) => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
                }
                Ok(())
            }
            // Another installer (the other runtime's) made it first: it
            // passes the same check.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => existing_real_dir(path),
            Err(e) => Err(e),
        },
        Err(e) => Err(e),
    }
}
#[cfg(unix)]
fn root_owned_dir_link(path: &Path, link: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    link.uid() == 0 && fs::metadata(path).is_ok_and(|target| target.is_dir() && target.uid() == 0)
}
#[cfg(not(unix))]
fn root_owned_dir_link(_: &Path, _: &fs::Metadata) -> bool {
    false
}
struct RuntimeLock(File);
impl RuntimeLock {
    /// Serialize activation and pruning across app instances sharing this root.
    /// Downloads and archive verification intentionally happen before this lock.
    fn acquire(root: &Path) -> io::Result<Self> {
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(root.join(".install.lock"))?;
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            loop {
                // SAFETY: the descriptor is owned by `file` and remains open for
                // the lifetime of the lock guard.
                if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } == 0 {
                    break;
                }
                let err = io::Error::last_os_error();
                if err.raw_os_error() != Some(libc::EINTR) {
                    return Err(err);
                }
            }
        }
        Ok(Self(file))
    }
}
#[cfg(unix)]
impl Drop for RuntimeLock {
    fn drop(&mut self) {
        use std::os::unix::io::AsRawFd;
        // SAFETY: the descriptor is still owned by this guard; closing it would
        // release the lock even if this explicit unlock failed.
        unsafe {
            libc::flock(self.0.as_raw_fd(), libc::LOCK_UN);
        }
    }
}
#[cfg(target_os = "linux")]
fn glibc_at_least(version: &str, major: u64, minor: u64) -> bool {
    let mut parts = version.split('.');
    let got_major = parts.next().and_then(|v| v.parse::<u64>().ok());
    let got_minor = parts.next().and_then(|v| v.parse::<u64>().ok());
    match (got_major, got_minor) {
        (Some(got_major), Some(got_minor)) => (got_major, got_minor) >= (major, minor),
        _ => false,
    }
}
#[cfg(target_os = "linux")]
fn claude_linux_loader(arch: Arch) -> &'static str {
    match arch {
        Arch::X64 => "/lib64/ld-linux-x86-64.so.2",
        Arch::Arm64 => "/lib/ld-linux-aarch64.so.1",
    }
}
#[cfg(target_os = "linux")]
fn claude_linux_error(loader: &str, reason: String) -> io::Error {
    error(format!(
        "The managed Claude runtime for Linux requires glibc 2.26 or newer and the dynamic loader {loader} ({reason}). Install a compatible Claude Code binary and set CLAUDE_BINARY to its path."
    ))
}
/// Claude's Linux executables use the glibc loader. Check the host before any
/// registry request so musl or older-glibc systems do not look like network failures.
pub fn ensure_pin_compatible(pin: &Pin) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        if pin.provider == Runtime::Claude && pin.os == Os::Linux {
            // Cross-archive verification never executes the binary, so only the
            // pin matching this host architecture needs host loader validation.
            if arch_for(std::env::consts::ARCH).ok() != Some(pin.arch) {
                return Ok(());
            }
            let loader = claude_linux_loader(pin.arch);
            if !Path::new(loader).is_file() {
                return Err(claude_linux_error(
                    loader,
                    "the expected glibc loader is not present".into(),
                ));
            }
            #[cfg(target_env = "gnu")]
            {
                let version = unsafe {
                    let version = libc::gnu_get_libc_version();
                    if version.is_null() {
                        return Err(claude_linux_error(
                            loader,
                            "the glibc version could not be determined".into(),
                        ));
                    }
                    std::ffi::CStr::from_ptr(version)
                        .to_string_lossy()
                        .into_owned()
                };
                if !glibc_at_least(&version, 2, 26) {
                    return Err(claude_linux_error(
                        loader,
                        format!("this system has glibc {version}"),
                    ));
                }
            }
            #[cfg(not(target_env = "gnu"))]
            {
                return Err(claude_linux_error(
                    loader,
                    "this Powermove build uses a non-glibc C library".into(),
                ));
            }
        }
    }
    let _ = pin;
    Ok(())
}
#[cfg(target_os = "linux")]
fn noexec_filesystem(binary: &Path) -> Option<bool> {
    use std::os::unix::ffi::OsStrExt;
    let directory = binary.parent()?;
    let path = std::ffi::CString::new(directory.as_os_str().as_bytes()).ok()?;
    let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `path` is a valid NUL-terminated path and `stat` points at enough
    // writable memory for a statvfs result.
    if unsafe { libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: statvfs returned success, so the memory is initialized.
    let stat = unsafe { stat.assume_init() };
    Some((stat.f_flag as u64 & libc::ST_NOEXEC as u64) != 0)
}
fn exec_permission_denied(error: &io::Error) -> bool {
    #[cfg(target_os = "linux")]
    {
        matches!(error.raw_os_error(), Some(libc::EACCES) | Some(libc::EPERM))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = error;
        false
    }
}
#[cfg(all(test, target_os = "linux"))]
mod linux_platform_tests {
    use super::*;
    #[test]
    fn glibc_versions_use_numeric_major_minor_ordering() {
        assert!(glibc_at_least("2.26", 2, 26));
        assert!(glibc_at_least("2.35", 2, 26));
        assert!(glibc_at_least("3.0", 2, 26));
        assert!(!glibc_at_least("2.25", 2, 26));
        assert!(!glibc_at_least("1.99", 2, 26));
        assert!(!glibc_at_least("unknown", 2, 26));
    }
    #[test]
    fn statvfs_and_exec_denial_are_detected_without_mountinfo() {
        let path = std::env::temp_dir().join(format!("pm-statvfs-{}", unique()));
        fs::create_dir(&path).unwrap();
        let binary = path.join("probe");
        fs::write(&binary, b"probe").unwrap();
        assert!(noexec_filesystem(&binary).is_some());
        assert!(exec_permission_denied(&io::Error::from_raw_os_error(
            libc::EACCES
        )));
        assert!(exec_permission_denied(&io::Error::from_raw_os_error(
            libc::EPERM
        )));
        assert!(!exec_permission_denied(&io::Error::from_raw_os_error(
            libc::ENOENT
        )));
        fs::remove_dir_all(&path).unwrap();
    }
    #[test]
    fn claude_linux_error_names_glibc_loader_and_override() {
        let message =
            claude_linux_error("/lib64/ld-linux-x86-64.so.2", "test reason".into()).to_string();
        assert!(message.contains("glibc 2.26"));
        assert!(message.contains("/lib64/ld-linux-x86-64.so.2"));
        assert!(message.contains("CLAUDE_BINARY"));
    }
    #[test]
    fn missing_curl_is_reported_as_a_runtime_dependency() {
        let message = curl_spawn_error(io::Error::from_raw_os_error(libc::ENOENT)).to_string();
        assert!(message.contains("curl"), "{message}");
        assert!(message.contains("install curl"), "{message}");
    }
    #[test]
    fn cross_architecture_archive_verification_does_not_require_its_loader() {
        let Ok(host_arch) = arch_for(std::env::consts::ARCH) else {
            return;
        };
        let pin_arch = match host_arch {
            Arch::X64 => Arch::Arm64,
            Arch::Arm64 => Arch::X64,
        };
        let pin = bundled_pin_for(Runtime::Claude, pin_arch, Os::Linux);
        assert!(ensure_pin_compatible(&pin).is_ok());
    }
}
fn validate_version(v: &str) -> io::Result<()> {
    if v.is_empty()
        || v.len() > 80
        || !v
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))
    {
        Err(error("Invalid pinned runtime version"))
    } else {
        Ok(())
    }
}
fn digest_file(file: &Path) -> io::Result<String> {
    let mut f = File::open(file)?;
    let mut hash = Sha512::new();
    let mut buf = [0; 65536];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    Ok(format!("sha512-{}", STANDARD.encode(hash.finalize())))
}
/// A pin includes the exact npm SRI from the reviewed dependency lock. Neither
/// a mutable dist-tag nor a registry-supplied replacement checksum grants trust.
/// `progress` returning false stops it with `cancelled()` and nothing installed.
/// A checksum mismatch is `InvalidData`; a network failure `NotConnected`.
pub fn install(
    root: &Path,
    app_version: &str,
    pin: &Pin,
    registry: &mut impl Registry,
    probe: &mut impl Probe,
) -> io::Result<PathBuf> {
    install_with(root, app_version, pin, registry, probe, &mut |_| true)
}

pub fn install_with(
    root: &Path,
    app_version: &str,
    pin: &Pin,
    registry: &mut impl Registry,
    probe: &mut impl Probe,
    progress: &mut dyn FnMut(Phase) -> bool,
) -> io::Result<PathBuf> {
    if !pin.integrity.starts_with("sha512-")
        || STANDARD
            .decode(&pin.integrity[7..])
            .map_or(true, |v| v.len() != 64)
    {
        return Err(error("A sha512 npm pin is required"));
    }
    ensure_pin_compatible(pin)?;
    let meta = registry.metadata(&pin.registry_url()?)?;
    let url = meta["dist"]["tarball"]
        .as_str()
        .ok_or_else(|| error("Missing npm tarball"))?;
    let lists = |key: &str, want: &str| {
        meta[key]
            .as_array()
            .is_some_and(|values| values.iter().any(|value| value.as_str() == Some(want)))
    };
    if !pin.url.starts_with("https://registry.npmjs.org/")
        || pin.url.contains(['\\', '\r', '\n', '?', '#'])
        || url != pin.url
        || meta["name"] != pin.package()
        || meta["version"] != pin.package_version()
        || meta["dist"]["integrity"] != pin.integrity
        || !lists("os", pin.os.npm())
        || !lists("cpu", pin.arch.name())
    {
        return Err(error("Registry release does not match reviewed pin"));
    }
    real_dir(root)?;
    let root = fs::canonicalize(root)?;
    exclude_from_backup(&root);
    // Build outside `.versions` so pruning never observes a partially extracted
    // or not-yet-probed tree. The verified tree enters `.versions` only while
    // holding the activation lock.
    let staging_parent = root.join(".staging");
    real_dir(&staging_parent)?;
    let staging = staging_parent.join(format!(
        "{}-{}-{}",
        pin.provider.name(),
        pin.version,
        unique()
    ));
    fs::create_dir(&staging)?;
    struct CleanupGuard {
        path: PathBuf,
        armed: bool,
    }
    impl Drop for CleanupGuard {
        fn drop(&mut self) {
            if self.armed {
                let _ = fs::remove_dir_all(&self.path);
            }
        }
    }
    let mut cleanup = CleanupGuard {
        path: staging.clone(),
        armed: true,
    };
    let archive = staging.join("package.tgz");
    let total = registry.length(&pin.url).filter(|&n| n > 0);
    if !progress(Phase::Downloading { received: 0, total }) {
        return Err(cancelled());
    }
    let mut source = registry.download(&pin.url)?;
    let mut out = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&archive)?;
    let limit = 512 * 1024 * 1024;
    let mut buf = vec![0; 256 * 1024];
    let mut n = 0u64;
    loop {
        let read = source.read(&mut buf)?;
        if read == 0 {
            break;
        }
        n += read as u64;
        if n > limit {
            break;
        }
        out.write_all(&buf[..read])?;
        if !progress(Phase::Downloading { received: n, total }) {
            return Err(cancelled());
        }
    }
    drop(source);
    out.sync_all()?;
    drop(out);
    if !progress(Phase::Verifying) {
        return Err(cancelled());
    }
    if n > limit || digest_file(&archive)? != pin.integrity {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "The downloaded runtime didn’t match its published checksum.",
        ));
    }
    if !progress(Phase::Installing) {
        return Err(cancelled());
    }
    extract(&archive, &staging, pin)?;
    // Drop the verified tarball once extracted so we never keep ~100 MB archives on disk.
    fs::remove_file(&archive)?;
    let binary = staging.join("bin").join(pin.provider.name());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755))?;
    }
    #[cfg(target_os = "linux")]
    if noexec_filesystem(&binary) == Some(true) {
        return Err(error(
            "Managed runtime is on a filesystem mounted noexec; choose a profile or XDG_DATA_HOME on a filesystem mounted with exec",
        ));
    }
    let observed = match probe.version(&binary) {
        Ok(observed) => observed,
        Err(err) if exec_permission_denied(&err) => {
            return Err(error(format!(
                "Managed runtime probe could not execute ({err}); the filesystem may be mounted noexec. Choose a profile or XDG_DATA_HOME on a filesystem mounted with exec"
            )));
        }
        Err(err) => return Err(err),
    };
    if !observed.split_whitespace().any(|v| v == pin.version) {
        return Err(error("Installed runtime reports a different version"));
    }
    let installed = Installed {
        version: pin.version.clone(),
        app_version: app_version.into(),
        integrity: Some(pin.integrity.clone()),
    };
    atomic_write(
        &staging.join("installed.json"),
        &serde_json::to_vec(&installed)?,
    )?;
    sync_tree(&staging)?;
    let _lock = RuntimeLock::acquire(&root)?;
    if let Some(binary) = candidate_for_pin(&root, pin)? {
        return Ok(binary);
    }
    let versions = root.join(".versions");
    real_dir(&versions)?;
    // Never replace a previous version directory, even on same-version retries.
    let target = versions.join(format!(
        "{}-{}-{}",
        pin.provider.name(),
        pin.version,
        unique()
    ));
    fs::rename(&staging, &target)?;
    cleanup.armed = false;
    File::open(&versions)?.sync_all()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let staged = root.join(format!(".{}-{}", pin.provider.name(), unique()));
        symlink(&target, &staged)?;
        if let Err(err) = fs::rename(&staged, root.join(pin.provider.name())) {
            let _ = fs::remove_file(&staged);
            return Err(err);
        }
        File::open(&root)?.sync_all()?;
    }
    // Legacy metadata remains compatible; discovery validates metadata embedded
    // in the atomically swapped tree, surviving death before this sidecar write.
    let _ = atomic_write(
        &root.join(format!("{}.json", pin.provider.name())),
        &serde_json::to_vec(&installed)?,
    );
    Ok(target.join("bin").join(pin.provider.name()))
}
/// The active managed runtime, whichever app version or pin installed it. An
/// update that changes the pin (or the app's version) still finds the one a
/// person signed in with, so they are never shown as signed out for it.
pub fn installed(root: &Path, provider: Runtime) -> io::Result<Option<PathBuf>> {
    Ok(resolve_installed(root, provider)?.map(|(_, bin)| bin))
}
/// Pin-keyed lookup: survives app updates while the reviewed runtime pin stays identical.
pub fn candidate_for_pin(root: &Path, pin: &Pin) -> io::Result<Option<PathBuf>> {
    let Some((installed, bin)) = resolve_installed(root, pin.provider)? else {
        return Ok(None);
    };
    if installed.version != pin.version
        || installed.integrity.as_deref() != Some(pin.integrity.as_str())
    {
        return Ok(None);
    }
    Ok(Some(bin))
}
fn resolve_installed(root: &Path, provider: Runtime) -> io::Result<Option<(Installed, PathBuf)>> {
    let link = root.join(provider.name());
    let target = match fs::canonicalize(&link) {
        Ok(v) => v,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if !target.starts_with(fs::canonicalize(root.join(".versions"))?) {
        return Err(error("Runtime link leaves managed versions"));
    }
    let installed: Installed = serde_json::from_slice(&fs::read(target.join("installed.json"))?)?;
    let bin = target.join("bin").join(provider.name());
    let m = fs::symlink_metadata(&bin)?;
    if !m.is_file() || m.file_type().is_symlink() {
        return Err(error("Runtime is not a regular native binary"));
    }
    Ok(Some((installed, bin)))
}
/// Remove superseded `.versions/<provider>-*` directories that are no longer active.
pub fn prune_inactive(root: &Path, provider: Runtime) -> io::Result<usize> {
    match fs::symlink_metadata(root) {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    }
    real_dir(root)?;
    let root = fs::canonicalize(root)?;
    // Activation holds this same lock. Re-read the active link only after it is
    // held so a concurrent installer cannot swap the link after pruning chooses
    // its deletion set.
    let _lock = RuntimeLock::acquire(&root)?;
    let versions = match fs::canonicalize(root.join(".versions")) {
        Ok(v) => v,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    let active = fs::canonicalize(root.join(provider.name())).ok();
    let prefix = format!("{}-", provider.name());
    let mut removed = 0;
    for entry in fs::read_dir(&versions)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.starts_with(&prefix) || !entry.file_type()?.is_dir() {
            continue;
        }
        let path = entry.path();
        // Trees without their committed metadata are incomplete installs from
        // an older layout or a crashed mover. They are never prune candidates;
        // only fully staged, inactive trees may be deleted.
        if !path.join("installed.json").is_file() {
            continue;
        }
        if active
            .as_ref()
            .is_some_and(|a| fs::canonicalize(&path).ok().as_ref() == Some(a))
        {
            continue;
        }
        if fs::remove_dir_all(&path).is_ok() {
            removed += 1;
        }
    }
    Ok(removed)
}
#[cfg(target_os = "macos")]
fn exclude_from_backup(path: &Path) {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    // Standard macOS `NSURLIsExcludedFromBackupKey` binary plist ("com.apple.backupd").
    const EXCLUDE_PLIST: [u8; 61] = [
        98, 112, 108, 105, 115, 116, 48, 48, 95, 16, 17, 99, 111, 109, 46, 97, 112, 112, 108, 101,
        46, 98, 97, 99, 107, 117, 112, 100, 8, 0, 0, 0, 0, 0, 0, 1, 1, 0, 0, 0, 0, 0, 0, 0, 1, 0,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 28,
    ];
    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
        return;
    };
    let attr = c"com.apple.metadata:com_apple_backup_excludeItem";
    unsafe {
        let _ = libc::setxattr(
            c_path.as_ptr(),
            attr.as_ptr(),
            EXCLUDE_PLIST.as_ptr().cast(),
            EXCLUDE_PLIST.len(),
            0,
            0,
        );
    }
}
#[cfg(not(target_os = "macos"))]
fn exclude_from_backup(_: &Path) {}
/// Extract the reviewed native vendor tree, including required helpers and
/// resources. Links, special files and path traversal are never followed.
fn extract(archive: &Path, target: &Path, pin: &Pin) -> io::Result<()> {
    let mut reader = GzDecoder::new(File::open(archive)?);
    let mut header = [0; 512];
    let mut seen = std::collections::BTreeSet::new();
    let mut total = 0u64;
    loop {
        reader.read_exact(&mut header)?;
        if header.iter().all(|b| *b == 0) {
            break;
        }
        let field = |range: std::ops::Range<usize>| {
            String::from_utf8_lossy(&header[range])
                .trim_end_matches('\0')
                .to_string()
        };
        let name = field(0..100);
        let prefix = field(345..500);
        let name = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        if name.starts_with('/') || name.split('/').any(|s| s == "..") || name.contains('\\') {
            return Err(error("Unsafe runtime tar path"));
        }
        let size = u64::from_str_radix(field(124..136).trim_matches([' ', '\0']), 8)
            .map_err(|_| error("Invalid tar size"))?;
        let expected = u64::from_str_radix(field(148..156).trim_matches([' ', '\0']), 8)
            .map_err(|_| error("Invalid tar checksum"))?;
        let sum = header
            .iter()
            .enumerate()
            .map(|(i, b)| {
                if (148..156).contains(&i) {
                    32
                } else {
                    *b as u64
                }
            })
            .sum::<u64>();
        if expected != sum {
            return Err(error("Invalid tar checksum"));
        }
        total = total
            .checked_add(size)
            .ok_or_else(|| error("Tar size overflow"))?;
        if total > 1024 * 1024 * 1024 {
            return Err(error("Runtime archive too large"));
        }
        let selected = match pin.provider {
            Runtime::Claude => (name == "package/claude").then(|| "bin/claude".to_owned()),
            Runtime::Codex => name
                .strip_prefix(&format!("package/vendor/{}/", pin.codex_triple()))
                .filter(|s| {
                    !s.is_empty()
                        && *s != "codex-resources/voice"
                        && !s.starts_with("codex-resources/voice/")
                })
                .map(str::to_owned),
        };
        if let Some(relative) = selected {
            let relative = relative.trim_end_matches('/').to_owned();
            if relative.is_empty()
                || relative
                    .split('/')
                    .any(|s| s.is_empty() || s == "." || s == "..")
                || !seen.insert(relative.clone())
            {
                return Err(error("Invalid or duplicate runtime path"));
            }
            let output = target.join(&relative);
            if header[156] == b'5' {
                if size != 0 {
                    return Err(error("Runtime directory carries data"));
                }
                real_dir(&output)?;
            } else {
                if !matches!(header[156], 0 | b'0') {
                    return Err(error("Nonregular runtime entry"));
                }
                real_dir(
                    output
                        .parent()
                        .ok_or_else(|| error("Missing runtime parent"))?,
                )?;
                let mut file = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&output)?;
                if io::copy(&mut Read::by_ref(&mut reader).take(size), &mut file)? != size {
                    return Err(error("Truncated runtime tar"));
                }
                file.sync_all()?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let mode = u32::from_str_radix(field(100..108).trim_matches([' ', '\0']), 8)
                        .map_err(|_| error("Invalid tar mode"))?;
                    fs::set_permissions(
                        &output,
                        fs::Permissions::from_mode(if mode & 0o111 != 0 { 0o755 } else { 0o600 }),
                    )?;
                }
            }
        } else if io::copy(&mut Read::by_ref(&mut reader).take(size), &mut io::sink())? != size {
            return Err(error("Truncated runtime tar"));
        }
        let padding = (512 - size % 512) % 512;
        io::copy(
            &mut Read::by_ref(&mut reader).take(padding),
            &mut io::sink(),
        )?;
    }
    if !seen.contains(&format!("bin/{}", pin.provider.name())) {
        return Err(error("Runtime tarball lacks native executable"));
    }
    Ok(())
}

/// Checksums come from reviewed, versioned public npm packages, never from
/// runtime credentials or a mutable dist-tag.
pub fn bundled_pin(provider: Runtime, arch: Arch) -> Pin {
    bundled_pin_for(provider, arch, current_os())
}

pub fn bundled_pin_for(provider: Runtime, arch: Arch, os: Os) -> Pin {
    let pins: Value = serde_json::from_str(include_str!("../fixtures/runtime-pins.json"))
        .expect("reviewed runtime pins");
    let probe = Pin {
        provider,
        arch,
        os,
        version: if provider == Runtime::Codex {
            CODEX_VERSION
        } else {
            CLAUDE_VERSION
        }
        .into(),
        integrity: String::new(),
        url: String::new(),
    };
    let package = probe.pin_package();
    let pin = pins["pins"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["package"] == package)
        .unwrap();
    Pin {
        integrity: pin["integrity"].as_str().unwrap().to_owned(),
        url: pin["tarball"].as_str().unwrap().to_owned(),
        ..probe
    }
}

/// Public npm HTTPS adapter using the OS curl executable. Invoked on an agent
/// worker, never on the UI thread. No auth commands, cookies or credential files.
#[derive(Default)]
pub struct NpmRegistry {
    /// A development build's loopback stand-in for npm (same paths).
    mirror: Option<String>,
    /// Set, every request in flight ends at once (Cancel), however stalled.
    stop: Arc<AtomicBool>,
}
impl NpmRegistry {
    /// Requests that end as `cancelled()` the moment `stop` is set.
    pub fn stopped_by(self, stop: Arc<AtomicBool>) -> Self {
        Self { stop, ..self }
    }
    /// npm itself; a development build given `PM_AGENT_FAKE_REGISTRY`
    /// (`http://127.0.0.1:<port>`) asks that local server instead, so a lane
    /// shows a real download without the network. Release builds never do.
    pub fn for_vars(vars: &std::collections::BTreeMap<String, String>) -> Self {
        let mirror = vars
            .get("PM_AGENT_FAKE_REGISTRY")
            .filter(|base| cfg!(debug_assertions) && base.starts_with("http://127.0.0.1:"))
            .map(|base| base.trim_end_matches('/').to_owned());
        Self { mirror, ..Self::default() }
    }
    fn curl(&self, url: &str, max_bytes: u64, extra: &[&str]) -> io::Result<Download> {
        if !url.starts_with("https://registry.npmjs.org/") || url.contains(['\r', '\n', '\\']) {
            return Err(error("Only public npm HTTPS URLs are supported"));
        }
        let (url, proto) = match &self.mirror {
            Some(base) => (
                format!("{base}/{}", &url["https://registry.npmjs.org/".len()..]),
                "=http",
            ),
            None => (url.to_owned(), "=https"),
        };
        let mut child = std::process::Command::new("/usr/bin/curl")
            .arg("--disable")
            .args(extra)
            .args([
                "--fail",
                "--silent",
                "--show-error",
                "--proto",
                proto,
                "--connect-timeout",
                "15",
                "--max-filesize",
                &max_bytes.to_string(),
                "--",
                &url,
            ])
            .env_remove("SSLKEYLOGFILE")
            .env_remove("CURL_HOME")
            .env_remove("CURL_CA_BUNDLE")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(curl_spawn_error)?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| error("Missing curl stdout"))?;
        // Read on its own thread: a request stalled on DNS or a dead
        // connection never holds the worker past a Cancel.
        let (send, chunks) = std::sync::mpsc::sync_channel(4);
        let reader = std::thread::Builder::new()
            .name("pm-runtime-download".into())
            .spawn(move || {
                let mut buf = vec![0; 256 * 1024];
                while let Ok(n @ 1..) = stdout.read(&mut buf) {
                    if send.send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            });
        if let Err(error) = reader {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        Ok(Download {
            child,
            chunks,
            chunk: vec![],
            at: 0,
            finished: false,
            stop: self.stop.clone(),
        })
    }
}
struct Download {
    child: std::process::Child,
    chunks: std::sync::mpsc::Receiver<Vec<u8>>,
    chunk: Vec<u8>,
    at: usize,
    finished: bool,
    stop: Arc<AtomicBool>,
}
impl Read for Download {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        use std::sync::mpsc::RecvTimeoutError;
        while self.at == self.chunk.len() {
            if self.finished {
                return Ok(0);
            }
            if self.stop.load(Ordering::Acquire) {
                self.finished = true;
                let _ = self.child.kill();
                let _ = self.child.wait();
                // Not `Interrupted`, which `read_to_end` would retry.
                return Err(io::Error::new(io::ErrorKind::ConnectionAborted, "The download was cancelled."));
            }
            match self.chunks.recv_timeout(Duration::from_millis(50)) {
                Ok(chunk) => (self.chunk, self.at) = (chunk, 0),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    self.finished = true;
                    let status = self.child.wait()?;
                    if !status.success() {
                        return Err(curl_failure(status.code()));
                    }
                }
            }
        }
        let n = buf.len().min(self.chunk.len() - self.at);
        buf[..n].copy_from_slice(&self.chunk[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}
impl Drop for Download {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}
fn curl_spawn_error(err: io::Error) -> io::Error {
    if err.kind() == io::ErrorKind::NotFound {
        error("Managed runtime downloads require curl at /usr/bin/curl; install curl and try again")
    } else {
        err
    }
}
/// What stopped a request, from curl's own exit code (its message, which
/// names the URL, is never shown).
fn curl_failure(code: Option<i32>) -> io::Error {
    let (kind, why) = match code {
        Some(6) => (io::ErrorKind::NotConnected, "npm's address couldn't be looked up (DNS)"),
        Some(5 | 7) => (io::ErrorKind::NotConnected, "npm couldn't be reached"),
        Some(28) => (io::ErrorKind::TimedOut, "npm didn't answer in time"),
        Some(35 | 52 | 55 | 56) => (io::ErrorKind::NotConnected, "the connection to npm broke off"),
        Some(22) => (io::ErrorKind::Other, "npm refused the request"),
        Some(63) => (io::ErrorKind::InvalidData, "npm sent more than expected"),
        _ => (io::ErrorKind::Other, "curl failed"),
    };
    io::Error::new(
        kind,
        format!("npm runtime download failed: {why} (curl {})", code.unwrap_or(-1)),
    )
}
impl Registry for NpmRegistry {
    fn metadata(&mut self, url: &str) -> io::Result<Value> {
        // A small request: done within a minute.
        let mut download = self.curl(url, 1024 * 1024, &["--max-time", "60"])?;
        let mut bytes = vec![];
        Read::by_ref(&mut download)
            .take(1024 * 1024 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > 1024 * 1024 {
            return Err(error("Oversized npm metadata"));
        }
        Ok(serde_json::from_slice(&bytes)?)
    }
    /// The archive's size. npm's CDN answers a HEAD without a length, so
    /// this asks for its first byte and reads the total from Content-Range
    /// (a server that ignores the range sends the whole length, and curl
    /// stops at the headers: the size limit is one byte).
    fn length(&mut self, url: &str) -> Option<u64> {
        let download = self
            .curl(
                url,
                1,
                &[
                    "--range",
                    "0-0",
                    "--dump-header",
                    "-",
                    "--output",
                    "/dev/null",
                    "--max-time",
                    "15",
                ],
            )
            .ok()?;
        let mut headers = vec![];
        // A failed size is no failed download: the bar runs without a total.
        let _ = download.take(64 * 1024).read_to_end(&mut headers);
        archive_size(&String::from_utf8_lossy(&headers))
    }
    fn download(&mut self, url: &str) -> io::Result<Box<dyn Read>> {
        // The archive (~180 MB) takes as long as the connection needs; a
        // stall (under 1 KB/s for 30 s) ends it.
        Ok(Box::new(self.curl(
            url,
            512 * 1024 * 1024,
            &["--speed-limit", "1024", "--speed-time", "30"],
        )?))
    }
}
/// An archive's size from the headers of a one-byte range request: the
/// total in the last Content-Range, else (the range ignored) the last
/// Content-Length. curl prints one header block per redirect.
pub fn archive_size(headers: &str) -> Option<u64> {
    let last = |name: &str| {
        headers.lines().rev().find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.trim()
                .eq_ignore_ascii_case(name)
                .then(|| value.trim().to_owned())
        })
    };
    match last("content-range") {
        Some(range) => range.rsplit_once('/')?.1.parse().ok(),
        None => last("content-length")?.parse().ok(),
    }
}
#[derive(Default)]
pub struct NativeProbe {
    home: Option<PathBuf>,
}
impl NativeProbe {
    /// Use an explicit isolated HOME and working directory, primarily so tests
    /// can prove probes never touch the person's real runtime state.
    pub fn with_home(home: impl Into<PathBuf>) -> Self {
        Self {
            home: Some(home.into()),
        }
    }
}
struct ScratchHome(PathBuf);
impl Drop for ScratchHome {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn pipe_reader(
    stream: impl Read + Send + 'static,
) -> std::sync::mpsc::Receiver<io::Result<Vec<u8>>> {
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut bytes = vec![];
        let result = stream.take(4097).read_to_end(&mut bytes).map(|_| bytes);
        let _ = tx.send(result);
    });
    rx
}
fn sanitized_pipe(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .chars()
        .map(|c| {
            if c.is_control() && !matches!(c, '\n' | '\t') {
                ' '
            } else {
                c
            }
        })
        .take(1200)
        .collect::<String>()
        .trim()
        .to_owned()
}
fn probe_failure(reason: &str, stderr: &[u8]) -> io::Error {
    let detail = sanitized_pipe(stderr);
    if detail.is_empty() {
        error(format!("Runtime version probe {reason}"))
    } else {
        error(format!("Runtime version probe {reason}: {detail}"))
    }
}
impl Probe for NativeProbe {
    fn version(&mut self, binary: &Path) -> io::Result<String> {
        let (home, _scratch) = match &self.home {
            Some(home) => (home.clone(), None),
            None => {
                let path = std::env::temp_dir().join(format!("pm-runtime-probe-{}", unique()));
                fs::create_dir(&path)?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
                }
                let scratch = ScratchHome(path.clone());
                (path, Some(scratch))
            }
        };
        let mut command = std::process::Command::new(binary);
        command
            .arg("--version")
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("LANG", "C")
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_CACHE_HOME", home.join(".cache"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_STATE_HOME", home.join(".local/state"))
            .env("TMPDIR", &home)
            .current_dir(&home)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut child = command.spawn()?;
        let stdout = pipe_reader(child.stdout.take().unwrap());
        let stderr = pipe_reader(child.stderr.take().unwrap());
        let end = std::time::Instant::now() + std::time::Duration::from_secs(15);
        loop {
            if let Some(status) = child.try_wait()? {
                let stdout = stdout
                    .recv_timeout(std::time::Duration::from_secs(1))
                    .map_err(|_| error("Runtime version pipe did not close"))??;
                let stderr = stderr
                    .recv_timeout(std::time::Duration::from_secs(1))
                    .map_err(|_| error("Runtime error pipe did not close"))??;
                if !status.success() || stdout.len() > 4096 {
                    return Err(probe_failure("failed", &stderr));
                }
                return String::from_utf8(stdout)
                    .map_err(|_| probe_failure("was not UTF-8", &stderr));
            }
            if std::time::Instant::now() >= end {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error("Runtime version probe timed out"));
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
}
fn sync_tree(root: &Path) -> io::Result<()> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            sync_tree(&entry.path())?;
        }
    }
    File::open(root)?.sync_all()
}

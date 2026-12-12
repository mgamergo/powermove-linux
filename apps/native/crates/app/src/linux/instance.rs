//! Per-profile single-instance routing for the Linux desktop app.
use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const MAX_MESSAGE: u32 = 1024 * 1024;
/// Linux leaves room for the trailing NUL in a pathname socket address.
const SUN_PATH: usize = 108;
#[cfg(not(test))]
const IO_TIMEOUT: Duration = Duration::from_secs(3);
#[cfg(test)]
const IO_TIMEOUT: Duration = Duration::from_millis(1000);
#[cfg(not(test))]
const CLAIM_WAIT: Duration = Duration::from_secs(4);
#[cfg(test)]
const CLAIM_WAIT: Duration = Duration::from_secs(2);
const CLAIM_RETRY: Duration = Duration::from_millis(20);
const REQUEST_TTL: Duration = Duration::from_secs(3);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub path: Option<PathBuf>,
    #[serde(default)]
    pub activation_token: Option<String>,
    pub deadline_ms: u64,
}

impl Request {
    fn new(path: Option<&Path>, activation_token: Option<&str>) -> Self {
        Self {
            path: path.map(Path::to_path_buf),
            activation_token: activation_token.map(str::to_owned),
            deadline_ms: unix_ms(SystemTime::now() + REQUEST_TTL),
        }
    }

    pub fn expired(&self) -> bool {
        self.expired_at(unix_ms(SystemTime::now()))
    }

    fn expired_at(&self, now_ms: u64) -> bool {
        now_ms >= self.deadline_ms
    }
}

fn unix_ms(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u128::from(u64::MAX)) as u64
}

pub struct Primary {
    listener: UnixListener,
    socket: PathBuf,
    _lock: File,
}

impl Primary {
    pub fn receiver(&self) -> UnixListener {
        self.listener.try_clone().expect("listener clone")
    }

    #[cfg(test)]
    pub fn socket(&self) -> &Path {
        &self.socket
    }
}

impl Drop for Primary {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.socket);
    }
}

pub enum Claim {
    Primary(Primary),
    Secondary,
}

pub fn claim_or_forward(
    profile: &Path,
    path: Option<&Path>,
    activation_token: Option<&str>,
) -> Result<Claim> {
    claim_or_forward_at(profile, path, activation_token, socket_path(profile))
}

fn claim_or_forward_at(
    _profile: &Path,
    path: Option<&Path>,
    activation_token: Option<&str>,
    socket: PathBuf,
) -> Result<Claim> {
    let started = Instant::now();
    loop {
        let lock = open_lock(&socket)?;
        let locked = try_lock(&lock)?;
        match send_open(&socket, path, activation_token) {
            Ok(()) => return Ok(Claim::Secondary),
            Err(error) if connect_refused_or_missing(&error) => {
                if locked {
                    let _ = std::fs::remove_file(&socket);
                    let listener = listen(&socket)?;
                    return Ok(Claim::Primary(Primary {
                        listener,
                        socket,
                        _lock: lock,
                    }));
                }
                if started.elapsed() >= CLAIM_WAIT {
                    return Err(error).context(
                        "Timed out waiting for the running Powermove instance to accept launches",
                    );
                }
                std::thread::sleep(CLAIM_RETRY);
            }
            Err(error) => {
                return Err(error).context("Could not contact the running Powermove instance");
            }
        }
    }
}

pub fn send_open(socket: &Path, path: Option<&Path>, activation_token: Option<&str>) -> Result<()> {
    send_open_within(socket, path, activation_token, IO_TIMEOUT)
}

fn send_open_within(
    socket: &Path,
    path: Option<&Path>,
    activation_token: Option<&str>,
    timeout: Duration,
) -> Result<()> {
    let mut stream = connect_with_timeout(socket, timeout)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    let body = serde_json::to_vec(&Request::new(path, activation_token))?;
    ensure_len(body.len())?;
    stream.write_all(&(body.len() as u32).to_le_bytes())?;
    stream.write_all(&body)?;
    stream.flush()?;
    let mut ack = [0u8; 1];
    stream
        .read_exact(&mut ack)
        .context("The running Powermove instance did not acknowledge the launch")?;
    if ack[0] == 1 {
        return Ok(());
    }
    anyhow::ensure!(
        ack[0] == 0,
        "The running Powermove instance sent an invalid acknowledgement"
    );
    let mut length = [0u8; 4];
    stream
        .read_exact(&mut length)
        .context("The running Powermove instance sent an incomplete error acknowledgement")?;
    let length = u32::from_le_bytes(length);
    anyhow::ensure!(
        length <= MAX_MESSAGE,
        "The running Powermove instance sent an invalid error acknowledgement"
    );
    let mut error = vec![0; length as usize];
    stream
        .read_exact(&mut error)
        .context("The running Powermove instance sent an incomplete error acknowledgement")?;
    let error = String::from_utf8_lossy(&error);
    anyhow::bail!("The running Powermove instance rejected the launch: {error}")
}

pub type Routed = (Request, std::sync::mpsc::Sender<std::result::Result<(), String>>);

/// Accepts launch requests on `listener` and acknowledges each only after the
/// app's routing worker answers on the returned channel. This is the process
/// boundary shared by the legacy and controller shells; routing itself stays
/// in the shell.
pub fn route_listener(listener: UnixListener) -> Result<async_channel::Receiver<Routed>> {
    let (send, routed) = async_channel::unbounded();
    std::thread::Builder::new()
        .name("powermove-instance".into())
        .spawn(move || {
            while let Ok((mut stream, _)) = listener.accept() {
                match receive(&mut stream) {
                    Ok(request) => {
                        let (ack, wait) = std::sync::mpsc::channel();
                        if send.send_blocking((request, ack)).is_err() {
                            break;
                        }
                        let accepted = wait
                            .recv_timeout(std::time::Duration::from_secs(4))
                            .unwrap_or_else(|_| {
                                Err("The running Powermove instance timed out".into())
                            });
                        let _ = write_ack(&mut stream, accepted);
                    }
                    Err(_) => {
                        let _ = write_ack(
                            &mut stream,
                            Err("The launch request was not valid".into()),
                        );
                    }
                }
            }
        })
        .context("Could not start the instance listener")?;
    Ok(routed)
}

pub fn write_ack(stream: &mut UnixStream, result: std::result::Result<(), String>) -> Result<()> {
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    match result {
        Ok(()) => stream.write_all(&[1])?,
        Err(error) => {
            let error = error.into_bytes();
            ensure_len(error.len())?;
            stream.write_all(&[0])?;
            stream.write_all(&(error.len() as u32).to_le_bytes())?;
            stream.write_all(&error)?;
        }
    }
    stream.flush()?;
    Ok(())
}

pub fn receive(stream: &mut UnixStream) -> Result<Request> {
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    anyhow::ensure!(
        peer_is_current_user(stream)?,
        "instance peer is another user"
    );
    let mut length = [0u8; 4];
    stream.read_exact(&mut length)?;
    let length = u32::from_le_bytes(length);
    anyhow::ensure!(length <= MAX_MESSAGE, "instance message is too large");
    let mut body = vec![0; length as usize];
    stream.read_exact(&mut body)?;
    Ok(serde_json::from_slice(&body)?)
}

pub fn listen(socket: &Path) -> Result<UnixListener> {
    ensure_socket_path(socket)?;
    prepare_socket_parent(socket)?;
    let listener = UnixListener::bind(socket).context("Could not create the instance socket")?;
    std::fs::set_permissions(socket, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

fn open_lock(socket: &Path) -> Result<File> {
    prepare_socket_parent(socket)?;
    let mut lock = socket.as_os_str().to_os_string();
    lock.push(".lock");
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .mode(0o600)
        .open(lock)
        .context("Could not open the instance lock")
}

fn try_lock(file: &File) -> Result<bool> {
    loop {
        let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if result == 0 {
            return Ok(true);
        }
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        if error.raw_os_error() == Some(libc::EWOULDBLOCK) {
            return Ok(false);
        }
        return Err(error).context("Could not lock the instance lock");
    }
}

fn connect_with_timeout(socket: &Path, timeout: Duration) -> std::io::Result<UnixStream> {
    let bytes = socket.as_os_str().as_bytes();
    if bytes.len() >= SUN_PATH {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "instance socket path is too long",
        ));
    }
    unsafe {
        let fd = libc::socket(
            libc::AF_UNIX,
            libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            0,
        );
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let owned = OwnedFd::from_raw_fd(fd);
        let mut address: libc::sockaddr_un = std::mem::zeroed();
        address.sun_family = libc::AF_UNIX as libc::sa_family_t;
        std::ptr::copy_nonoverlapping(
            bytes.as_ptr(),
            address.sun_path.as_mut_ptr().cast(),
            bytes.len(),
        );
        let connected = libc::connect(
            owned.as_raw_fd(),
            (&address as *const libc::sockaddr_un).cast(),
            std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t,
        );
        if connected != 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::EINPROGRESS) {
                return Err(error);
            }
            let mut poll = libc::pollfd {
                fd: owned.as_raw_fd(),
                events: libc::POLLOUT,
                revents: 0,
            };
            let milliseconds = timeout.as_millis().clamp(1, i32::MAX as u128) as i32;
            loop {
                let ready = libc::poll(&mut poll, 1, milliseconds);
                if ready < 0 {
                    let error = std::io::Error::last_os_error();
                    if error.raw_os_error() == Some(libc::EINTR) {
                        continue;
                    }
                    return Err(error);
                }
                if ready == 0 {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "timed out connecting to the instance socket",
                    ));
                }
                break;
            }
            let mut socket_error: libc::c_int = 0;
            let mut length = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
            let checked = libc::getsockopt(
                owned.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_ERROR,
                (&mut socket_error as *mut libc::c_int).cast(),
                &mut length,
            );
            if checked != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if socket_error != 0 {
                return Err(std::io::Error::from_raw_os_error(socket_error));
            }
        }
        let flags = libc::fcntl(owned.as_raw_fd(), libc::F_GETFL);
        if flags < 0 || libc::fcntl(owned.as_raw_fd(), libc::F_SETFL, flags & !libc::O_NONBLOCK) < 0
        {
            return Err(std::io::Error::last_os_error());
        }
        Ok(UnixStream::from_raw_fd(owned.into_raw_fd()))
    }
}

fn connect_refused_or_missing(error: &anyhow::Error) -> bool {
    error.chain().any(|error| {
        error.downcast_ref::<std::io::Error>().is_some_and(|error| {
            matches!(
                error.kind(),
                std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NotFound
            )
        })
    })
}

fn peer_is_current_user(stream: &UnixStream) -> Result<bool> {
    let mut credentials: libc::ucred = unsafe { std::mem::zeroed() };
    let mut length = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut credentials as *mut libc::ucred).cast(),
            &mut length,
        )
    };
    anyhow::ensure!(result == 0, "could not inspect instance peer credentials");
    Ok(credentials.uid == unsafe { libc::geteuid() })
}

fn ensure_len(length: usize) -> Result<()> {
    anyhow::ensure!(
        length <= MAX_MESSAGE as usize,
        "instance message is too large"
    );
    Ok(())
}

fn ensure_socket_path(socket: &Path) -> Result<()> {
    anyhow::ensure!(
        socket.as_os_str().as_bytes().len() < SUN_PATH,
        "instance socket path is too long"
    );
    Ok(())
}

fn prepare_socket_parent(socket: &Path) -> Result<()> {
    let Some(parent) = socket.parent() else {
        return Ok(());
    };
    std::fs::create_dir_all(parent)?;
    if parent == temporary_socket_dir() {
        let metadata = std::fs::symlink_metadata(parent)?;
        anyhow::ensure!(
            metadata.is_dir(),
            "instance socket directory is not a directory"
        );
        anyhow::ensure!(
            metadata.uid() == unsafe { libc::geteuid() },
            "instance socket directory belongs to another user"
        );
        if metadata.permissions().mode() & 0o077 != 0 {
            std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))?;
        }
    }
    Ok(())
}

fn temporary_socket_dir() -> PathBuf {
    PathBuf::from("/tmp").join(format!("powermove-{}", unsafe { libc::geteuid() }))
}

fn socket_path(profile: &Path) -> PathBuf {
    socket_path_with_runtime(
        profile,
        std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from),
    )
}

fn canonical_profile_path(profile: &Path) -> PathBuf {
    let absolute = super::project::absolute_file_path(profile);
    if std::fs::create_dir_all(&absolute).is_ok() {
        absolute.canonicalize().unwrap_or(absolute)
    } else {
        absolute
    }
}

fn socket_path_with_runtime(profile: &Path, runtime: Option<PathBuf>) -> PathBuf {
    let key = canonical_profile_path(profile);
    let mut hash = 0xcbf29ce484222325u64;
    for byte in key.as_os_str().as_encoded_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    let name = format!("powermove-{hash:x}.sock");
    let runtime = runtime.filter(|runtime| runtime.is_absolute());
    if let Some(runtime) = &runtime {
        let candidate = runtime.join("powermove").join(&name);
        if candidate.as_os_str().as_bytes().len() < SUN_PATH {
            return candidate;
        }
    } else {
        let candidate = key.join("instance.sock");
        if candidate.as_os_str().as_bytes().len() < SUN_PATH {
            return candidate;
        }
    }
    temporary_socket_dir().join(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn tempdir(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "pm-a8-instance-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn secondary_forwards_open_and_exits_successfully() {
        let profile = tempdir("forward");
        let socket = socket_path_with_runtime(&profile, None);
        let listener = listen(&socket).unwrap();
        let payload = profile.join("b.pmv");
        let token = "activation-token";
        let client = {
            let socket = socket.clone();
            let payload = payload.clone();
            std::thread::spawn(move || send_open(&socket, Some(&payload), Some(token)).unwrap())
        };
        let (mut stream, _) = listener.accept().unwrap();
        let request = receive(&mut stream).unwrap();
        assert_eq!(request.path, Some(payload));
        assert_eq!(request.activation_token.as_deref(), Some(token));
        write_ack(&mut stream, Ok(())).unwrap();
        client.join().unwrap();
    }

    #[test]
    fn stale_socket_is_replaced_by_primary() {
        let profile = tempdir("stale");
        let socket = socket_path_with_runtime(&profile, None);
        std::fs::write(&socket, b"stale").unwrap();
        let primary = match claim_or_forward_at(&profile, None, None, socket.clone()).unwrap() {
            Claim::Primary(primary) => primary,
            Claim::Secondary => panic!("a stale socket must not claim the profile"),
        };
        assert!(primary.socket().exists());
        assert_eq!(
            std::fs::metadata(primary.socket())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }

    #[test]
    fn concurrent_claims_yield_exactly_one_primary() {
        let profile = tempdir("concurrent");
        let workers = 8;
        let (results, received) = std::sync::mpsc::channel();
        let mut joins = Vec::new();
        for _ in 0..workers {
            let profile = profile.clone();
            let results = results.clone();
            joins.push(std::thread::spawn(move || {
                let result =
                    claim_or_forward(&profile, None, None).map_err(|error| format!("{error:#}"));
                let _ = results.send(result);
            }));
        }
        let mut primaries = Vec::new();
        let mut secondary = 0;
        let mut errors = Vec::new();
        for _ in 0..workers {
            match received
                .recv_timeout(Duration::from_secs(10))
                .expect("every claim finishes")
            {
                Ok(Claim::Primary(primary)) => {
                    let listener = primary.receiver();
                    std::thread::spawn(move || {
                        while let Ok((mut stream, _)) = listener.accept() {
                            if receive(&mut stream).is_ok() {
                                let _ = write_ack(&mut stream, Ok(()));
                            }
                        }
                    });
                    primaries.push(primary);
                }
                Ok(Claim::Secondary) => secondary += 1,
                Err(error) => errors.push(error),
            }
        }
        for join in joins {
            join.join().unwrap();
        }
        assert!(errors.is_empty(), "claims failed: {errors:?}");
        assert_eq!(primaries.len(), 1);
        assert_eq!(secondary, workers - 1);
    }

    #[test]
    fn malformed_message_is_rejected_without_blocking_protocol_tests() {
        let pair = tempdir("protocol");
        let socket = socket_path_with_runtime(&pair, None);
        let listener = listen(&socket).unwrap();
        let writer_socket = socket.clone();
        let writer = std::thread::spawn(move || {
            let mut stream = UnixStream::connect(writer_socket).unwrap();
            stream.write_all(&(MAX_MESSAGE + 1).to_le_bytes()).unwrap();
        });
        listener.set_nonblocking(false).unwrap();
        let (mut stream, _) = listener.accept().unwrap();
        writer.join().unwrap();
        let started = Instant::now();
        assert!(receive(&mut stream).is_err());
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn an_unacknowledged_forward_times_out() {
        let profile = tempdir("timeout");
        let socket = socket_path_with_runtime(&profile, None);
        let listener = listen(&socket).unwrap();
        let client_socket = socket.clone();
        let client = std::thread::spawn(move || {
            let started = Instant::now();
            let result = send_open_within(&client_socket, None, None, Duration::from_millis(150));
            (started.elapsed(), result)
        });
        let (_stream, _) = listener.accept().unwrap();
        let (elapsed, result) = client.join().unwrap();
        assert!(result.is_err());
        assert!(elapsed < Duration::from_secs(1));
    }

    #[test]
    fn failed_routing_is_returned_as_an_error_ack() {
        let profile = tempdir("error-ack");
        let socket = socket_path_with_runtime(&profile, None);
        let listener = listen(&socket).unwrap();
        let client_socket = socket.clone();
        let client = std::thread::spawn(move || send_open(&client_socket, None, None));
        let (mut stream, _) = listener.accept().unwrap();
        let request = receive(&mut stream).unwrap();
        assert!(!request.expired());
        write_ack(&mut stream, Err("Powermove is quitting".into())).unwrap();
        let error = client.join().unwrap().unwrap_err();
        assert!(error.to_string().contains("Powermove is quitting"));
    }

    #[test]
    fn requests_expire_at_their_stamped_deadline() {
        let request = Request::new(None, None);
        assert!(!request.expired_at(request.deadline_ms - 1));
        assert!(request.expired_at(request.deadline_ms));
    }

    #[test]
    fn symlinked_profile_aliases_share_one_socket_path() {
        let base = tempdir("profile-alias");
        let real = base.join("real-profile");
        let alias = base.join("profile-alias");
        std::os::unix::fs::symlink(&real, &alias).unwrap();
        assert_eq!(
            socket_path_with_runtime(&real, None),
            socket_path_with_runtime(&alias, None)
        );
        assert_eq!(
            socket_path_with_runtime(&real, Some(base.clone())),
            socket_path_with_runtime(&alias, Some(base.clone()))
        );
        assert!(real.is_dir());
    }

    #[test]
    fn long_socket_paths_use_the_short_fallback() {
        let long = PathBuf::from("/tmp").join("pm-a8-long-".repeat(12));
        let short_profile = tempdir("socket-length");
        let fallback = socket_path_with_runtime(&short_profile, Some(long.clone()));
        assert!(fallback.starts_with(temporary_socket_dir()));
        assert!(fallback.as_os_str().as_bytes().len() < SUN_PATH);

        let long_profile = PathBuf::from("/tmp").join("pm-a8-profile-".repeat(12));
        let fallback = socket_path_with_runtime(&long_profile, None);
        assert!(fallback.starts_with(temporary_socket_dir()));
        assert!(fallback.as_os_str().as_bytes().len() < SUN_PATH);
    }
}

//! One cancellable worker per open document. Filesystem notifications are coalesced off the UI thread.
use pm_builtins::linked_folders::{self as linked, Tree};
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
#[derive(Default)]
pub struct Sync {
    key: Option<(u64, Vec<(String, std::path::PathBuf)>)>,
    cancel: Option<Arc<AtomicBool>>,
    changed: Arc<AtomicU64>,
    errors: Arc<std::sync::Mutex<Vec<String>>>,
    seen: u64,
    folders: Option<pm_model::Node>,
    document: u64,
}
impl Drop for Sync {
    fn drop(&mut self) {
        if let Some(c) = &self.cancel {
            c.store(true, Ordering::Release);
        }
    }
}
impl Sync {
    pub fn update(
        &mut self,
        p: &pm_kernel::Published,
        runtime: Arc<pm_builtins::Builtins>,
    ) -> bool {
        let folders = p.snapshot.root().and_then(|r| r.get("assetFolders"));
        let same = match (
            self.folders.as_ref().map(pm_model::Node::kind),
            folders.map(pm_model::Node::kind),
        ) {
            (Some(pm_model::NodeKind::Object(a)), Some(pm_model::NodeKind::Object(b))) => {
                Arc::ptr_eq(a, b)
            }
            (None, None) => true,
            _ => false,
        };
        if same && self.document == p.snapshot.doc_id {
            let now = self.changed.load(Ordering::Acquire);
            let changed = now != self.seen;
            self.seen = now;
            return changed;
        }
        self.folders = folders.cloned();
        self.document = p.snapshot.doc_id;
        let mut project = serde_json::json!({});
        project["assetFolders"] = folders
            .and_then(|n| pm_model::json::to_serde(n).ok())
            .unwrap_or_default();
        let roots = linked::roots(&project);
        let key = (p.snapshot.doc_id, roots.clone());
        if self.key.as_ref() != Some(&key) {
            if let Some(c) = self.cancel.take() {
                c.store(true, Ordering::Release);
            }
            self.key = Some(key);
            let cancel = Arc::new(AtomicBool::new(false));
            self.cancel = Some(cancel.clone());
            let changed = self.changed.clone();
            let errors = self.errors.clone();
            let document = p.snapshot.doc_id;
            if roots.is_empty() {
                runtime.update_folder_sync(Default::default());
            }
            if !roots.is_empty() {
                std::thread::spawn(move || {
                    #[cfg(target_os = "macos")]
                    let (tx, rx) = std::sync::mpsc::channel();
                    #[cfg(target_os = "macos")]
                    let paths: Vec<_> = roots.iter().map(|(_, p)| p.clone()).collect();
                    #[cfg(target_os = "macos")]
                    let attach = || {
                        let tx = tx.clone();
                        linked::watch::Watch::new(&paths, 0.3, move |events| {
                            let _ = tx.send(events);
                        })
                    };
                    #[cfg(target_os = "macos")]
                    let mut watcher = attach();
                    let handles: BTreeMap<_, _> = roots
                        .iter()
                        .filter_map(|(id, path)| {
                            std::fs::File::open(path).ok().map(|f| (id.clone(), f))
                        })
                        .collect();
                    let mut trees: BTreeMap<String, Tree> = BTreeMap::new();
                    let mut reported = std::collections::BTreeSet::new();
                    let mut events: Option<Vec<(std::path::PathBuf, u32)>> = None;
                    loop {
                        if cancel.load(Ordering::Acquire) {
                            break;
                        }
                        let mut states = BTreeMap::new();
                        for (id, path) in &roots {
                            states.insert(id.clone(), pm_panel_media::FolderSync::Syncing);
                            let _ = path;
                        }
                        changed.fetch_add(1, Ordering::Release);
                        runtime.update_folder_sync(states);
                        #[cfg(target_os = "macos")]
                        if watcher.is_none() {
                            watcher = attach();
                        }
                        #[cfg(target_os = "macos")]
                        let mut retry = watcher.is_none();
                        #[cfg(target_os = "linux")]
                        let mut retry = false;
                        #[cfg(target_os = "linux")]
                        let mut watch = LinuxWatch::new();
                        let mut states = BTreeMap::new();
                        for (id, original_path) in &roots {
                            let relocated = handles
                                .get(id)
                                .and_then(directory_path)
                                .filter(|p| p.is_dir());
                            let path = relocated.as_ref().unwrap_or(original_path);
                            #[cfg(target_os = "linux")]
                            if let Some(previous) = trees.get(id) {
                                for directory in previous.dirs.keys() {
                                    watch.add(directory);
                                }
                            }
                            let tree = match (&events, trees.get_mut(id)) {
                                (Some(events), Some(tree)) if tree.root == *path => {
                                    match linked::dirty_dirs(path, events) {
                                        Some(dirs) => {
                                            tree.refresh(&dirs);
                                            Some(tree.clone())
                                        }
                                        None => Tree::scan(path),
                                    }
                                }
                                _ => Tree::scan(path),
                            };
                            let found = tree.as_ref().is_some_and(|t| t.dirs.contains_key(path));
                            let mut busy = false;
                            if let Some(tree) = tree {
                                #[cfg(target_os = "linux")]
                                for directory in tree.dirs.keys() {
                                    // Files created between scanning and adding a new watch
                                    // are picked up by the follow-up scan.
                                    retry |= watch.add(directory);
                                }
                                match runtime.sync_linked(document, id, &tree, &cancel) {
                                    Ok(done) => {
                                        for (file, error) in done.failed {
                                            let message = format!("{file}: {error}");
                                            if reported.insert(message.clone()) {
                                                if let Ok(mut pending) = errors.lock() {
                                                    pending.push(message);
                                                }
                                            }
                                        }
                                    }
                                    Err(_) => busy = true,
                                }
                                retry |= busy;
                                trees.insert(id.clone(), tree);
                            }
                            retry |= !found;
                            states.insert(
                                id.clone(),
                                if !found {
                                    pm_panel_media::FolderSync::NotFound
                                } else if busy {
                                    pm_panel_media::FolderSync::Syncing
                                } else {
                                    pm_panel_media::FolderSync::Synced
                                },
                            );
                        }
                        if cancel.load(Ordering::Acquire) {
                            return;
                        }
                        changed.fetch_add(1, Ordering::Release);
                        runtime.update_folder_sync(states);
                        #[cfg(target_os = "linux")]
                        {
                            if !watch.wait(&cancel, retry) {
                                return;
                            }
                            events = None;
                        }
                        #[cfg(target_os = "macos")]
                        {
                            let deadline = std::time::Instant::now() + Duration::from_secs(2);
                            let first = loop {
                                if cancel.load(Ordering::Acquire) {
                                    return;
                                }
                                if retry && std::time::Instant::now() >= deadline {
                                    break vec![(
                                        std::path::PathBuf::new(),
                                        linked::watch::MUST_SCAN,
                                    )];
                                }
                                if let Ok(e) = rx.recv_timeout(Duration::from_millis(100)) {
                                    break e;
                                }
                            };
                            let mut batch = first;
                            while let Ok(e) = rx.recv_timeout(Duration::from_millis(300)) {
                                batch.extend(e);
                                if cancel.load(Ordering::Acquire) {
                                    return;
                                }
                            }
                            events = Some(batch);
                        }
                    }
                });
            }
        }
        let now = self.changed.load(Ordering::Acquire);
        let changed = now != self.seen;
        self.seen = now;
        changed
    }
}

#[cfg(target_os = "linux")]
struct LinuxWatch {
    fd: Option<std::os::fd::OwnedFd>,
    dirs: std::collections::BTreeSet<std::path::PathBuf>,
}

#[cfg(target_os = "linux")]
impl LinuxWatch {
    fn new() -> Self {
        use rustix::fs::inotify::{CreateFlags, init};
        Self {
            fd: init(CreateFlags::NONBLOCK | CreateFlags::CLOEXEC).ok(),
            dirs: Default::default(),
        }
    }

    fn add(&mut self, dir: &std::path::Path) -> bool {
        use rustix::fs::inotify::{WatchFlags as F, add_watch};
        let Some(fd) = &self.fd else { return false };
        if !self.dirs.insert(dir.to_owned()) {
            return false;
        }
        let flags = F::ONLYDIR
            | F::DONT_FOLLOW
            | F::CLOSE_WRITE
            | F::MOVE
            | F::MOVE_SELF
            | F::CREATE
            | F::DELETE
            | F::DELETE_SELF
            | F::ATTRIB;
        if add_watch(fd, dir, flags).is_err() {
            // Missing directories and exhausted inotify quotas use bounded polling.
            self.fd = None;
        }
        true
    }

    fn wait(self, cancel: &AtomicBool, retry: bool) -> bool {
        use rustix::fs::inotify::Reader;
        let start = std::time::Instant::now();
        let mut buf = [std::mem::MaybeUninit::uninit(); 4096];
        let mut reader = self.fd.map(|fd| Reader::new(fd, &mut buf));
        while !cancel.load(Ordering::Acquire) {
            if (retry || reader.is_none()) && start.elapsed() >= Duration::from_secs(2) {
                return true;
            }
            if let Some(reader) = &mut reader {
                match reader.next() {
                    Err(rustix::io::Errno::AGAIN | rustix::io::Errno::INTR) => (),
                    _ => {
                        std::thread::sleep(Duration::from_millis(300));
                        return !cancel.load(Ordering::Acquire);
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        false
    }
}

#[cfg(target_os = "linux")]
fn directory_path(file: &std::fs::File) -> Option<std::path::PathBuf> {
    use std::os::fd::AsRawFd;
    std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())).ok()
}

#[cfg(target_os = "macos")]
/// An open directory descriptor follows Finder renames and moves on its volume.
fn directory_path(file: &std::fs::File) -> Option<std::path::PathBuf> {
    use std::os::fd::AsRawFd;
    let mut bytes = [0u8; 1024];
    // SAFETY: F_GETPATH writes at most MAXPATHLEN bytes to this live buffer.
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETPATH, bytes.as_mut_ptr()) } != 0 {
        return None;
    }
    let end = bytes.iter().position(|b| *b == 0)?;
    use std::os::unix::ffi::OsStringExt;
    Some(std::ffi::OsString::from_vec(bytes[..end].to_vec()).into())
}

#[cfg(test)]
mod tests {
    #[test]
    #[cfg(target_os = "linux")]
    fn linux_watch_sees_a_new_file_and_honours_cancellation() {
        use super::*;
        let dir = tempfile::tempdir().unwrap();
        let mut watch = LinuxWatch::new();
        assert!(watch.add(dir.path()));
        assert!(!watch.add(dir.path()));
        std::fs::write(dir.path().join("still.png"), [1, 2]).unwrap();
        let start = std::time::Instant::now();
        assert!(watch.wait(&AtomicBool::new(false), true));
        assert!(start.elapsed() < Duration::from_secs(2));
        assert!(!LinuxWatch::new().wait(&AtomicBool::new(true), false));
    }

    #[test]
    fn directory_handle_follows_a_move() {
        let dir = tempfile::tempdir().unwrap();
        let before = dir.path().join("Before");
        std::fs::create_dir(&before).unwrap();
        let handle = std::fs::File::open(&before).unwrap();
        let after = dir.path().join("After");
        std::fs::rename(&before, &after).unwrap();
        assert_eq!(
            super::directory_path(&handle),
            Some(after.canonicalize().unwrap())
        );
    }
}

impl crate::session::Controller {
    pub(crate) fn poll_linked_sync(&mut self, cx: &mut gpui::Context<Self>) {
        let (Some(session), Some(runtime)) = (&self.session, self.builtins.runtime.clone()) else {
            return;
        };
        let Some(p) = self.kernel.published(&session.project) else {
            return;
        };
        let changed = self.linked_sync.update(&p, runtime);
        if let Ok(mut pending) = self.linked_sync.errors.lock() {
            for message in pending.drain(..) {
                self.errors.borrow_mut().push("Import", &message);
                self.message = message;
            }
        }
        if changed {
            self.media_refresh.reset();
            self.refresh_media(cx);
            self.update_builtins(cx);
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod worker_tests {
    use super::*;
    #[test]
    fn watcher_worker_reports_deletion_without_removing_the_asset() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().join("Finder");
        std::fs::create_dir(&root).unwrap();
        let file = root.join("still.png");
        std::fs::write(
            &file,
            crate::mcp_services::png(&[12, 34, 56, 255], 1, 1).unwrap(),
        )
        .unwrap();
        let tree = Tree::scan(&root).unwrap();
        let s = tree.dirs[&root];
        let desk = crate::parity_tests::Desk::new(
            serde_json::json!({"id":"p","compId":"c","w":64,"h":64,"fps":30,"dur":1,"layers":[],"assets":{},"assetFolders":{"f_root":{"id":"f_root","name":"Finder","parent":null,"link":{"path":root.to_string_lossy(),"ino":s.ino,"dev":s.dev}}}}),
        );
        let runtime = Arc::new(
            pm_builtins::Builtins::new(desk.kernel(), &desk.session.project, || {}).unwrap(),
        );
        runtime
            .sync_linked(
                desk.published().snapshot.doc_id,
                "f_root",
                &tree,
                &AtomicBool::new(false),
            )
            .unwrap();
        let mut sync = Sync::default();
        sync.update(&desk.published(), runtime.clone());
        let wait = |minimum| {
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while sync.changed.load(Ordering::Acquire) < minimum {
                assert!(
                    std::time::Instant::now() < deadline,
                    "watcher worker timed out"
                );
                std::thread::sleep(Duration::from_millis(50));
            }
        };
        wait(2);
        let before = sync.changed.load(Ordering::Acquire);
        let history = desk.published().history.entries;
        std::fs::remove_file(file).unwrap();
        wait(before + 2);
        assert!(sync.update(&desk.published(), runtime.clone()));
        assert_eq!(desk.published().history.entries, history);
        let value = desk.published().snapshot.document.to_value().unwrap();
        assert_eq!(value.get("assets").unwrap().as_object().unwrap().len(), 1);
        drop(sync);
        runtime.close();
    }
}

//! What this desktop can hand us for a screencast, probed once.
//!
//! The ScreenCast portal is the only route to a screen on Wayland: the
//! compositor picks the source and hands back a PipeWire node. Version 3 is
//! where multiple streams and the persist mode a restore token rides on arrive,
//! so a portal below it cannot be negotiated the way the recorder asks. Absent,
//! unreachable or too old is the clean unsupported result, not a failure to
//! explain.
//!
//! The probe crosses D-Bus, so it never runs on the frame: it starts once on a
//! worker of its own and is cached, and `false` is what the first caller and
//! every failed probe read.
use std::sync::{
    OnceLock,
    atomic::{AtomicU8, Ordering},
};

use ashpd::enumflags2::BitFlags;

/// Multiple streams and the persist mode arrived together in version 3.
const NEEDED: u32 = 3;
const UNPROBED: u8 = 0;
const PROBING: u8 = 1;
const SUPPORTED: u8 = 2;
const UNSUPPORTED: u8 = 3;
static STATE: AtomicU8 = AtomicU8::new(UNPROBED);
static CAPS: OnceLock<Option<Caps>> = OnceLock::new();

/// What the portal answered: its interface version and the source kinds it
/// offers, which is what the recorder's source list and its unsupported copy
/// both read.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Caps {
    pub(crate) version: u32,
    pub(crate) sources: BitFlags<ashpd::desktop::screencast::SourceType>,
}

/// Whether a screencast can be negotiated here. Starts the probe if it has not
/// run and answers `false` until the probe lands, which is the honest reading
/// while nobody knows yet.
pub(crate) fn supported() -> bool {
    warm();
    STATE.load(Ordering::Acquire) == SUPPORTED
}

/// The answered capabilities, once the probe has landed.
pub(crate) fn caps() -> Option<Caps> {
    warm();
    *CAPS.get()?
}

/// Starts the probe, and does nothing after the first call or while one is in
/// flight. A worker that cannot even be spawned leaves the answer unsupported.
fn warm() {
    let state = STATE.compare_exchange(
        UNPROBED,
        PROBING,
        Ordering::AcqRel,
        Ordering::Acquire,
    );
    let spawned = state.is_ok()
        && std::thread::Builder::new()
            .name("pm-screen-cast-probe".into())
            .spawn(|| {
                let answer = futures::executor::block_on(probe());
                let next = match answer {
                    Some(caps) if caps.version >= NEEDED => SUPPORTED,
                    _ => UNSUPPORTED,
                };
                CAPS.set(answer).ok();
                STATE.store(next, Ordering::Release);
            })
            .is_ok();
    if !spawned && state.is_ok() {
        STATE.store(UNSUPPORTED, Ordering::Release);
    }
}

/// The portal's ScreenCast version and available source kinds; `None` when the
/// session bus has no such interface.
async fn probe() -> Option<Caps> {
    use ashpd::desktop::screencast::Screencast;
    let screencast = Screencast::new().await.ok()?;
    let version = screencast.version();
    let sources = screencast
        .available_source_types()
        .await
        .unwrap_or(BitFlags::empty());
    Some(Caps { version, sources })
}

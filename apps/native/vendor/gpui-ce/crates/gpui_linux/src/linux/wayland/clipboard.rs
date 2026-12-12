use std::{
    fs::File,
    io::{ErrorKind, Write},
    os::fd::{AsRawFd, BorrowedFd, OwnedFd},
};

use calloop::{LoopHandle, PostAction};
use filedescriptor::Pipe;
use strum::IntoEnumIterator;
use zeroize::{Zeroize, Zeroizing};
use wayland_client::{Connection, protocol::wl_data_offer::WlDataOffer};
use wayland_protocols::wp::primary_selection::zv1::client::zwp_primary_selection_offer_v1::ZwpPrimarySelectionOfferV1;

use crate::linux::{
    WaylandClientStatePtr,
    platform::{PIPE_READ_TIMEOUT, read_fd_with_timeout_limit, read_secure_fd_with_timeout_limit},
};
use gpui::{ClipboardEntry, ClipboardItem, ClipboardReadError, Image, ImageFormat, hash};

/// Text mime types that we'll offer to other programs.
pub(crate) const TEXT_MIME_TYPES: [&str; 3] =
    ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"];
pub(crate) const FILE_LIST_MIME_TYPE: &str = "text/uri-list";
/// Metadata attached to a GPUI clipboard string. It is app-internal structured
/// data, never text a person is asked to see, so it travels in its own MIME type.
pub(crate) const METADATA_MIME_TYPE: &str = "application/x-gpui-clipboard-metadata";

/// Text mime types that we'll accept from other programs.
pub(crate) const ALLOWED_TEXT_MIME_TYPES: [&str; 3] =
    ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"];

/// Clipboard transfers larger than this are refused rather than buffered without bound.
const CLIPBOARD_READ_LIMIT: usize = 16 * 1024 * 1024;
/// Secure paste is for credentials, not arbitrary large clipboard documents.
const SECURE_CLIPBOARD_READ_LIMIT: usize = 4 * 1024;

fn refuse_owned_secure_clipboard_read(owns_clipboard: bool, self_mime_offered: bool) -> bool {
    owns_clipboard && self_mime_offered
}

pub(crate) enum PendingReadKind {
    Text {
        metadata: Option<filedescriptor::FileDescriptor>,
    },
    Image(ImageFormat),
    Html,
}

pub(crate) struct PendingClipboardRead {
    pub(crate) content: filedescriptor::FileDescriptor,
    pub(crate) kind: PendingReadKind,
    html: Option<filedescriptor::FileDescriptor>,
    preview: Option<filedescriptor::FileDescriptor>,
}

pub(crate) struct Clipboard {
    connection: Connection,
    loop_handle: LoopHandle<'static, WaylandClientStatePtr>,
    self_mime: String,

    // Internal clipboard
    contents: Option<ClipboardItem>,
    owned_contents: Option<u64>,
    primary_contents: Option<ClipboardItem>,
    owned_primary_contents: Option<u64>,
    next_source: u64,

    // External clipboard
    cached_read: Option<ClipboardItem>,
    current_offer: Option<DataOffer<WlDataOffer>>,
    cached_primary_read: Option<ClipboardItem>,
    current_primary_offer: Option<DataOffer<ZwpPrimarySelectionOfferV1>>,
}

pub(crate) trait ReceiveData {
    fn receive_data(&self, mime_type: String, fd: BorrowedFd<'_>);
}

impl ReceiveData for WlDataOffer {
    fn receive_data(&self, mime_type: String, fd: BorrowedFd<'_>) {
        self.receive(mime_type, fd);
    }
}

impl ReceiveData for ZwpPrimarySelectionOfferV1 {
    fn receive_data(&self, mime_type: String, fd: BorrowedFd<'_>) {
        self.receive(mime_type, fd);
    }
}

#[derive(Clone, Debug)]
/// Wrapper for `WlDataOffer` and `ZwpPrimarySelectionOfferV1`, used to help track mime types.
pub(crate) struct DataOffer<T: ReceiveData> {
    pub inner: T,
    mime_types: Vec<String>,
}

impl<T: ReceiveData> DataOffer<T> {
    pub fn new(offer: T) -> Self {
        Self {
            inner: offer,
            mime_types: Vec::new(),
        }
    }

    pub fn add_mime_type(&mut self, mime_type: String) {
        self.mime_types.push(mime_type)
    }

    fn has_mime_type(&self, mime_type: &str) -> bool {
        self.mime_types.iter().any(|t| t == mime_type)
    }

    fn read_bytes(&self, connection: &Connection, mime_type: &str) -> Option<Vec<u8>> {
        let pipe = Pipe::new().unwrap();
        self.inner.receive_data(mime_type.to_string(), unsafe {
            BorrowedFd::borrow_raw(pipe.write.as_raw_fd())
        });
        let fd = pipe.read;
        drop(pipe.write);

        connection.flush().unwrap();

        match read_fd_with_timeout_limit(fd, PIPE_READ_TIMEOUT, CLIPBOARD_READ_LIMIT) {
            Ok(bytes) => Some(bytes),
            Err(err) => {
                log::error!("error reading clipboard pipe: {err:?}");
                None
            }
        }
    }

    fn read_text(&self, connection: &Connection) -> Option<ClipboardItem> {
        let mime_type = self.mime_types.iter().find(|&mime_type| {
            ALLOWED_TEXT_MIME_TYPES
                .iter()
                .any(|&allowed| allowed == mime_type)
        })?;
        let bytes = self.read_bytes(connection, mime_type)?;
        let text_content = match String::from_utf8(bytes) {
            Ok(content) => content,
            Err(e) => {
                log::error!("Failed to convert clipboard content to UTF-8: {}", e);
                return None;
            }
        };

        // Normalize the text to unix line endings, otherwise
        // copying from eg: firefox inserts a lot of blank
        // lines, and that is super annoying.
        let result = text_content.replace("\r\n", "\n");
        Some(ClipboardItem::new_string(result))
    }

    fn read_secure_bytes(&self, connection: &Connection, mime_type: &str) -> Option<Zeroizing<Vec<u8>>> {
        let pipe = Pipe::new().unwrap();
        self.inner.receive_data(mime_type.to_string(), unsafe {
            BorrowedFd::borrow_raw(pipe.write.as_raw_fd())
        });
        let fd = pipe.read;
        drop(pipe.write);

        connection.flush().unwrap();

        match read_secure_fd_with_timeout_limit(fd, PIPE_READ_TIMEOUT, SECURE_CLIPBOARD_READ_LIMIT) {
            Ok(bytes) => Some(bytes),
            Err(err) => {
                log::error!("error reading secure clipboard pipe: {err:?}");
                None
            }
        }
    }

    fn read_text_zeroizing(&self, connection: &Connection) -> Option<Zeroizing<String>> {
        let mime_type = self.mime_types.iter().find(|&mime_type| {
            ALLOWED_TEXT_MIME_TYPES
                .iter()
                .any(|&allowed| allowed == mime_type)
        })?;
        let mut bytes = self.read_secure_bytes(connection, mime_type)?;
        // Move the bounded allocation into the string without copying it. On
        // invalid UTF-8 recover and wipe the received bytes explicitly.
        let mut text = match String::from_utf8(std::mem::take(&mut *bytes)) {
            Ok(text) => Zeroizing::new(text),
            Err(error) => {
                let mut bytes = error.into_bytes();
                bytes.zeroize();
                return None;
            }
        };
        if text.contains("\r\n") {
            let mut normalized = Zeroizing::new(String::with_capacity(text.len()));
            let mut chars = text.chars().peekable();
            while let Some(ch) = chars.next() {
                if ch != '\r' || chars.peek() != Some(&'\n') {
                    normalized.push(ch);
                }
            }
            text.zeroize();
            text = normalized;
        }
        Some(text)
    }

    fn read_metadata(&self, connection: &Connection) -> Option<String> {
        if !self.has_mime_type(METADATA_MIME_TYPE) {
            return None;
        }
        let bytes = self.read_bytes(connection, METADATA_MIME_TYPE)?;
        match String::from_utf8(bytes) {
            Ok(metadata) => Some(metadata),
            Err(error) => {
                log::error!("Failed to convert clipboard metadata to UTF-8: {error}");
                None
            }
        }
    }

    fn read_image(&self, connection: &Connection) -> Option<ClipboardItem> {
        for format in ImageFormat::iter() {
            let mime_type = format.mime_type();
            if !self.has_mime_type(mime_type) {
                continue;
            }

            if let Some(bytes) = self.read_bytes(connection, mime_type) {
                let id = hash(&bytes);
                return Some(ClipboardItem {
                    entries: vec![ClipboardEntry::Image(Image { format, bytes, id })],
                });
            }
        }
        None
    }
}

impl Clipboard {
    pub fn new(
        connection: Connection,
        loop_handle: LoopHandle<'static, WaylandClientStatePtr>,
    ) -> Self {
        Self {
            connection,
            loop_handle,
            self_mime: format!("pid/{}", std::process::id()),

            contents: None,
            owned_contents: None,
            primary_contents: None,
            owned_primary_contents: None,
            next_source: 0,

            cached_read: None,
            current_offer: None,
            cached_primary_read: None,
            current_primary_offer: None,
        }
    }

    pub fn set(&mut self, item: ClipboardItem) {
        self.contents = Some(item);
        self.owned_contents = None;
    }

    pub fn set_primary(&mut self, item: ClipboardItem) {
        self.primary_contents = Some(item);
        self.owned_primary_contents = None;
    }

    pub fn source_token(&mut self) -> u64 {
        self.next_source += 1;
        self.next_source
    }

    pub fn mark_owned(&mut self, source: u64) {
        if self.contents.is_some() {
            self.owned_contents = Some(source);
        }
    }

    pub fn mark_primary_owned(&mut self, source: u64) {
        if self.primary_contents.is_some() {
            self.owned_primary_contents = Some(source);
        }
    }

    pub fn cancel_source(&mut self, source: u64) {
        if self.owned_contents == Some(source) {
            self.owned_contents = None;
            self.contents = None;
            self.cached_read = None;
        }
    }

    pub fn cancel_primary_source(&mut self, source: u64) {
        if self.owned_primary_contents == Some(source) {
            self.owned_primary_contents = None;
            self.primary_contents = None;
            self.cached_primary_read = None;
        }
    }

    pub fn owns_clipboard(&self) -> bool {
        self.owned_contents.is_some() && self.contents.is_some()
    }

    fn owns_primary(&self) -> bool {
        self.owned_primary_contents.is_some() && self.primary_contents.is_some()
    }

    pub fn set_offer(&mut self, data_offer: Option<DataOffer<WlDataOffer>>) {
        self.cached_read = None;
        self.current_offer = data_offer;
    }

    pub fn set_primary_offer(&mut self, data_offer: Option<DataOffer<ZwpPrimarySelectionOfferV1>>) {
        self.cached_primary_read = None;
        self.current_primary_offer = data_offer;
    }

    pub fn self_mime(&self) -> String {
        self.self_mime.clone()
    }

    pub fn send(&self, mime_type: String, fd: OwnedFd) {
        let bytes = if mime_type == METADATA_MIME_TYPE {
            self.contents
                .as_ref()
                .and_then(|contents| contents.metadata().cloned())
                .map(String::into_bytes)
        } else {
            self.contents
                .as_ref()
                .and_then(|contents| contents.text())
                .map(String::into_bytes)
        };
        if let Some(bytes) = bytes {
            self.send_bytes(fd, bytes);
        }
    }

    pub fn send_primary(&self, mime_type: String, fd: OwnedFd) {
        let bytes = if mime_type == METADATA_MIME_TYPE {
            self.primary_contents
                .as_ref()
                .and_then(|contents| contents.metadata().cloned())
                .map(String::into_bytes)
        } else {
            self.primary_contents
                .as_ref()
                .and_then(|contents| contents.text())
                .map(String::into_bytes)
        };
        if let Some(bytes) = bytes {
            self.send_bytes(fd, bytes);
        }
    }

    pub fn read(&mut self) -> Option<ClipboardItem> {
        let offer = self.current_offer.as_ref()?;
        if let Some(cached) = self.cached_read.clone() {
            return Some(cached);
        }

        if self.owns_clipboard() && offer.has_mime_type(&self.self_mime) {
            return self.contents.clone();
        }

        let mut item = offer
            .read_text(&self.connection)
            .or_else(|| offer.read_image(&self.connection))?;
        if let Some(metadata) = offer.read_metadata(&self.connection)
            && item.entries.len() == 1
            && let Some(gpui::ClipboardEntry::String(text)) = item.entries.first_mut()
        {
            text.metadata = Some(metadata);
        }

        self.cached_read = Some(item.clone());
        Some(item)
    }

    /// Starts the compositor transfer and returns only its pipe endpoints. The
    /// potentially slow waits happen on a background executor, not in the UI
    /// event loop. Reading the cached internal item remains synchronous because
    /// no clipboard owner round trip is involved.
    pub fn start_read(&mut self) -> Option<Result<PendingClipboardRead, ClipboardItem>> {
        let offer = self.current_offer.as_ref()?;
        let rich = offer.has_mime_type("text/html");
        let files = offer.has_mime_type(FILE_LIST_MIME_TYPE);
        if !rich && !files && let Some(cached) = self.cached_read.clone() {
            return Some(Err(cached));
        }
        if self.owns_clipboard() && offer.has_mime_type(&self.self_mime) {
            return self.contents.clone().map(Err);
        }

        let receive = |mime: &str| {
            let pipe = Pipe::new().ok()?;
            offer.inner.receive_data(mime.to_string(), unsafe {
                BorrowedFd::borrow_raw(pipe.write.as_raw_fd())
            });
            Some(pipe.read)
        };
        let text = ALLOWED_TEXT_MIME_TYPES.iter().copied().find(|mime| offer.has_mime_type(mime));
        let image = ImageFormat::iter().find(|format| offer.has_mime_type(format.mime_type()));
        let (content, kind) = if files {
            (receive(FILE_LIST_MIME_TYPE)?, PendingReadKind::Text { metadata: None })
        } else if let Some(mime) = text {
            let content = receive(mime)?;
            let metadata = offer.has_mime_type(METADATA_MIME_TYPE)
                .then(|| receive(METADATA_MIME_TYPE)).flatten();
            (content, PendingReadKind::Text { metadata })
        } else if let Some(format) = image {
            (receive(format.mime_type())?, PendingReadKind::Image(format))
        } else if rich {
            (receive("text/html")?, PendingReadKind::Html)
        } else {
            return None;
        };
        let html = (rich && !files && !matches!(kind, PendingReadKind::Html))
            .then(|| receive("text/html")).flatten();
        // Some browsers offer a plain label alongside editable HTML and a
        // raster fallback. Text fields still need the label on ordinary paste.
        let preview = (html.is_some() && matches!(kind, PendingReadKind::Text { .. })
            && offer.has_mime_type("image/png"))
            .then(|| receive("image/png")).flatten();
        self.connection.flush().ok()?;
        Some(Ok(PendingClipboardRead { content, kind, html, preview }))
    }

    pub fn finish_read(pending: PendingClipboardRead) -> Option<ClipboardItem> {
        let read = |fd| read_fd_with_timeout_limit(fd, PIPE_READ_TIMEOUT, CLIPBOARD_READ_LIMIT).ok();
        let bytes = read(pending.content)?;
        let item = match pending.kind {
            PendingReadKind::Image(format) => {
                let id = hash(&bytes);
                ClipboardItem { entries: vec![ClipboardEntry::Image(Image { format, bytes, id })] }
            }
            PendingReadKind::Text { metadata } => {
                let text = String::from_utf8(bytes).ok()?.replace("\r\n", "\n");
                match metadata.and_then(read).and_then(|bytes| String::from_utf8(bytes).ok()) {
                    Some(metadata) => ClipboardItem::new_string_with_metadata(text, metadata),
                    None => ClipboardItem::new_string(text),
                }
            }
            PendingReadKind::Html => return Some(crate::with_html(
                ClipboardItem::new_string(String::new()), String::from_utf8(bytes).ok()?,
            )),
        };
        let mut item = match pending.html.and_then(read).and_then(|bytes| String::from_utf8(bytes).ok()) {
            Some(html) => crate::with_html(item, html),
            None => item,
        };
        if let Some(bytes) = pending.preview.and_then(read).filter(|bytes| !bytes.is_empty()) {
            let id = hash(&bytes);
            item.entries.push(ClipboardEntry::Image(Image { format: ImageFormat::Png, bytes, id }));
        }
        Some(item)
    }

    pub fn read_async(
        &mut self,
        executor: &gpui::BackgroundExecutor,
    ) -> gpui::Task<Result<Option<ClipboardItem>, ClipboardReadError>> {
        let pending = self.start_read();
        executor.spawn(async move {
            match pending {
                Some(Ok(pending)) => Ok(Self::finish_read(pending)),
                Some(Err(item)) => Ok(Some(item)),
                None => Ok(None),
            }
        })
    }

    pub fn read_text_uncached_zeroizing(&mut self) -> Option<Zeroizing<String>> {
        let offer = self.current_offer.as_ref()?;
        if refuse_owned_secure_clipboard_read(
            self.owns_clipboard(),
            offer.has_mime_type(&self.self_mime),
        ) {
            return None;
        }
        offer.read_text_zeroizing(&self.connection)
    }

    pub fn read_primary(&mut self) -> Option<ClipboardItem> {
        let offer = self.current_primary_offer.as_ref()?;
        if let Some(cached) = self.cached_primary_read.clone() {
            return Some(cached);
        }

        if self.owns_primary() && offer.has_mime_type(&self.self_mime) {
            return self.primary_contents.clone();
        }

        let mut item = offer
            .read_text(&self.connection)
            .or_else(|| offer.read_image(&self.connection))?;
        if let Some(metadata) = offer.read_metadata(&self.connection)
            && item.entries.len() == 1
            && let Some(gpui::ClipboardEntry::String(text)) = item.entries.first_mut()
        {
            text.metadata = Some(metadata);
        }

        self.cached_primary_read = Some(item.clone());
        Some(item)
    }

    pub fn send_bytes(&self, fd: OwnedFd, bytes: Vec<u8>) {
        let mut written = 0;
        unsafe {
            let flags = libc::fcntl(fd.as_raw_fd(), libc::F_GETFL);
            if flags >= 0 {
                libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK);
            }
        }
        self.loop_handle
            .insert_source(
                calloop::generic::Generic::new(
                    File::from(fd),
                    calloop::Interest::WRITE,
                    calloop::Mode::Level,
                ),
                move |_, file, _| {
                    let file = unsafe { file.get_mut() };
                    loop {
                        match file.write(&bytes[written..]) {
                            Ok(n) if written + n == bytes.len() => {
                                written += n;
                                break Ok(PostAction::Remove);
                            }
                            Ok(n) => written += n,
                            Err(err) if err.kind() == ErrorKind::WouldBlock => {
                                break Ok(PostAction::Continue);
                            }
                            Err(_) => break Ok(PostAction::Remove),
                        }
                    }
                },
            )
            .unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::refuse_owned_secure_clipboard_read;

    #[test]
    fn app_owned_clipboard_is_refused_on_the_secure_read_path() {
        assert!(refuse_owned_secure_clipboard_read(true, true));
    }

    #[test]
    fn external_clipboard_uses_the_bounded_secure_offer_read() {
        assert!(!refuse_owned_secure_clipboard_read(false, false));
        assert!(!refuse_owned_secure_clipboard_read(false, true));
        assert!(!refuse_owned_secure_clipboard_read(true, false));
    }
}

//! Clipboard reads behind the `gfx-egui` paste shortcut on Linux (#772).
//!
//! The native hosts do not run `egui-winit`, so nothing else turns Ctrl+V
//! into `egui::Event::Paste`. [`FrameHost`] reports the shortcut through
//! `take_paste_request`; X11 answers with a `CLIPBOARD` conversion and
//! Wayland with a selection-offer pipe, and both hand the UTF-8 text to
//! `FrameHost::paste`. Neither blocks the UI thread waiting on the owner.
//! The PRIMARY selection is deliberately never read: a password field must
//! not pick up whatever text was last highlighted.
//!
//!
//! Copy and cut go the other way: `take_copy_request` hands the host the
//! text, and the window then owns the selection (X11 `CLIPBOARD`, a Wayland
//! `wl_data_source`) and serves it to whoever pastes. Nothing outlives the
//! window; a clipboard manager, where one runs, keeps its own copy.
//!
//! [`FrameHost`]: crate::gfx_egui::runner::FrameHost

use std::io::{Read, Write};
use std::os::fd::{AsFd, AsRawFd};

use x11rb::connection::{Connection as _, RequestConnection as _};
use x11rb::protocol::xproto::{
    AtomEnum, ConnectionExt as _, EventMask, PropMode, SelectionClearEvent, SelectionNotifyEvent,
    SelectionRequestEvent, SELECTION_NOTIFY_EVENT,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use zeroize::Zeroizing;

use crate::gfx_egui::runner::CLIPBOARD_TEXT_LIMIT;

/// Selection-offer MIME types accepted as text, most preferred first.
const PASTE_MIME_TYPES: [&str; 5] = [
    "text/plain;charset=utf-8",
    "text/plain; charset=utf-8",
    "UTF8_STRING",
    "text/plain",
    "STRING",
];

/// MIME types a copied text is offered as on Wayland, in the order offered.
pub(crate) const COPY_MIME_TYPES: [&str; 5] = [
    "text/plain;charset=utf-8",
    "UTF8_STRING",
    "text/plain",
    "TEXT",
    "STRING",
];

/// Write `bytes` to a selection pipe and close it. The reader chose the
/// pipe's flags, so a non-blocking one is waited on instead of dropped; a
/// reader that went away ends the write quietly. Called off the UI thread:
/// a pipe holds 64 KiB and the reader drains it at its own pace.
pub(crate) fn write_selection(mut pipe: impl Write + AsFd, bytes: &[u8]) {
    let mut rest = bytes;
    while !rest.is_empty() {
        match pipe.write(rest) {
            Ok(0) => return,
            Ok(written) => rest = &rest[written..],
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                let mut poll = libc::pollfd {
                    fd: pipe.as_fd().as_raw_fd(),
                    events: libc::POLLOUT,
                    revents: 0,
                };
                // SAFETY: one valid pollfd for a descriptor `pipe` keeps open.
                if unsafe { libc::poll(&raw mut poll, 1, 5_000) } <= 0 {
                    return;
                }
            }
            Err(_) => return,
        }
    }
}

/// Decode clipboard bytes as UTF-8. `None` for invalid UTF-8 or more than
/// [`CLIPBOARD_TEXT_LIMIT`] bytes (dropped rather than silently truncated).
/// The input buffer is zeroized either way.
pub(crate) fn utf8_text(mut bytes: Zeroizing<Vec<u8>>) -> Option<Zeroizing<String>> {
    if bytes.len() > CLIPBOARD_TEXT_LIMIT {
        return None;
    }
    match String::from_utf8(std::mem::take(&mut *bytes)) {
        Ok(text) => Some(Zeroizing::new(text)),
        Err(error) => {
            drop(Zeroizing::new(error.into_bytes()));
            None
        }
    }
}

/// The MIME type to request from a selection offer, if it offers text.
pub(crate) fn paste_mime_type(offered: &[String]) -> Option<String> {
    PASTE_MIME_TYPES
        .iter()
        .find(|wanted| offered.iter().any(|mime| mime == *wanted))
        .map(|mime| (*mime).to_owned())
}

/// Progress of a non-blocking selection-pipe read.
pub(crate) enum PipeRead {
    /// More data may follow; keep the source registered.
    More,
    /// The owner closed the pipe; `buffer` holds the whole selection.
    Done,
    /// Read error or oversized selection; drop what was read.
    Abort,
}

/// Read one readiness-sized chunk from a selection pipe into `buffer`.
pub(crate) fn read_pipe_chunk(mut pipe: impl Read, buffer: &mut Zeroizing<Vec<u8>>) -> PipeRead {
    let mut chunk = Zeroizing::new([0u8; 4096]);
    match pipe.read(&mut chunk[..]) {
        Ok(0) => PipeRead::Done,
        Ok(read) if buffer.len() + read <= CLIPBOARD_TEXT_LIMIT => {
            buffer.extend_from_slice(&chunk[..read]);
            PipeRead::More
        }
        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => PipeRead::More,
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => PipeRead::More,
        Ok(_) | Err(_) => {
            buffer.clear();
            PipeRead::Abort
        }
    }
}

/// X11 `CLIPBOARD` reads: ask the owner to convert the selection into a
/// property on our window, then read it when `SelectionNotify` arrives.
pub(crate) struct X11Clipboard {
    win: u32,
    clipboard: u32,
    utf8: u32,
    property: u32,
    targets: u32,
    text_plain_utf8: u32,
    /// The text this window serves while it owns `CLIPBOARD`.
    owned: Option<String>,
}

/// What a `SelectionRequest` for an owned text is answered with.
#[derive(Debug, PartialEq, Eq)]
enum CopyReply {
    /// The list of supported targets.
    Targets,
    /// The text itself.
    Text,
    /// Not a target this owner converts to.
    Refuse,
}

/// Whether an X11 `SelectionNotify` refusing `UTF8_STRING` (`property == 0`)
/// should retry once with the legacy `STRING` target.
fn should_fallback_to_string(property: u32, target: u32, utf8_atom: u32) -> bool {
    property == 0 && target == utf8_atom
}

/// Whether an X11 selection property type carries plain text we can decode.
fn accepts_property_type(reply_type: u32, utf8_atom: u32) -> bool {
    reply_type == utf8_atom || reply_type == u32::from(AtomEnum::STRING)
}

impl X11Clipboard {
    /// `None` when the server cannot intern the atoms; paste is then
    /// unavailable but the window still works.
    pub(crate) fn new(conn: &RustConnection, win: u32) -> Option<Self> {
        let atom = |name: &[u8]| Some(conn.intern_atom(false, name).ok()?.reply().ok()?.atom);
        Some(Self {
            win,
            clipboard: atom(b"CLIPBOARD")?,
            utf8: atom(b"UTF8_STRING")?,
            property: atom(b"KERNAL_GFX_PASTE")?,
            targets: atom(b"TARGETS")?,
            text_plain_utf8: atom(b"text/plain;charset=utf-8")?,
            owned: None,
        })
    }

    /// Take ownership of `CLIPBOARD` and serve `text` from now on.
    pub(crate) fn set_text(&mut self, conn: &RustConnection, text: String) {
        let owner = conn.set_selection_owner(self.win, self.clipboard, x11rb::CURRENT_TIME);
        self.owned = owner.is_ok().then_some(text);
        let _ = conn.flush();
    }

    /// Another client took the selection: stop serving.
    pub(crate) fn clear(&mut self, event: &SelectionClearEvent) {
        if event.selection == self.clipboard {
            self.owned = None;
        }
    }

    fn reply_kind(&self, target: u32) -> CopyReply {
        if target == self.targets {
            CopyReply::Targets
        } else if target == self.utf8
            || target == self.text_plain_utf8
            || target == u32::from(AtomEnum::STRING)
        {
            CopyReply::Text
        } else {
            CopyReply::Refuse
        }
    }

    /// Answer a paste from another client (or this one) with the owned
    /// text. A refusal is still answered, with property `None`, so the
    /// requestor is not left waiting. Text too large for one request is
    /// refused: `INCR` transfers are not implemented.
    pub(crate) fn serve(&self, conn: &RustConnection, request: &SelectionRequestEvent) {
        // Obsolete clients send property `None` and expect the target atom.
        let property = if request.property == 0 {
            request.target
        } else {
            request.property
        };
        let text = self
            .owned
            .as_deref()
            .filter(|_| request.selection == self.clipboard)
            .filter(|text| text.len() + 64 <= conn.maximum_request_bytes());
        let stored = text.is_some_and(|text| match self.reply_kind(request.target) {
            CopyReply::Targets => conn
                .change_property32(
                    PropMode::REPLACE,
                    request.requestor,
                    property,
                    AtomEnum::ATOM,
                    &[
                        self.targets,
                        self.utf8,
                        self.text_plain_utf8,
                        u32::from(AtomEnum::STRING),
                    ],
                )
                .is_ok(),
            CopyReply::Text => conn
                .change_property8(
                    PropMode::REPLACE,
                    request.requestor,
                    property,
                    request.target,
                    text.as_bytes(),
                )
                .is_ok(),
            CopyReply::Refuse => false,
        });
        let notify = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: request.time,
            requestor: request.requestor,
            selection: request.selection,
            target: request.target,
            property: if stored { property } else { 0 },
        };
        let _ = conn.send_event(false, request.requestor, EventMask::NO_EVENT, notify);
        let _ = conn.flush();
    }

    /// Ask the selection owner for the clipboard as UTF-8.
    pub(crate) fn request(&self, conn: &RustConnection) {
        self.request_target(conn, self.utf8);
    }

    /// Fallback request using legacy `STRING` when an owner refuses `UTF8_STRING`.
    pub(crate) fn request_string(&self, conn: &RustConnection) {
        self.request_target(conn, u32::from(AtomEnum::STRING));
    }

    fn request_target(&self, conn: &RustConnection, target: u32) {
        let _ = conn.convert_selection(
            self.win,
            self.clipboard,
            target,
            self.property,
            x11rb::CURRENT_TIME,
        );
        let _ = conn.flush();
    }

    /// Whether `event` answers [`Self::request`]; a refused conversion
    /// (property `None`) also counts, so the caller consumes it.
    pub(crate) fn answers(&self, event: &SelectionNotifyEvent) -> bool {
        event.requestor == self.win && event.selection == self.clipboard
    }

    /// Whether a refused `UTF8_STRING` conversion should retry once with `STRING`.
    pub(crate) fn should_fallback(&self, event: &SelectionNotifyEvent) -> bool {
        should_fallback_to_string(event.property, event.target, self.utf8)
    }

    /// Read and delete the converted property. `None` when the owner
    /// refused, answered in another type (including `INCR` for transfers
    /// too large to paste), or sent invalid UTF-8.
    pub(crate) fn receive(
        &self,
        conn: &RustConnection,
        event: &SelectionNotifyEvent,
    ) -> Option<Zeroizing<String>> {
        if event.property != self.property {
            return None;
        }
        let words = u32::try_from(CLIPBOARD_TEXT_LIMIT / 4).ok()?;
        let reply = conn
            .get_property(true, self.win, self.property, AtomEnum::ANY, 0, words)
            .ok()?
            .reply()
            .ok()?;
        let value = Zeroizing::new(reply.value);
        if !accepts_property_type(reply.type_, self.utf8) || reply.bytes_after != 0 {
            return None;
        }
        utf8_text(value)
    }
}

#[cfg(test)]
mod tests {
    use zeroize::Zeroizing;

    use super::{
        accepts_property_type, paste_mime_type, read_pipe_chunk, should_fallback_to_string,
        utf8_text, PipeRead,
    };
    use crate::gfx_egui::runner::CLIPBOARD_TEXT_LIMIT;
    use x11rb::protocol::xproto::AtomEnum;

    #[test]
    fn utf8_text_accepts_text_and_drops_invalid_or_oversized_clipboards() {
        let text = utf8_text(Zeroizing::new("p\u{e4}ss word\n".as_bytes().to_vec()));
        assert_eq!(
            text.as_deref().map(String::as_str),
            Some("p\u{e4}ss word\n")
        );
        assert!(utf8_text(Zeroizing::new(vec![0xff, 0xfe])).is_none());
        assert!(utf8_text(Zeroizing::new(vec![b'a'; CLIPBOARD_TEXT_LIMIT + 1])).is_none());
    }

    #[test]
    fn paste_mime_type_prefers_utf8_plain_text() {
        let offered = |list: &[&str]| list.iter().map(|m| (*m).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            paste_mime_type(&offered(&["text/plain", "text/plain;charset=utf-8"])).as_deref(),
            Some("text/plain;charset=utf-8")
        );
        assert_eq!(
            paste_mime_type(&offered(&["image/png", "text/plain; charset=utf-8"])).as_deref(),
            Some("text/plain; charset=utf-8")
        );
        assert_eq!(
            paste_mime_type(&offered(&["image/png", "UTF8_STRING"])).as_deref(),
            Some("UTF8_STRING")
        );
        assert_eq!(
            paste_mime_type(&offered(&["image/png", "STRING"])).as_deref(),
            Some("STRING")
        );
        assert_eq!(paste_mime_type(&offered(&["image/png"])), None);
    }

    #[test]
    fn pipe_reads_accumulate_until_eof_and_abort_when_oversized() {
        let mut buffer = Zeroizing::new(Vec::new());
        let mut source: &[u8] = b"secret";
        assert!(matches!(
            read_pipe_chunk(&mut source, &mut buffer),
            PipeRead::More
        ));
        assert!(matches!(
            read_pipe_chunk(&mut source, &mut buffer),
            PipeRead::Done
        ));
        assert_eq!(buffer.as_slice(), b"secret");

        let mut full = Zeroizing::new(vec![b'a'; CLIPBOARD_TEXT_LIMIT]);
        let mut more: &[u8] = b"x";
        assert!(matches!(
            read_pipe_chunk(&mut more, &mut full),
            PipeRead::Abort
        ));
        assert!(full.is_empty(), "an oversized read is discarded");
    }

    #[test]
    fn x11_copy_answers_targets_and_text_and_refuses_the_rest() {
        use super::{CopyReply, X11Clipboard};
        let clipboard = X11Clipboard {
            win: 1,
            clipboard: 2,
            utf8: 400,
            property: 3,
            targets: 401,
            text_plain_utf8: 402,
            owned: Some("copied".to_owned()),
        };
        assert_eq!(clipboard.reply_kind(401), CopyReply::Targets);
        assert_eq!(clipboard.reply_kind(400), CopyReply::Text);
        assert_eq!(clipboard.reply_kind(402), CopyReply::Text);
        assert_eq!(
            clipboard.reply_kind(u32::from(AtomEnum::STRING)),
            CopyReply::Text
        );
        assert_eq!(
            clipboard.reply_kind(999),
            CopyReply::Refuse,
            "an image target"
        );
    }

    #[test]
    fn a_selection_write_delivers_everything_through_a_small_pipe() {
        use std::io::Read as _;
        let (mut reader, writer) = std::io::pipe().expect("pipe");
        // Larger than a pipe buffer, so the write must wait on the reader.
        let text = "clipboard ".repeat(20_000);
        let sent = text.clone();
        let worker = std::thread::spawn(move || super::write_selection(writer, sent.as_bytes()));
        let mut received = String::new();
        reader
            .read_to_string(&mut received)
            .expect("read selection");
        worker.join().expect("writer finished");
        assert_eq!(received, text);
    }

    #[test]
    fn x11_fallback_retries_string_only_when_utf8_is_refused() {
        let utf8 = 400;
        let string = u32::from(AtomEnum::STRING);
        assert!(should_fallback_to_string(0, utf8, utf8));
        assert!(!should_fallback_to_string(99, utf8, utf8));
        assert!(!should_fallback_to_string(0, string, utf8));
        assert!(accepts_property_type(utf8, utf8));
        assert!(accepts_property_type(string, utf8));
        assert!(!accepts_property_type(999, utf8));
    }
}

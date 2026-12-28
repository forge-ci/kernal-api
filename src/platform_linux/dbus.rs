//! Minimal pure-Rust D-Bus 1.0 session-bus client/server over Unix sockets.
//!
//! Replaces `zbus` and `ksni` on Linux for the two small D-Bus consumers in
//! this crate: `global_hotkey` (`org.freedesktop.portal.GlobalShortcuts`) and
//! `system_tray` (`org.kde.StatusNotifierItem` + `com.canonical.dbusmenu`).

use std::collections::HashMap;
use std::io;
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::SocketAddr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::UnixStream;
use tokio::sync::{mpsc, oneshot};

pub(crate) const MSG_METHOD_CALL: u8 = 1;
pub(crate) const MSG_METHOD_RETURN: u8 = 2;
pub(crate) const MSG_ERROR: u8 = 3;
pub(crate) const MSG_SIGNAL: u8 = 4;

const HDR_PATH: u8 = 1;
const HDR_INTERFACE: u8 = 2;
const HDR_MEMBER: u8 = 3;
const HDR_ERROR_NAME: u8 = 4;
const HDR_REPLY_SERIAL: u8 = 5;
const HDR_DESTINATION: u8 = 6;
const HDR_SENDER: u8 = 7;
const HDR_SIGNATURE: u8 = 8;

/// A decoded D-Bus value (subset used by portals and StatusNotifierItem).
#[derive(Clone, Debug)]
#[allow(
    dead_code,
    reason = "variants used selectively by hotkey and tray backends"
)]
pub(crate) enum Value {
    Bool(bool),
    U8(u8),
    I32(i32),
    U32(u32),
    U64(u64),
    Str(String),
    ObjectPath(String),
    Signature(String),
    Bytes(Vec<u8>),
    Array(Vec<Value>),
    Dict(HashMap<String, Value>),
    Struct(Vec<Value>),
}

/// One framed D-Bus wire message.
#[derive(Clone, Debug)]
#[allow(dead_code, reason = "header fields inspected per message type")]
pub(crate) struct Message {
    pub(crate) endian: u8,
    pub(crate) msg_type: u8,
    pub(crate) serial: u32,
    pub(crate) reply_serial: Option<u32>,
    pub(crate) path: Option<String>,
    pub(crate) interface: Option<String>,
    pub(crate) member: Option<String>,
    pub(crate) error_name: Option<String>,
    pub(crate) destination: Option<String>,
    pub(crate) sender: Option<String>,
    pub(crate) signature: String,
    pub(crate) body: Vec<u8>,
}

/// Little-endian D-Bus wire encoder.
#[derive(Default)]
pub(crate) struct Encoder {
    buf: Vec<u8>,
}

pub(crate) type DictEntry<'a> = (&'a str, &'a str, &'a dyn Fn(&mut Encoder));

#[allow(
    dead_code,
    reason = "wire helpers shared between hotkey and tray backends"
)]
impl Encoder {
    pub(crate) fn new() -> Self {
        Self { buf: Vec::new() }
    }

    pub(crate) fn into_bytes(self) -> Vec<u8> {
        self.buf
    }

    pub(crate) fn align(&mut self, boundary: usize) {
        let rem = self.buf.len() % boundary;
        if rem != 0 {
            self.buf.resize(self.buf.len() + (boundary - rem), 0);
        }
    }

    pub(crate) fn push_u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    pub(crate) fn push_bool(&mut self, v: bool) {
        self.push_u32(u32::from(v));
    }

    pub(crate) fn push_i32(&mut self, v: i32) {
        self.align(4);
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub(crate) fn push_u32(&mut self, v: u32) {
        self.align(4);
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub(crate) fn push_str(&mut self, s: &str) {
        let len = u32::try_from(s.len()).unwrap_or(u32::MAX);
        self.push_u32(len);
        self.buf.extend_from_slice(s.as_bytes());
        self.buf.push(0);
    }

    pub(crate) fn push_sig(&mut self, sig: &str) {
        let len = u8::try_from(sig.len()).unwrap_or(u8::MAX);
        self.push_u8(len);
        self.buf.extend_from_slice(sig.as_bytes());
        self.buf.push(0);
    }

    pub(crate) fn push_bytes(&mut self, bytes: &[u8]) {
        let len = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
        self.push_u32(len);
        self.buf.extend_from_slice(bytes);
    }

    pub(crate) fn push_array(&mut self, elem_align: usize, f: impl FnOnce(&mut Self)) {
        self.align(4);
        let len_pos = self.buf.len();
        self.buf.extend_from_slice(&0u32.to_le_bytes());
        self.align(elem_align);
        let start = self.buf.len();
        f(self);
        let byte_len = u32::try_from(self.buf.len() - start).unwrap_or(u32::MAX);
        self.buf[len_pos..len_pos + 4].copy_from_slice(&byte_len.to_le_bytes());
    }

    pub(crate) fn push_struct(&mut self, f: impl FnOnce(&mut Self)) {
        self.align(8);
        f(self);
    }

    pub(crate) fn push_variant(&mut self, sig: &str, f: impl FnOnce(&mut Self)) {
        self.push_sig(sig);
        f(self);
    }

    pub(crate) fn push_dict_sv(&mut self, entries: &[DictEntry<'_>]) {
        self.push_array(8, |enc| {
            for &(key, sig, writer) in entries {
                enc.push_struct(|e| {
                    e.push_str(key);
                    e.push_variant(sig, |v| writer(v));
                });
            }
        });
    }
}

/// D-Bus wire decoder supporting both little-endian and big-endian messages.
pub(crate) struct Decoder<'a> {
    buf: &'a [u8],
    pos: usize,
    le: bool,
}

#[allow(
    dead_code,
    reason = "wire helpers shared between hotkey and tray backends"
)]
impl<'a> Decoder<'a> {
    pub(crate) fn new(buf: &'a [u8], endian: u8) -> Self {
        Self {
            buf,
            pos: 0,
            le: endian != b'B',
        }
    }

    fn align(&mut self, boundary: usize) -> io::Result<()> {
        let rem = self.pos % boundary;
        if rem != 0 {
            let next = self.pos + (boundary - rem);
            if next > self.buf.len() {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "align past eof",
                ));
            }
            self.pos = next;
        }
        Ok(())
    }

    pub(crate) fn read_u8(&mut self) -> io::Result<u8> {
        let &b = self
            .buf
            .get(self.pos)
            .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "eof u8"))?;
        self.pos += 1;
        Ok(b)
    }

    pub(crate) fn read_u16(&mut self) -> io::Result<u16> {
        self.align(2)?;
        let slice = self
            .buf
            .get(self.pos..self.pos + 2)
            .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "eof u16"))?;
        self.pos += 2;
        let arr = [slice[0], slice[1]];
        Ok(if self.le {
            u16::from_le_bytes(arr)
        } else {
            u16::from_be_bytes(arr)
        })
    }

    pub(crate) fn read_u32(&mut self) -> io::Result<u32> {
        self.align(4)?;
        let slice = self
            .buf
            .get(self.pos..self.pos + 4)
            .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "eof u32"))?;
        self.pos += 4;
        let arr = [slice[0], slice[1], slice[2], slice[3]];
        Ok(if self.le {
            u32::from_le_bytes(arr)
        } else {
            u32::from_be_bytes(arr)
        })
    }

    pub(crate) fn read_i32(&mut self) -> io::Result<i32> {
        Ok(self.read_u32()? as i32)
    }

    pub(crate) fn read_u64(&mut self) -> io::Result<u64> {
        self.align(8)?;
        let slice = self
            .buf
            .get(self.pos..self.pos + 8)
            .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "eof u64"))?;
        self.pos += 8;
        let mut arr = [0u8; 8];
        arr.copy_from_slice(slice);
        Ok(if self.le {
            u64::from_le_bytes(arr)
        } else {
            u64::from_be_bytes(arr)
        })
    }

    pub(crate) fn read_str(&mut self) -> io::Result<String> {
        let len = self.read_u32()? as usize;
        let end = self
            .pos
            .checked_add(len)
            .and_then(|n| n.checked_add(1))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "string length overflow"))?;
        if end > self.buf.len() {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "eof string"));
        }
        let s = std::str::from_utf8(&self.buf[self.pos..self.pos + len])
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?
            .to_owned();
        self.pos = end;
        Ok(s)
    }

    pub(crate) fn read_sig(&mut self) -> io::Result<String> {
        let len = usize::from(self.read_u8()?);
        let end = self.pos + len + 1;
        if end > self.buf.len() {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "eof sig"));
        }
        let s = std::str::from_utf8(&self.buf[self.pos..self.pos + len])
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?
            .to_owned();
        self.pos = end;
        Ok(s)
    }

    pub(crate) fn read_dict_sv(&mut self) -> io::Result<HashMap<String, Value>> {
        let byte_len = self.read_u32()? as usize;
        self.align(8)?;
        let end = self.pos + byte_len;
        if end > self.buf.len() {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "eof dict"));
        }
        let mut map = HashMap::new();
        while self.pos < end {
            self.align(8)?;
            let key = self.read_str()?;
            let val = self.read_variant()?;
            map.insert(key, val);
        }
        Ok(map)
    }

    pub(crate) fn read_variant(&mut self) -> io::Result<Value> {
        let sig = self.read_sig()?;
        self.read_value(&sig)
    }

    pub(crate) fn read_value(&mut self, sig: &str) -> io::Result<Value> {
        let bytes = sig.as_bytes();
        let Some(&first) = bytes.first() else {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "empty sig"));
        };
        match first {
            b'y' => Ok(Value::U8(self.read_u8()?)),
            b'b' => Ok(Value::Bool(self.read_u32()? != 0)),
            b'n' | b'q' => Ok(Value::U32(u32::from(self.read_u16()?))),
            b'i' => Ok(Value::I32(self.read_i32()?)),
            b'u' | b'h' => Ok(Value::U32(self.read_u32()?)),
            b'x' | b't' | b'd' => Ok(Value::U64(self.read_u64()?)),
            b's' => Ok(Value::Str(self.read_str()?)),
            b'o' => Ok(Value::ObjectPath(self.read_str()?)),
            b'g' => Ok(Value::Signature(self.read_sig()?)),
            b'v' => self.read_variant(),
            b'a' => self.read_array(&sig[1..]),
            b'(' => {
                self.align(8)?;
                let inner = &sig[1..sig.len().saturating_sub(1)];
                let mut fields = Vec::new();
                for part in split_sig_types(inner) {
                    fields.push(self.read_value(part)?);
                }
                Ok(Value::Struct(fields))
            }
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unsupported dbus type {sig:?}"),
            )),
        }
    }

    fn read_array(&mut self, elem_sig: &str) -> io::Result<Value> {
        if elem_sig == "y" {
            let len = self.read_u32()? as usize;
            let end = self.pos + len;
            if end > self.buf.len() {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "eof bytes"));
            }
            let out = self.buf[self.pos..end].to_vec();
            self.pos = end;
            return Ok(Value::Bytes(out));
        }
        if elem_sig == "{sv}" {
            return Ok(Value::Dict(self.read_dict_sv()?));
        }
        let byte_len = self.read_u32()? as usize;
        self.align(sig_alignment(elem_sig))?;
        let end = self.pos + byte_len;
        if end > self.buf.len() {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "eof array"));
        }
        if let Some(rest) = elem_sig.strip_prefix('{') {
            let inner = rest.strip_suffix('}').unwrap_or(rest);
            let parts = split_sig_types(inner);
            let mut items = Vec::new();
            while self.pos < end {
                self.align(8)?;
                let mut entry = Vec::new();
                for p in &parts {
                    entry.push(self.read_value(p)?);
                }
                items.push(Value::Struct(entry));
            }
            return Ok(Value::Array(items));
        }
        let mut items = Vec::new();
        while self.pos < end {
            items.push(self.read_value(elem_sig)?);
        }
        Ok(Value::Array(items))
    }
}

fn sig_alignment(sig: &str) -> usize {
    match sig.as_bytes().first().copied() {
        Some(b'y' | b'g') => 1,
        Some(b'n' | b'q') => 2,
        Some(b'b' | b'i' | b'u' | b'h' | b's' | b'o' | b'a') => 4,
        Some(b'x' | b't' | b'd' | b'(' | b'{') => 8,
        _ => 1,
    }
}

fn split_sig_types(sig: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = sig.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let start = i;
        while i < bytes.len() && bytes[i] == b'a' {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        match bytes[i] {
            b'(' | b'{' => {
                let open = bytes[i];
                let close = if open == b'(' { b')' } else { b'}' };
                let mut depth = 1usize;
                i += 1;
                while i < bytes.len() && depth > 0 {
                    if bytes[i] == open {
                        depth += 1;
                    } else if bytes[i] == close {
                        depth -= 1;
                    }
                    i += 1;
                }
            }
            _ => i += 1,
        }
        out.push(&sig[start..i]);
    }
    out
}

fn build_wire_message(
    msg_type: u8,
    serial: u32,
    headers: &[(u8, &str, HeaderVal<'_>)],
    body: &[u8],
) -> Vec<u8> {
    let mut enc = Encoder::new();
    enc.push_u8(b'l');
    enc.push_u8(msg_type);
    enc.push_u8(0); // flags
    enc.push_u8(1); // protocol version
    enc.push_u32(u32::try_from(body.len()).unwrap_or(u32::MAX));
    enc.push_u32(serial);
    enc.push_array(8, |a| {
        for (code, sig, val) in headers {
            a.push_struct(|s| {
                s.push_u8(*code);
                s.push_variant(sig, |v| match val {
                    HeaderVal::Str(text) => v.push_str(text),
                    HeaderVal::Sig(text) => v.push_sig(text),
                    HeaderVal::U32(n) => v.push_u32(*n),
                });
            });
        }
    });
    enc.align(8);
    let mut out = enc.into_bytes();
    out.extend_from_slice(body);
    out
}

enum HeaderVal<'a> {
    Str(&'a str),
    Sig(&'a str),
    U32(u32),
}

async fn read_wire_message(reader: &mut BufReader<OwnedReadHalf>) -> io::Result<Message> {
    let mut fixed = [0u8; 16];
    reader.read_exact(&mut fixed).await?;
    let endian = fixed[0];
    let msg_type = fixed[1];
    let le = endian != b'B';
    let read_u32_at = |off: usize| -> u32 {
        let arr = [fixed[off], fixed[off + 1], fixed[off + 2], fixed[off + 3]];
        if le {
            u32::from_le_bytes(arr)
        } else {
            u32::from_be_bytes(arr)
        }
    };
    let body_len = read_u32_at(4) as usize;
    let serial = read_u32_at(8);
    let fields_len = read_u32_at(12) as usize;
    let padded_fields = (fields_len + 7) & !7;
    let mut fields_buf = vec![0u8; padded_fields];
    reader.read_exact(&mut fields_buf).await?;
    let mut body = vec![0u8; body_len];
    reader.read_exact(&mut body).await?;

    let mut msg = Message {
        endian,
        msg_type,
        serial,
        reply_serial: None,
        path: None,
        interface: None,
        member: None,
        error_name: None,
        destination: None,
        sender: None,
        signature: String::new(),
        body,
    };
    let mut dec = Decoder::new(&fields_buf[..fields_len], endian);
    while dec.pos < fields_len {
        dec.align(8)?;
        let code = dec.read_u8()?;
        let val = dec.read_variant()?;
        match (code, val) {
            (HDR_PATH, Value::ObjectPath(s)) => msg.path = Some(s),
            (HDR_INTERFACE, Value::Str(s)) => msg.interface = Some(s),
            (HDR_MEMBER, Value::Str(s)) => msg.member = Some(s),
            (HDR_ERROR_NAME, Value::Str(s)) => msg.error_name = Some(s),
            (HDR_REPLY_SERIAL, Value::U32(n)) => msg.reply_serial = Some(n),
            (HDR_DESTINATION, Value::Str(s)) => msg.destination = Some(s),
            (HDR_SENDER, Value::Str(s)) => msg.sender = Some(s),
            (HDR_SIGNATURE, Value::Signature(s)) => msg.signature = s,
            _ => {}
        }
    }
    Ok(msg)
}

fn unescape_dbus_addr(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

async fn connect_session_socket() -> io::Result<UnixStream> {
    let addr = std::env::var("DBUS_SESSION_BUS_ADDRESS").or_else(|_| {
        std::env::var("XDG_RUNTIME_DIR")
            .map(|dir| format!("unix:path={dir}/bus"))
            .map_err(|_| io::Error::new(io::ErrorKind::NotFound, "no session bus address"))
    })?;
    for entry in addr.split(';') {
        let Some(rest) = entry.strip_prefix("unix:") else {
            continue;
        };
        for pair in rest.split(',') {
            if let Some(path) = pair.strip_prefix("path=") {
                let decoded = unescape_dbus_addr(path);
                if let Ok(stream) = UnixStream::connect(&decoded).await {
                    return Ok(stream);
                }
            } else if let Some(abs) = pair.strip_prefix("abstract=") {
                let decoded = unescape_dbus_addr(abs);
                if let Ok(sock_addr) = SocketAddr::from_abstract_name(decoded.as_bytes()) {
                    if let Ok(std_stream) = std::os::unix::net::UnixStream::connect_addr(&sock_addr)
                    {
                        std_stream.set_nonblocking(true)?;
                        return UnixStream::from_std(std_stream);
                    }
                }
            }
        }
    }
    Err(io::Error::new(
        io::ErrorKind::ConnectionRefused,
        "failed to connect to D-Bus session socket",
    ))
}

async fn sasl_authenticate(
    reader: &mut BufReader<OwnedReadHalf>,
    writer: &mut OwnedWriteHalf,
) -> io::Result<()> {
    // SAFETY: `geteuid` is always safe and returns the caller's effective UID.
    let uid = unsafe { libc::geteuid() };
    let uid_str = uid.to_string();
    let mut uid_hex = String::with_capacity(uid_str.len() * 2);
    for b in uid_str.as_bytes() {
        uid_hex.push_str(&format!("{b:02x}"));
    }
    let auth = format!("\0AUTH EXTERNAL {uid_hex}\r\n");
    writer.write_all(auth.as_bytes()).await?;
    writer.flush().await?;
    let mut line = String::new();
    reader.read_line(&mut line).await?;
    if !line.starts_with("OK ") {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("D-Bus SASL EXTERNAL failed: {}", line.trim()),
        ));
    }
    writer.write_all(b"BEGIN\r\n").await?;
    writer.flush().await?;
    Ok(())
}

type PendingMap = Arc<Mutex<HashMap<u32, oneshot::Sender<Message>>>>;
type SignalList = Arc<Mutex<Vec<mpsc::UnboundedSender<Message>>>>;
type CallHandler = Arc<Mutex<Option<mpsc::UnboundedSender<Message>>>>;

/// Async D-Bus session bus connection.
#[derive(Clone)]
pub(crate) struct SessionBus {
    writer: Arc<tokio::sync::Mutex<OwnedWriteHalf>>,
    next_serial: Arc<AtomicU32>,
    pending: PendingMap,
    signals: SignalList,
    call_handler: CallHandler,
    unique_name: String,
    reader_task: Arc<tokio::task::JoinHandle<()>>,
}

#[allow(
    dead_code,
    reason = "methods shared between system-tray and global-hotkey"
)]
impl SessionBus {
    pub(crate) async fn connect(
        incoming_calls: Option<mpsc::UnboundedSender<Message>>,
    ) -> io::Result<Self> {
        let stream = connect_session_socket().await?;
        let (read_half, mut write_half) = stream.into_split();
        let mut reader = BufReader::new(read_half);
        sasl_authenticate(&mut reader, &mut write_half).await?;

        let writer = Arc::new(tokio::sync::Mutex::new(write_half));
        let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));
        let signals: SignalList = Arc::new(Mutex::new(Vec::new()));
        let call_handler: CallHandler = Arc::new(Mutex::new(incoming_calls));

        let r_pending = Arc::clone(&pending);
        let r_signals = Arc::clone(&signals);
        let r_calls = Arc::clone(&call_handler);
        let reader_task = tokio::spawn(async move {
            while let Ok(msg) = read_wire_message(&mut reader).await {
                match msg.msg_type {
                    MSG_METHOD_RETURN | MSG_ERROR => {
                        if let Some(reply_serial) = msg.reply_serial {
                            let tx = r_pending
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .remove(&reply_serial);
                            if let Some(tx) = tx {
                                let _ = tx.send(msg);
                            }
                        }
                    }
                    MSG_SIGNAL => {
                        let mut subs = r_signals
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        subs.retain(|tx| tx.send(msg.clone()).is_ok());
                    }
                    MSG_METHOD_CALL => {
                        let tx = r_calls
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .clone();
                        if let Some(tx) = tx {
                            let _ = tx.send(msg);
                        }
                    }
                    _ => {}
                }
            }
        });

        let mut bus = Self {
            writer,
            next_serial: Arc::new(AtomicU32::new(1)),
            pending,
            signals,
            call_handler,
            unique_name: String::new(),
            reader_task: Arc::new(reader_task),
        };
        let hello = bus
            .call(
                "org.freedesktop.DBus",
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                "Hello",
                "",
                &[],
            )
            .await?;
        let mut dec = Decoder::new(&hello.body, hello.endian);
        bus.unique_name = dec.read_str()?;
        Ok(bus)
    }

    pub(crate) fn unique_name(&self) -> &str {
        &self.unique_name
    }

    pub(crate) fn subscribe_signals(&self) -> mpsc::UnboundedReceiver<Message> {
        let (tx, rx) = mpsc::unbounded_channel();
        self.signals
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(tx);
        rx
    }

    pub(crate) async fn add_match(&self, rule: &str) -> io::Result<()> {
        let mut enc = Encoder::new();
        enc.push_str(rule);
        let _ = self
            .call(
                "org.freedesktop.DBus",
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                "AddMatch",
                "s",
                &enc.into_bytes(),
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn call(
        &self,
        destination: &str,
        path: &str,
        interface: &str,
        member: &str,
        signature: &str,
        body: &[u8],
    ) -> io::Result<Message> {
        let serial = self.next_serial.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(serial, tx);
        let mut headers = vec![
            (HDR_PATH, "o", HeaderVal::Str(path)),
            (HDR_INTERFACE, "s", HeaderVal::Str(interface)),
            (HDR_MEMBER, "s", HeaderVal::Str(member)),
            (HDR_DESTINATION, "s", HeaderVal::Str(destination)),
        ];
        if !signature.is_empty() {
            headers.push((HDR_SIGNATURE, "g", HeaderVal::Sig(signature)));
        }
        let wire = build_wire_message(MSG_METHOD_CALL, serial, &headers, body);
        {
            let mut w = self.writer.lock().await;
            w.write_all(&wire).await?;
            w.flush().await?;
        }
        let reply = rx
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "D-Bus connection closed"))?;
        if reply.msg_type == MSG_ERROR {
            return Err(io::Error::other(
                reply
                    .error_name
                    .unwrap_or_else(|| "org.freedesktop.DBus.Error.Failed".to_owned()),
            ));
        }
        Ok(reply)
    }

    pub(crate) async fn send_reply(
        &self,
        call: &Message,
        signature: &str,
        body: &[u8],
    ) -> io::Result<()> {
        let serial = self.next_serial.fetch_add(1, Ordering::Relaxed);
        let mut headers = vec![(HDR_REPLY_SERIAL, "u", HeaderVal::U32(call.serial))];
        if let Some(sender) = &call.sender {
            headers.push((HDR_DESTINATION, "s", HeaderVal::Str(sender)));
        }
        if !signature.is_empty() {
            headers.push((HDR_SIGNATURE, "g", HeaderVal::Sig(signature)));
        }
        let wire = build_wire_message(MSG_METHOD_RETURN, serial, &headers, body);
        let mut w = self.writer.lock().await;
        w.write_all(&wire).await?;
        w.flush().await
    }

    pub(crate) async fn send_error(
        &self,
        call: &Message,
        error_name: &str,
        message: &str,
    ) -> io::Result<()> {
        let serial = self.next_serial.fetch_add(1, Ordering::Relaxed);
        let mut body_enc = Encoder::new();
        body_enc.push_str(message);
        let body = body_enc.into_bytes();
        let mut headers = vec![
            (HDR_ERROR_NAME, "s", HeaderVal::Str(error_name)),
            (HDR_REPLY_SERIAL, "u", HeaderVal::U32(call.serial)),
            (HDR_SIGNATURE, "g", HeaderVal::Sig("s")),
        ];
        if let Some(sender) = &call.sender {
            headers.push((HDR_DESTINATION, "s", HeaderVal::Str(sender)));
        }
        let wire = build_wire_message(MSG_ERROR, serial, &headers, &body);
        let mut w = self.writer.lock().await;
        w.write_all(&wire).await?;
        w.flush().await
    }

    pub(crate) async fn emit_signal(
        &self,
        path: &str,
        interface: &str,
        member: &str,
        signature: &str,
        body: &[u8],
    ) -> io::Result<()> {
        let serial = self.next_serial.fetch_add(1, Ordering::Relaxed);
        let mut headers = vec![
            (HDR_PATH, "o", HeaderVal::Str(path)),
            (HDR_INTERFACE, "s", HeaderVal::Str(interface)),
            (HDR_MEMBER, "s", HeaderVal::Str(member)),
        ];
        if !signature.is_empty() {
            headers.push((HDR_SIGNATURE, "g", HeaderVal::Sig(signature)));
        }
        let wire = build_wire_message(MSG_SIGNAL, serial, &headers, body);
        let mut w = self.writer.lock().await;
        w.write_all(&wire).await?;
        w.flush().await
    }

    pub(crate) fn close(&self) {
        self.reader_task.abort();
        *self
            .call_handler
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }
}

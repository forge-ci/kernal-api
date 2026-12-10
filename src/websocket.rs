//! Shared self-contained RFC 6455 WebSocket frame codec for both server and client.

use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadHalf, WriteHalf};
use tokio::sync::Mutex;

const WS_GUID: &[u8] = b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

pub(crate) trait SocketIo: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> SocketIo for T {}

/// Per-connection WebSocket acceptance limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WebSocketLimits {
    /// Maximum decoded message payload bytes.
    pub max_message_bytes: usize,
    /// Maximum single-frame payload bytes.
    pub max_frame_bytes: usize,
}

impl Default for WebSocketLimits {
    fn default() -> Self {
        Self {
            max_message_bytes: 64 * 1024,
            max_frame_bytes: 64 * 1024,
        }
    }
}

impl WebSocketLimits {
    pub(crate) fn validate(self) -> io::Result<()> {
        if !(1..=64 * 1024 * 1024).contains(&self.max_message_bytes)
            || !(1..=self.max_message_bytes).contains(&self.max_frame_bytes)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid WebSocket message/frame limits",
            ));
        }
        Ok(())
    }
}

/// Facade-owned WebSocket message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    Text(String),
    Binary(Vec<u8>),
    Ping(Vec<u8>),
    Pong(Vec<u8>),
    Close,
}

/// An upgraded WebSocket connection with bounded facade messages.
pub struct WebSocket {
    reader: ReadHalf<Box<dyn SocketIo>>,
    writer: Arc<Mutex<WriteHalf<Box<dyn SocketIo>>>>,
    limits: WebSocketLimits,
    is_client: bool,
    closed: bool,
}

/// Write half of an upgraded connection. It retains the connection's bounded
/// outbound-message policy after [`WebSocket::split`].
pub struct WebSocketSender {
    writer: Arc<Mutex<WriteHalf<Box<dyn SocketIo>>>>,
    limits: WebSocketLimits,
    is_client: bool,
}

/// Read half of an upgraded connection, returned by [`WebSocket::split`].
pub struct WebSocketReceiver {
    reader: ReadHalf<Box<dyn SocketIo>>,
    writer: Arc<Mutex<WriteHalf<Box<dyn SocketIo>>>>,
    limits: WebSocketLimits,
    is_client: bool,
    closed: bool,
}

impl WebSocket {
    #[cfg(feature = "websocket")]
    pub(crate) fn server(io: Box<dyn SocketIo>, limits: WebSocketLimits) -> Self {
        Self::from_io(io, limits, false)
    }

    #[cfg(feature = "websocket-client")]
    pub(crate) fn client(io: Box<dyn SocketIo>, limits: WebSocketLimits) -> Self {
        Self::from_io(io, limits, true)
    }

    fn from_io(io: Box<dyn SocketIo>, limits: WebSocketLimits, is_client: bool) -> Self {
        let (reader, writer) = tokio::io::split(io);
        Self {
            reader,
            writer: Arc::new(Mutex::new(writer)),
            limits,
            is_client,
            closed: false,
        }
    }

    /// Receive one message. `Ok(None)` means the peer closed cleanly.
    pub async fn receive(&mut self) -> io::Result<Option<Message>> {
        receive_message(
            &mut self.reader,
            &self.writer,
            self.limits,
            &mut self.closed,
            self.is_client,
        )
        .await
    }

    /// Send one message, flushing it to the connection.
    pub async fn send(&mut self, message: Message) -> io::Result<()> {
        validate_outgoing(self.limits, &message)?;
        let mut writer = self.writer.lock().await;
        write_message(&mut *writer, &message, self.is_client).await
    }

    /// Split this connection into independently owned read and write halves.
    /// Both halves are cancelled when their owning tasks are dropped.
    pub fn split(self) -> (WebSocketSender, WebSocketReceiver) {
        (
            WebSocketSender {
                writer: Arc::clone(&self.writer),
                limits: self.limits,
                is_client: self.is_client,
            },
            WebSocketReceiver {
                reader: self.reader,
                writer: self.writer,
                limits: self.limits,
                is_client: self.is_client,
                closed: self.closed,
            },
        )
    }
}

impl WebSocketSender {
    /// Send one bounded message and flush it to the peer.
    pub async fn send(&mut self, message: Message) -> io::Result<()> {
        validate_outgoing(self.limits, &message)?;
        let mut writer = self.writer.lock().await;
        write_message(&mut *writer, &message, self.is_client).await
    }
}

impl WebSocketReceiver {
    /// Receive one message. `Ok(None)` means the peer closed cleanly.
    pub async fn receive(&mut self) -> io::Result<Option<Message>> {
        receive_message(
            &mut self.reader,
            &self.writer,
            self.limits,
            &mut self.closed,
            self.is_client,
        )
        .await
    }
}

fn validate_outgoing(limits: WebSocketLimits, message: &Message) -> io::Result<()> {
    let bytes = match message {
        Message::Text(text) => text.len(),
        Message::Binary(data) | Message::Ping(data) | Message::Pong(data) => data.len(),
        Message::Close => 0,
    };
    if bytes > limits.max_message_bytes
        || bytes > limits.max_frame_bytes
        || (matches!(message, Message::Ping(_) | Message::Pong(_)) && bytes > 125)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "WebSocket outgoing message exceeds configured limits",
        ));
    }
    Ok(())
}

async fn read_frame<R: AsyncRead + Unpin>(
    reader: &mut R,
    max_frame_bytes: usize,
    require_masked: bool,
) -> io::Result<Option<(bool, u8, Vec<u8>)>> {
    let mut header = [0u8; 2];
    match reader.read_exact(&mut header).await {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(error),
    }
    let fin = header[0] & 0x80 != 0;
    if header[0] & 0x70 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsupported WebSocket reserved bits",
        ));
    }
    let opcode = header[0] & 0x0f;
    let masked = header[1] & 0x80 != 0;
    if require_masked && !masked {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "client WebSocket frame must be masked",
        ));
    }
    if !require_masked && masked {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "server WebSocket frame must not be masked",
        ));
    }
    let payload_len = read_payload_len(reader, header[1] & 0x7f).await?;
    if opcode >= 0x8 && (!fin || payload_len > 125) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid WebSocket control frame",
        ));
    }
    if payload_len > max_frame_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "WebSocket frame exceeds configured limit",
        ));
    }
    let mask = if masked {
        let mut key = [0u8; 4];
        reader.read_exact(&mut key).await?;
        Some(key)
    } else {
        None
    };
    let mut payload = vec![0u8; payload_len];
    reader.read_exact(&mut payload).await?;
    if let Some(key) = mask {
        for (index, byte) in payload.iter_mut().enumerate() {
            *byte ^= key[index & 3];
        }
    }
    Ok(Some((fin, opcode, payload)))
}

async fn read_payload_len<R: AsyncRead + Unpin>(reader: &mut R, len_code: u8) -> io::Result<usize> {
    match len_code {
        0..=125 => Ok(usize::from(len_code)),
        126 => {
            let mut ext = [0u8; 2];
            reader.read_exact(&mut ext).await?;
            Ok(usize::from(u16::from_be_bytes(ext)))
        }
        127 => {
            let mut ext = [0u8; 8];
            reader.read_exact(&mut ext).await?;
            let raw = u64::from_be_bytes(ext);
            if raw >> 63 != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid 64-bit WebSocket payload length",
                ));
            }
            usize::try_from(raw)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "frame too large"))
        }
        _ => unreachable!("7-bit length code"),
    }
}

async fn receive_message<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    reader: &mut R,
    writer: &Mutex<W>,
    limits: WebSocketLimits,
    closed: &mut bool,
    is_client: bool,
) -> io::Result<Option<Message>> {
    if *closed {
        return Ok(None);
    }
    let require_masked = !is_client;
    let mut pending_opcode: Option<u8> = None;
    let mut buffer = Vec::new();
    loop {
        let Some((fin, opcode, payload)) =
            read_frame(reader, limits.max_frame_bytes, require_masked).await?
        else {
            *closed = true;
            return Ok(None);
        };
        match opcode {
            0x8 => {
                *closed = true;
                let mut guard = writer.lock().await;
                let _ = write_message(&mut *guard, &Message::Close, is_client).await;
                return Ok(Some(Message::Close));
            }
            0x9 => {
                let pong = Message::Pong(payload.clone());
                let mut guard = writer.lock().await;
                let _ = write_message(&mut *guard, &pong, is_client).await;
                return Ok(Some(Message::Ping(payload)));
            }
            0xA => return Ok(Some(Message::Pong(payload))),
            0x1 | 0x2 => {
                if pending_opcode.is_some() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "unexpected WebSocket data frame during fragmented message",
                    ));
                }
                if fin {
                    return decode_data_message(opcode, payload);
                }
                pending_opcode = Some(opcode);
                buffer = payload;
            }
            0x0 => {
                let Some(start_opcode) = pending_opcode else {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "unexpected WebSocket continuation frame",
                    ));
                };
                if buffer.len().saturating_add(payload.len()) > limits.max_message_bytes {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "WebSocket fragmented message exceeds configured limit",
                    ));
                }
                buffer.extend_from_slice(&payload);
                if fin {
                    let complete = std::mem::take(&mut buffer);
                    return decode_data_message(start_opcode, complete);
                }
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unknown WebSocket opcode",
                ));
            }
        }
    }
}

#[cfg(test)]
pub(crate) async fn receive_message_raw<R: AsyncRead + Unpin>(
    reader: &mut R,
    limits: WebSocketLimits,
    closed: &mut bool,
    require_masked: bool,
) -> io::Result<Option<Message>> {
    if *closed {
        return Ok(None);
    }
    let Some((fin, opcode, payload)) =
        read_frame(reader, limits.max_frame_bytes, require_masked).await?
    else {
        *closed = true;
        return Ok(None);
    };
    if !fin {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected fragmented frame in raw test helper",
        ));
    }
    match opcode {
        0x8 => {
            *closed = true;
            Ok(Some(Message::Close))
        }
        0x9 => Ok(Some(Message::Ping(payload))),
        0xA => Ok(Some(Message::Pong(payload))),
        0x1 | 0x2 => decode_data_message(opcode, payload),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unknown WebSocket opcode",
        )),
    }
}

fn decode_data_message(opcode: u8, payload: Vec<u8>) -> io::Result<Option<Message>> {
    if opcode == 0x1 {
        let text = String::from_utf8(payload).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid UTF-8 in WebSocket text",
            )
        })?;
        Ok(Some(Message::Text(text)))
    } else {
        Ok(Some(Message::Binary(payload)))
    }
}

fn next_mask_key() -> [u8; 4] {
    static COUNTER: AtomicU64 = AtomicU64::new(0x9E37_79B9_7F4A_7C15);
    let mut x = COUNTER.fetch_add(0x9E37_79B9_7F4A_7C15, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    x ^= nanos;
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^= x >> 31;
    let bytes = x.to_be_bytes();
    [bytes[0], bytes[1], bytes[2], bytes[3]]
}

#[cfg(feature = "websocket-client")]
pub(crate) fn generate_client_key() -> String {
    let mut nonce = [0u8; 16];
    for chunk in nonce.chunks_exact_mut(4) {
        chunk.copy_from_slice(&next_mask_key());
    }
    base64_encode(&nonce)
}

async fn write_message<W: AsyncWrite + Unpin>(
    writer: &mut W,
    message: &Message,
    mask_client: bool,
) -> io::Result<()> {
    let (opcode, payload): (u8, &[u8]) = match message {
        Message::Text(text) => (0x1, text.as_bytes()),
        Message::Binary(data) => (0x2, data),
        Message::Close => (0x8, &[]),
        Message::Ping(data) => (0x9, data),
        Message::Pong(data) => (0xA, data),
    };
    let mut header = Vec::with_capacity(14);
    header.push(0x80 | opcode);
    let mask_bit = if mask_client { 0x80 } else { 0x00 };
    let len = payload.len();
    if len <= 125 {
        #[allow(clippy::cast_possible_truncation, reason = "len <= 125")]
        header.push(mask_bit | (len as u8));
    } else if len <= usize::from(u16::MAX) {
        header.push(mask_bit | 126);
        #[allow(clippy::cast_possible_truncation, reason = "len <= u16::MAX")]
        header.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        header.push(mask_bit | 127);
        header.extend_from_slice(&(len as u64).to_be_bytes());
    }
    if mask_client {
        let mask_key = next_mask_key();
        header.extend_from_slice(&mask_key);
        writer.write_all(&header).await?;
        let masked: Vec<u8> = payload
            .iter()
            .enumerate()
            .map(|(i, b)| b ^ mask_key[i & 3])
            .collect();
        writer.write_all(&masked).await?;
    } else {
        writer.write_all(&header).await?;
        writer.write_all(payload).await?;
    }
    writer.flush().await
}

/// RFC 6455 §1.3 `Sec-WebSocket-Accept = Base64(SHA-1(key || GUID))`.
pub(crate) fn derive_accept_key(key: &[u8]) -> String {
    let mut input = Vec::with_capacity(key.len() + WS_GUID.len());
    input.extend_from_slice(key);
    input.extend_from_slice(WS_GUID);
    base64_encode(&sha1_digest(&input))
}

/// Minimal FIPS 180-4 SHA-1 used solely for the RFC 6455 WebSocket handshake.
fn sha1_digest(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [
        0x6745_2301,
        0xEFCD_AB89,
        0x98BA_DCFE,
        0x1032_5476,
        0xC3D2_E1F0,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity((data.len() + 9).div_ceil(64) * 64);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    let mut i = 0;
    while i < bytes.len() {
        let b0 = bytes[i];
        let b1 = if i + 1 < bytes.len() { bytes[i + 1] } else { 0 };
        let b2 = if i + 2 < bytes.len() { bytes[i + 2] } else { 0 };
        out.push(ALPHABET[usize::from(b0 >> 2)] as char);
        out.push(ALPHABET[usize::from(((b0 & 0x03) << 4) | (b1 >> 4))] as char);
        out.push(if i + 1 < bytes.len() {
            ALPHABET[usize::from(((b1 & 0x0f) << 2) | (b2 >> 6))] as char
        } else {
            '='
        });
        out.push(if i + 2 < bytes.len() {
            ALPHABET[usize::from(b2 & 0x3f)] as char
        } else {
            '='
        });
        i += 3;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_are_bounded_and_frame_cannot_exceed_message() {
        assert!(WebSocketLimits::default().validate().is_ok());
        assert!(WebSocketLimits {
            max_message_bytes: 0,
            max_frame_bytes: 1,
        }
        .validate()
        .is_err());
        assert!(WebSocketLimits {
            max_message_bytes: 10,
            max_frame_bytes: 11,
        }
        .validate()
        .is_err());
    }

    #[test]
    fn accept_key_matches_rfc6455_vector() {
        assert_eq!(
            derive_accept_key(b"dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }
}

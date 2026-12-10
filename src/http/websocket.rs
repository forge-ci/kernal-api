//! WebSocket client over the HTTP client's TCP and verified TLS connectors.

use super::{connector, timed_out, ConnectorOptions, Limits, Target};
use crate::websocket::{derive_accept_key, generate_client_key, SocketIo};
use hyper::header::{HeaderName, HeaderValue};
use hyper_util::rt::TokioIo;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::{future::poll_fn, io};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tower_service::Service;

pub use crate::websocket::{
    Message, WebSocket, WebSocketLimits, WebSocketReceiver, WebSocketSender,
};

/// Open a `ws://` or `wss://` connection with application headers and message limits.
///
/// The HTTP/1.1 handshake uses the HTTP client's default connect timeout.
/// TLS uses bundled rustls roots, or the platform trust store when `http-client`
/// is enabled. Redirects are not followed.
pub async fn connect(
    url: &str,
    headers: &[(&str, &str)],
    limits: WebSocketLimits,
) -> io::Result<WebSocket> {
    connect_with_root(url, headers, limits, None).await
}

pub(crate) async fn connect_with_root(
    url: &str,
    headers: &[(&str, &str)],
    limits: WebSocketLimits,
    extra_root: Option<&[u8]>,
) -> io::Result<WebSocket> {
    limits.validate()?;
    let http_limits = Limits::default();
    let uri = parse_ws_uri(url, &http_limits)?;
    let validated_headers = validate_client_headers(headers, &http_limits)?;
    let key = generate_client_key();
    let request_bytes = build_handshake_request(&uri, &validated_headers, &key);
    let expected_accept = derive_accept_key(key.as_bytes());

    tokio::time::timeout(http_limits.connect_timeout, async {
        let mut conn = connector(ConnectorOptions {
            test_root_pem: extra_root,
            http1_only: true,
            ..ConnectorOptions::default()
        })?;
        poll_fn(|cx| conn.poll_ready(cx)).await.map_err(transport)?;
        let stream = conn.call(uri).await.map_err(transport)?;
        let mut io = TokioIo::new(stream);
        io.write_all(&request_bytes).await.map_err(transport)?;
        io.flush().await.map_err(transport)?;
        let trailing =
            read_and_validate_handshake(&mut io, &expected_accept, http_limits.max_header_bytes)
                .await?;
        let socket_io: Box<dyn SocketIo> = if trailing.is_empty() {
            Box::new(io)
        } else {
            Box::new(PrefixedIo {
                prefix: trailing,
                offset: 0,
                inner: io,
            })
        };
        Ok(WebSocket::client(socket_io, limits))
    })
    .await
    .map_err(|_| timed_out("WebSocket handshake timed out"))?
}

fn parse_ws_uri(url: &str, http_limits: &Limits) -> io::Result<hyper::Uri> {
    if url.len() > http_limits.max_url_bytes || url.contains('#') {
        return Err(invalid(
            "WebSocket URL exceeds the URL limit or contains a fragment",
        ));
    }
    let Some((scheme, target)) = url.split_once("://") else {
        return Err(invalid("expected an absolute ws or wss URL"));
    };
    let http_scheme = match scheme.to_ascii_lowercase().as_str() {
        "ws" => "http",
        "wss" => "https",
        _ => return Err(invalid("expected a ws or wss URL")),
    };
    Target::parse(&format!("{http_scheme}://{target}"))
        .and_then(|target| target.request_uri())
        .map_err(|_| invalid("invalid WebSocket URL"))
}

fn validate_client_headers(
    headers: &[(&str, &str)],
    http_limits: &Limits,
) -> io::Result<Vec<(HeaderName, HeaderValue)>> {
    if headers.len() > http_limits.max_header_count {
        return Err(invalid("too many WebSocket request headers"));
    }
    let mut remaining = http_limits.max_header_bytes;
    let mut out = Vec::with_capacity(headers.len());
    for (name, value) in headers {
        remaining = remaining
            .checked_sub(name.len())
            .and_then(|rem| rem.checked_sub(value.len()))
            .ok_or_else(|| invalid("WebSocket request headers exceed the byte limit"))?;
        let name = HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| invalid("invalid WebSocket request header name"))?;
        if matches!(
            name.as_str(),
            "host"
                | "connection"
                | "upgrade"
                | "content-length"
                | "transfer-encoding"
                | "proxy-authorization"
                | "sec-websocket-key"
                | "sec-websocket-version"
                | "sec-websocket-extensions"
                | "sec-websocket-accept"
        ) {
            return Err(invalid(
                "WebSocket framing and proxy headers are transport-owned",
            ));
        }
        let value = HeaderValue::from_str(value)
            .map_err(|_| invalid("invalid WebSocket request header value"))?;
        out.push((name, value));
    }
    Ok(out)
}

fn build_handshake_request(
    uri: &hyper::Uri,
    headers: &[(HeaderName, HeaderValue)],
    key: &str,
) -> Vec<u8> {
    let target = uri.path_and_query().map_or("/", |pq| pq.as_str());
    let host = uri.authority().map_or("", |auth| auth.as_str());
    let mut req = format!(
        "GET {target} HTTP/1.1\r\n\
         Host: {host}\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Key: {key}\r\n\
         Sec-WebSocket-Version: 13\r\n"
    );
    for (name, value) in headers {
        req.push_str(name.as_str());
        req.push_str(": ");
        req.push_str(value.to_str().unwrap_or_default());
        req.push_str("\r\n");
    }
    req.push_str("\r\n");
    req.into_bytes()
}

async fn read_and_validate_handshake<R: AsyncRead + Unpin>(
    reader: &mut R,
    expected_accept: &str,
    max_header_bytes: usize,
) -> io::Result<Vec<u8>> {
    let mut buf = Vec::with_capacity(512);
    let mut chunk = [0u8; 512];
    let header_end = loop {
        if let Some(pos) = find_header_end(&buf) {
            break pos;
        }
        if buf.len() >= max_header_bytes {
            return Err(transport("WebSocket handshake response headers too large"));
        }
        let n = reader.read(&mut chunk).await.map_err(transport)?;
        if n == 0 {
            return Err(transport("WebSocket handshake closed before response"));
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = std::str::from_utf8(&buf[..header_end])
        .map_err(|_| transport("non-UTF-8 WebSocket handshake response"))?;
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .ok_or_else(|| transport("empty WebSocket handshake response"))?;
    if !status.starts_with("HTTP/1.1 101") {
        return Err(transport(format!(
            "WebSocket upgrade rejected with status line: {status}"
        )));
    }
    let mut has_upgrade = false;
    let mut has_connection = false;
    let mut accept_ok = false;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if name.eq_ignore_ascii_case("upgrade") && value.eq_ignore_ascii_case("websocket") {
            has_upgrade = true;
        } else if name.eq_ignore_ascii_case("connection")
            && value
                .split(',')
                .any(|tok| tok.trim().eq_ignore_ascii_case("upgrade"))
        {
            has_connection = true;
        } else if name.eq_ignore_ascii_case("sec-websocket-accept") && value == expected_accept {
            accept_ok = true;
        }
    }
    if !has_upgrade || !has_connection || !accept_ok {
        return Err(transport("invalid WebSocket 101 upgrade response headers"));
    }
    Ok(buf[header_end + 4..].to_vec())
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|window| window == b"\r\n\r\n")
}

struct PrefixedIo<T> {
    prefix: Vec<u8>,
    offset: usize,
    inner: T,
}

impl<T: AsyncRead + Unpin> AsyncRead for PrefixedIo<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.offset < self.prefix.len() {
            let remaining = &self.prefix[self.offset..];
            let to_copy = remaining.len().min(buf.remaining());
            buf.put_slice(&remaining[..to_copy]);
            self.offset += to_copy;
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for PrefixedIo<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn transport(source: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
    io::Error::other(source)
}

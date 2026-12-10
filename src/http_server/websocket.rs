//! Owned RFC 6455 upgrade and message transport for [`super::Server`].
//!
//! Route, origin, authentication and application protocol policy remain with
//! callers. This module owns only HTTP upgrade validation and delegates
//! framing to [`crate::websocket`].

use super::{Request, Response};
use crate::websocket::{derive_accept_key, SocketIo, WebSocket, WebSocketLimits};
use hyper::header;
use hyper_util::rt::TokioIo;
use std::{future::Future, io};

/// A validated, one-shot WebSocket upgrade.
pub struct Upgrade {
    upgrade: hyper::upgrade::OnUpgrade,
    accept: String,
}

impl Upgrade {
    pub(super) fn from_request(request: Request) -> io::Result<Self> {
        if !request.http_1_1
            || request.method != "GET"
            || !has_token(&request.headers, header::CONNECTION, "upgrade")
            || !has_token(&request.headers, header::UPGRADE, "websocket")
            || singleton(&request.headers, "sec-websocket-version") != Some(b"13".as_slice())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "request is not a WebSocket upgrade",
            ));
        }
        let key = singleton(&request.headers, "sec-websocket-key")
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing WebSocket key"))?;
        if !valid_key(key) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid WebSocket key",
            ));
        }
        let upgrade = request
            .upgrade
            .ok_or_else(|| io::Error::other("WebSocket upgrade unavailable"))?;
        Ok(Self {
            upgrade,
            accept: derive_accept_key(key),
        })
    }

    /// Return the switching-protocol response and run `callback` after upgrade.
    /// Callback errors are isolated to its connection and do not stop serving.
    pub fn on_upgrade<F, Fut>(self, limits: WebSocketLimits, callback: F) -> io::Result<Response>
    where
        F: FnOnce(WebSocket) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        limits.validate()?;
        let accept = self.accept;
        let task = Box::pin(async move {
            if let Ok(upgraded) = self.upgrade.await {
                let io: Box<dyn SocketIo> = Box::new(TokioIo::new(upgraded));
                let socket = WebSocket::server(io, limits);
                callback(socket).await;
            }
        });
        Ok(Response::websocket_upgrade(&accept, task))
    }
}

fn has_token(headers: &hyper::HeaderMap, name: hyper::header::HeaderName, token: &str) -> bool {
    headers.get_all(name).iter().any(|value| {
        std::str::from_utf8(value.as_bytes()).is_ok_and(|value| {
            value
                .split(',')
                .any(|candidate| candidate.trim().eq_ignore_ascii_case(token))
        })
    })
}

fn singleton<'a>(headers: &'a hyper::HeaderMap, name: &str) -> Option<&'a [u8]> {
    let values = headers.get_all(name);
    let mut values = values.iter();
    let value = values.next()?;
    if values.next().is_some() {
        None
    } else {
        Some(value.as_bytes())
    }
}

/// RFC 6455's nonce is exactly sixteen bytes encoded as standard Base64.
fn valid_key(key: &[u8]) -> bool {
    key.len() == 24
        && key.ends_with(b"==")
        && key[..22]
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::websocket::Message;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn client_handshake(stream: &mut tokio::net::TcpStream) -> Vec<u8> {
        stream
            .write_all(
                b"GET /ws HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n",
            )
            .await
            .unwrap();
        let mut buf = Vec::new();
        let mut byte = [0u8; 1];
        while !buf.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).await.unwrap();
            buf.push(byte[0]);
        }
        buf
    }

    #[test]
    fn upgrade_rejects_non_websocket_before_claiming_transport() {
        let request = Request {
            method: "GET".into(),
            http_1_1: true,
            target: "/terminal/ws".into(),
            uri: "/terminal/ws".parse().unwrap(),
            headers: hyper::HeaderMap::new(),
            body: Vec::new(),
            streaming_body: None,
            upgrade: None,
        };
        assert!(Upgrade::from_request(request).is_err());
    }

    #[test]
    fn websocket_key_must_be_one_canonical_16_byte_nonce() {
        assert!(valid_key(b"dGhlIHNhbXBsZSBub25jZQ=="));
        assert!(!valid_key(b""));
        assert!(!valid_key(b"dGhlIHNhbXBsZSBub25jZQ="));
        assert!(!valid_key(b"!!!!!!!!!!!!!!!!!!!!!!=="));
    }

    #[tokio::test]
    async fn server_emits_a_real_switching_protocols_response() {
        let server = super::super::Server::bind(
            "127.0.0.1:0".parse().unwrap(),
            super::super::Limits::default(),
        )
        .await
        .unwrap();
        let address = server.local_addr().unwrap();
        let serving = tokio::spawn(server.serve(|request| async move {
            match request.into_websocket() {
                Ok(upgrade) => upgrade
                    .on_upgrade(WebSocketLimits::default(), |_socket| async {})
                    .unwrap(),
                Err(_) => Response::new(400, Vec::new()).unwrap(),
            }
        }));
        let mut client = tokio::net::TcpStream::connect(address).await.unwrap();
        let raw = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            client_handshake(&mut client),
        )
        .await
        .unwrap();
        let response = std::str::from_utf8(&raw).unwrap();
        assert!(response.starts_with("HTTP/1.1 101 Switching Protocols\r\n"));
        assert!(response.contains("connection: Upgrade\r\n"));
        assert!(response.contains("upgrade: websocket\r\n"));
        assert!(response.contains("sec-websocket-accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n"));
        serving.abort();
    }

    #[tokio::test]
    async fn upgrade_callback_delivers_a_frame_to_the_client() {
        let server = super::super::Server::bind(
            "127.0.0.1:0".parse().unwrap(),
            super::super::Limits::default(),
        )
        .await
        .unwrap();
        let address = server.local_addr().unwrap();
        let serving = tokio::spawn(server.serve(|request| async move {
            match request.into_websocket() {
                Ok(upgrade) => upgrade
                    .on_upgrade(WebSocketLimits::default(), |mut socket| async move {
                        let _ = socket.send(Message::Text("upgrade-alive".into())).await;
                        let _ = socket.receive().await;
                    })
                    .unwrap(),
                Err(_) => Response::new(400, Vec::new()).unwrap(),
            }
        }));

        let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
        let _ = client_handshake(&mut stream).await;
        let mut closed = false;
        let frame = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            crate::websocket::receive_message_raw(
                &mut stream,
                WebSocketLimits::default(),
                &mut closed,
                false,
            ),
        )
        .await
        .expect("upgrade callback never delivered a frame")
        .expect("frame error")
        .expect("connection closed before any frame arrived");
        assert_eq!(frame, Message::Text("upgrade-alive".into()));
        serving.abort();
    }

    #[tokio::test]
    async fn upgraded_connection_outlives_the_connection_timeout() {
        let limits = super::super::Limits {
            connection_timeout: std::time::Duration::from_millis(50),
            ..super::super::Limits::default()
        };
        let server = super::super::Server::bind("127.0.0.1:0".parse().unwrap(), limits)
            .await
            .unwrap();
        let address = server.local_addr().unwrap();
        let serving = tokio::spawn(server.serve(|request| async move {
            match request.into_websocket() {
                Ok(upgrade) => upgrade
                    .on_upgrade(WebSocketLimits::default(), |mut socket| async move {
                        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
                        let _ = socket.send(Message::Text("still-open".into())).await;
                    })
                    .unwrap(),
                Err(_) => Response::new(400, Vec::new()).unwrap(),
            }
        }));

        let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
        let _ = client_handshake(&mut stream).await;
        let mut closed = false;
        let frame = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            crate::websocket::receive_message_raw(
                &mut stream,
                WebSocketLimits::default(),
                &mut closed,
                false,
            ),
        )
        .await
        .expect("upgrade did not deliver frame after connection_timeout")
        .expect("frame error")
        .expect("connection closed prematurely");
        assert_eq!(frame, Message::Text("still-open".into()));
        serving.abort();
    }
}

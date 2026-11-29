#![cfg(any(feature = "http-client", feature = "http-client-rustls"))]
//! Client options beyond `Limits` (#670): `Host` overrides, pinned host
//! addresses, extra trust roots, cancellation, typed transport errors and the
//! final response URL.

use kernal_api::http::{CancelToken, Client, ErrorKind, Limits, Request};
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const EMPTY_OK: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

fn bind() -> (TcpListener, SocketAddr) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    (listener, address)
}

fn read_head(socket: &mut TcpStream) -> String {
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut wire = Vec::new();
    while !wire.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        socket.read_exact(&mut byte).unwrap();
        wire.push(byte[0]);
        assert!(wire.len() < 8192);
    }
    String::from_utf8(wire).unwrap().to_ascii_lowercase()
}

/// Answer one request with `response` and return its lowercased head.
fn serve_once(listener: TcpListener, response: &'static [u8]) -> JoinHandle<String> {
    std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        let head = read_head(&mut socket);
        socket.write_all(response).unwrap();
        head
    })
}

fn kind(error: &std::io::Error) -> ErrorKind {
    ErrorKind::of(error).unwrap_or_else(|| panic!("untyped HTTP error: {error:?}"))
}

#[tokio::test]
async fn host_override_is_sent_for_plain_http_and_refused_for_https() {
    let client = Client::new(Limits::default()).unwrap();
    let (listener, address) = bind();
    let worker = serve_once(listener, EMPTY_OK);
    let response = client
        .execute(Request {
            headers: &[("Host", "Dashboard.Local:7000")],
            ..Request::get(&format!("http://{address}/api"))
        })
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let head = worker.join().unwrap();
    assert!(
        head.contains("\r\nhost: dashboard.local:7000\r\n"),
        "{head:?}"
    );
    assert_eq!(head.matches("\r\nhost:").count(), 1, "{head:?}");

    let error = client
        .execute(Request {
            headers: &[("Host", "dashboard.local")],
            ..Request::get("https://127.0.0.1:1/")
        })
        .await
        .err()
        .unwrap();
    assert_eq!(kind(&error), ErrorKind::InvalidRequest);
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
}

#[tokio::test]
async fn resolve_pins_a_name_and_keeps_it_in_the_host_header() {
    let client = Client::builder(Limits::default())
        .resolve("Pinned.Kernal-Api.Invalid", LOOPBACK)
        .build()
        .unwrap();
    let (listener, address) = bind();
    let worker = serve_once(listener, EMPTY_OK);
    let url = format!("http://pinned.kernal-api.invalid:{}/", address.port());
    assert_eq!(client.get(&url).await.unwrap().status(), 200);
    let head = worker.join().unwrap();
    assert!(
        head.contains(&format!(
            "\r\nhost: pinned.kernal-api.invalid:{}\r\n",
            address.port()
        )),
        "{head:?}"
    );

    for host in ["127.0.0.1", "", "bad host", "user@host"] {
        let error = Client::builder(Limits::default())
            .resolve(host, LOOPBACK)
            .build()
            .err()
            .unwrap();
        assert_eq!(kind(&error), ErrorKind::InvalidRequest, "{host:?}");
    }
}

#[tokio::test]
async fn transport_failures_have_typed_kinds() {
    // The default 10 s connect timeout outlasts a refused connect everywhere:
    // Windows retries SYN to a closed loopback port for about 2 s before
    // reporting the refusal. Only the stalled-TLS case uses a short timeout.
    let client = Client::new(Limits::default()).unwrap();
    let short = Client::new(Limits {
        connect_timeout: Duration::from_millis(300),
        ..Limits::default()
    })
    .unwrap();

    let error = client
        .get("http://kernal-api-670.invalid/")
        .await
        .err()
        .unwrap();
    assert_eq!(kind(&error), ErrorKind::Dns, "{error}");
    assert!(kind(&error).request_not_sent());

    let (closed, address) = bind();
    drop(closed);
    let error = client
        .get(&format!("http://{address}/"))
        .await
        .err()
        .unwrap();
    assert_eq!(kind(&error), ErrorKind::Connect, "{error}");
    assert!(kind(&error).request_not_sent());

    // Plain HTTP bytes in answer to a ClientHello.
    let (listener, address) = bind();
    let worker = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        let mut hello = [0; 512];
        let _ = socket.read(&mut hello);
        let _ = socket.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n");
    });
    let error = client
        .get(&format!("https://{address}/"))
        .await
        .err()
        .unwrap();
    worker.join().unwrap();
    assert_eq!(kind(&error), ErrorKind::Tls, "{error}");
    assert!(kind(&error).request_not_sent());

    // The TCP handshake completes from the backlog; nobody answers TLS.
    let (_silent, address) = bind();
    let error = short
        .get(&format!("https://{address}/"))
        .await
        .err()
        .unwrap();
    assert_eq!(kind(&error), ErrorKind::ConnectTimeout, "{error}");
    assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);

    // The peer reads the request and hangs up without answering.
    let (listener, address) = bind();
    let worker = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        read_head(&mut socket);
    });
    let error = client
        .get(&format!("http://{address}/"))
        .await
        .err()
        .unwrap();
    worker.join().unwrap();
    assert_eq!(kind(&error), ErrorKind::Protocol, "{error}");
    assert!(!kind(&error).request_not_sent());

    let error = client.get("ftp://127.0.0.1/").await.err().unwrap();
    assert_eq!(kind(&error), ErrorKind::InvalidRequest);

    let (listener, address) = bind();
    let worker = serve_once(
        listener,
        b"HTTP/1.1 200 OK\r\nContent-Length: 99\r\nConnection: close\r\n\r\n",
    );
    let error = Client::new(Limits {
        max_body_bytes: 1,
        ..Limits::default()
    })
    .unwrap()
    .get(&format!("http://{address}/"))
    .await
    .err()
    .unwrap();
    worker.join().unwrap();
    assert_eq!(kind(&error), ErrorKind::InvalidResponse);
}

#[tokio::test]
async fn cancel_ends_a_pending_request_and_refuses_new_ones() {
    let token = CancelToken::new();
    let client = Client::builder(Limits::default())
        .cancel_token(token.clone())
        .build()
        .unwrap();
    let (listener, address) = bind();
    let (release, held) = mpsc::channel::<()>();
    let canceller = token.clone();
    let worker = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        read_head(&mut socket);
        // The client is now waiting for the response head.
        canceller.cancel();
        let _ = held.recv_timeout(Duration::from_secs(30));
    });
    let started = Instant::now();
    let error = client
        .get(&format!("http://{address}/"))
        .await
        .err()
        .unwrap();
    assert_eq!(kind(&error), ErrorKind::Cancelled, "{error}");
    assert_eq!(error.kind(), std::io::ErrorKind::ConnectionAborted);
    assert!(started.elapsed() < Duration::from_secs(20));
    let _ = release.send(());
    worker.join().unwrap();

    assert!(token.is_cancelled());
    let error = client.get("http://127.0.0.1:1/").await.err().unwrap();
    assert_eq!(kind(&error), ErrorKind::Cancelled);

    // A clone with a fresh token shares the pool and still works.
    let (listener, address) = bind();
    let worker = serve_once(listener, EMPTY_OK);
    let fresh = client.with_cancel_token(CancelToken::new());
    assert_eq!(
        fresh
            .get(&format!("http://{address}/"))
            .await
            .unwrap()
            .status(),
        200
    );
    worker.join().unwrap();
}

#[test]
fn cancel_from_another_thread_unblocks_a_blocking_body_read() {
    use kernal_api::async_engine::RuntimeBuilder;
    use kernal_api::http::BlockingClient;
    let runtime = RuntimeBuilder::current_thread()
        .enable_all()
        .build()
        .unwrap();
    let token = CancelToken::new();
    let client = BlockingClient::from_client(
        &runtime,
        Client::builder(Limits::default())
            .cancel_token(token.clone())
            .build()
            .unwrap(),
    )
    .unwrap();
    let (listener, address) = bind();
    let (release, held) = mpsc::channel::<()>();
    let worker = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        read_head(&mut socket);
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nab")
            .unwrap();
        // Hold the rest of the body until the client has given up.
        let _ = held.recv_timeout(Duration::from_secs(30));
    });
    let mut response = client.get(&format!("http://{address}/")).unwrap();
    let mut prefix = [0; 2];
    response.read_exact(&mut prefix).unwrap();
    assert_eq!(&prefix, b"ab");
    let canceller = std::thread::spawn(move || {
        // Either the read below is already blocked or it sees the flag first;
        // both must end in `Cancelled`.
        std::thread::sleep(Duration::from_millis(100));
        token.cancel();
    });
    let started = Instant::now();
    let error = response.read(&mut [0; 8]).unwrap_err();
    assert_eq!(kind(&error), ErrorKind::Cancelled, "{error}");
    assert!(started.elapsed() < Duration::from_secs(20));
    canceller.join().unwrap();
    let _ = release.send(());
    worker.join().unwrap();
}

#[tokio::test]
async fn response_url_reports_the_final_url_after_redirects() {
    let (target, target_address) = bind();
    let final_worker = serve_once(target, EMPTY_OK);
    let (first, first_address) = bind();
    let location = format!("http://{target_address}/final?x=1");
    let redirect: &'static [u8] = format!(
        "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )
    .into_bytes()
    .leak();
    let first_worker = serve_once(first, redirect);
    let response = Client::new(Limits {
        max_redirects: 1,
        ..Limits::default()
    })
    .unwrap()
    .get(&format!("http://{first_address}/start#fragment"))
    .await
    .unwrap();
    first_worker.join().unwrap();
    final_worker.join().unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.url(), location);
}

#[test]
fn trust_root_options_are_validated_when_building() {
    let error = Client::builder(Limits::default())
        .add_root_certificate_der(b"not a certificate")
        .build()
        .err()
        .unwrap();
    assert_eq!(kind(&error), ErrorKind::InvalidRequest);

    let platform = Client::builder(Limits::default())
        .platform_roots(true)
        .build();
    if cfg!(any(
        feature = "http-client",
        feature = "http-client-platform-roots"
    )) {
        platform.unwrap();
    } else {
        let error = platform.err().unwrap();
        assert_eq!(error.kind(), std::io::ErrorKind::Unsupported);
        assert_eq!(kind(&error), ErrorKind::InvalidRequest);
    }
}

//! Local TLS mechanism tests. The fixture keys are public test data, never a
//! production identity. Trust is added to one test client, not the OS store.
//!
//! Two fixtures: a CA-signed `localhost` leaf (`chain-*`), which both TLS
//! backends must accept once its root is trusted, and a self-signed CA used as
//! its own leaf (`cert.pem`), which native TLS accepts and rustls must refuse.

use super::*;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread::JoinHandle;

const SELF_SIGNED_CA: &[u8] = include_bytes!("../tests/fixtures/http-tls/cert.pem");
const CHAIN_ROOT: &[u8] = include_bytes!("../tests/fixtures/http-tls/chain-root.pem");

/// Server identity a fixture presents: the CA-signed `localhost` leaf, or the
/// self-signed CA used as its own leaf.
#[derive(Clone, Copy)]
enum Identity {
    Chain,
    SelfSigned,
}

/// Blocking TLS server stream, using whichever TLS backend the crate selected,
/// so tests need no extra TLS dev-dependency.
trait ServerStream: Read + Write {
    fn close(&mut self) -> io::Result<()>;
}

#[cfg(feature = "http-client")]
impl ServerStream for native_tls::TlsStream<TcpStream> {
    fn close(&mut self) -> io::Result<()> {
        self.shutdown()
    }
}

#[cfg(feature = "http-client")]
fn accept(identity: Identity, socket: TcpStream) -> Option<Box<dyn ServerStream>> {
    let identity_hex = match identity {
        Identity::Chain => include_str!("../tests/fixtures/http-tls/chain-leaf.p12.hex"),
        Identity::SelfSigned => include_str!("../tests/fixtures/http-tls/identity.p12.hex"),
    };
    let hex: String = identity_hex.split_whitespace().collect();
    let identity: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect();
    let acceptor = native_tls::TlsAcceptor::new(
        native_tls::Identity::from_pkcs12(&identity, "fixture").unwrap(),
    )
    .unwrap();
    Some(Box::new(acceptor.accept(socket).ok()?))
}

#[cfg(not(feature = "http-client"))]
impl ServerStream for rustls::StreamOwned<rustls::ServerConnection, TcpStream> {
    fn close(&mut self) -> io::Result<()> {
        self.conn.send_close_notify();
        self.flush()
    }
}

#[cfg(not(feature = "http-client"))]
fn accept(identity: Identity, socket: TcpStream) -> Option<Box<dyn ServerStream>> {
    use rustls::pki_types::pem::PemObject;
    use rustls::pki_types::{CertificateDer, PrivateKeyDer};
    let (chain, key): (&[u8], &[u8]) = match identity {
        Identity::Chain => (
            include_bytes!("../tests/fixtures/http-tls/chain-leaf.pem"),
            include_bytes!("../tests/fixtures/http-tls/chain-leaf-key.pem"),
        ),
        Identity::SelfSigned => (
            SELF_SIGNED_CA,
            include_bytes!("../tests/fixtures/http-tls/cert-key.pem"),
        ),
    };
    let chain = CertificateDer::pem_slice_iter(chain)
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let key = PrivateKeyDer::from_pem_slice(key).unwrap();
    let config = rustls::ServerConfig::builder_with_provider(std::sync::Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(chain, key)
    .unwrap();
    let connection = rustls::ServerConnection::new(std::sync::Arc::new(config)).unwrap();
    Some(Box::new(rustls::StreamOwned::new(connection, socket)))
}

fn fixture(identity: Identity, response: Vec<u8>) -> (u16, JoinHandle<bool>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let worker = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let socket: TcpStream = loop {
            match listener.accept() {
                Ok((socket, _)) => break socket,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "TLS client never connected"
                    );
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("TLS fixture accept: {error}"),
            }
        };
        // Winsock inherits the listener's nonblocking mode on accept. This
        // worker drives blocking native TLS with bounded socket timeouts.
        socket.set_nonblocking(false).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        socket
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let Some(mut tls) = accept(identity, socket) else {
            return false;
        };
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            let mut byte = [0];
            if tls.read_exact(&mut byte).is_err() {
                return false;
            }
            request.push(byte[0]);
            assert!(request.len() < 8192);
        }
        tls.write_all(&response).unwrap();
        // Send TLS close-notify before dropping the stream. OpenSSL 3's client
        // path can otherwise surface an EOF as a generic SSL error while
        // reading this otherwise complete local response.
        tls.close().unwrap();
        true
    });
    (port, worker)
}

fn limits() -> Limits {
    Limits {
        max_redirects: 1,
        total_timeout: Duration::from_secs(5),
        ..Limits::default()
    }
}

fn trusting_client(root: &[u8]) -> Client {
    Client::with_test_root(limits(), root).unwrap()
}

async fn joined(worker: JoinHandle<bool>) -> bool {
    tokio::task::spawn_blocking(move || worker.join().unwrap())
        .await
        .unwrap()
}

fn ok_response() -> Vec<u8> {
    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".to_vec()
}

#[tokio::test]
async fn trusted_local_tls_preserves_body() {
    let (port, worker) = fixture(Identity::Chain, ok_response());
    let response = trusting_client(CHAIN_ROOT)
        .get(&format!("https://localhost:{port}/"))
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.version(), Version::Http11);
    assert_eq!(response.into_bytes().await.unwrap(), b"ok");
    assert!(joined(worker).await);
}

#[tokio::test]
async fn untrusted_local_certificate_never_receives_http_request() {
    let (port, worker) = fixture(Identity::Chain, ok_response());
    let result = Client::new(limits())
        .unwrap()
        .get(&format!("https://localhost:{port}/"))
        .await;
    assert!(result.is_err(), "untrusted certificate accepted");
    assert!(!joined(worker).await);
}

#[tokio::test]
async fn trusted_certificate_with_wrong_hostname_never_receives_http_request() {
    // The certificate has DNS:localhost only, not an IP address SAN.
    let (port, worker) = fixture(Identity::Chain, ok_response());
    let result = trusting_client(CHAIN_ROOT)
        .get(&format!("https://127.0.0.1:{port}/"))
        .await;
    assert!(result.is_err(), "wrong certificate hostname accepted");
    assert!(!joined(worker).await);
}

#[tokio::test]
async fn trusted_https_downgrade_is_rejected_before_plaintext_connection() {
    let plaintext = TcpListener::bind("127.0.0.1:0").unwrap();
    plaintext.set_nonblocking(true).unwrap();
    let response = format!(
        "HTTP/1.1 302 Found\r\nLocation: http://{}/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        plaintext.local_addr().unwrap()
    );
    let (port, worker) = fixture(Identity::Chain, response.into_bytes());
    let result = trusting_client(CHAIN_ROOT)
        .get(&format!("https://localhost:{port}/"))
        .await;
    assert!(
        joined(worker).await,
        "TLS handshake/request must succeed first"
    );
    assert_eq!(result.err().unwrap().kind(), io::ErrorKind::InvalidData);
    assert_eq!(
        plaintext.accept().unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
}

/// Native TLS (selected whenever `http-client` is enabled) accepts a trusted
/// self-signed CA presented as its own leaf.
#[cfg(feature = "http-client")]
#[tokio::test]
async fn native_tls_accepts_trusted_ca_presented_as_leaf() {
    let (port, worker) = fixture(Identity::SelfSigned, ok_response());
    let response = trusting_client(SELF_SIGNED_CA)
        .get(&format!("https://localhost:{port}/"))
        .await
        .unwrap();
    assert_eq!(response.into_bytes().await.unwrap(), b"ok");
    assert!(joined(worker).await);
}

/// rustls (`http-client-rustls` alone) refuses a CA certificate presented as
/// an end-entity certificate, even when that same certificate is a trusted root.
#[cfg(not(feature = "http-client"))]
#[tokio::test]
async fn rustls_refuses_trusted_ca_presented_as_leaf() {
    let (port, worker) = fixture(Identity::SelfSigned, ok_response());
    let result = trusting_client(SELF_SIGNED_CA)
        .get(&format!("https://localhost:{port}/"))
        .await;
    assert!(result.is_err(), "rustls accepted a CA presented as a leaf");
    assert!(!joined(worker).await);
}

#[test]
fn platform_roots_env_values() {
    use std::ffi::OsStr;
    for accepted in ["1", "true", "TRUE", "yes", "On", " 1 "] {
        assert!(
            env_requests_platform_roots(Some(OsStr::new(accepted))),
            "{accepted:?}"
        );
    }
    for refused in ["", "0", "false", "no", "off", "2", "enabled"] {
        assert!(
            !env_requests_platform_roots(Some(OsStr::new(refused))),
            "{refused:?}"
        );
    }
    assert!(!env_requests_platform_roots(None));
}

/// Set only in the child processes below, so the env opt-in and
/// `SSL_CERT_FILE` never leak into tests sharing this process.
const PLATFORM_ROOTS_CHILD: &str = "KERNAL_API_TEST_PLATFORM_ROOTS_CHILD";

/// Child half of the platform-roots tests. Mode `env`: builders follow the
/// environment as given. Mode `process`: `set_default_platform_roots(true)`
/// first. The parent sets `SSL_CERT_FILE` to the fixture root, so the
/// CA-signed fixture is trusted exactly when platform roots are loaded.
#[tokio::test]
async fn platform_roots_child() {
    let Some(mode) = std::env::var_os(PLATFORM_ROOTS_CHILD) else {
        return;
    };
    if mode == "process" {
        set_default_platform_roots(true);
    }
    let feature = cfg!(feature = "http-client-platform-roots");
    let opted_in = mode == "process"
        || env_requests_platform_roots(std::env::var_os(PLATFORM_ROOTS_ENV).as_deref());
    let expected = feature && opted_in;
    assert_eq!(Client::builder(limits()).platform_roots, expected);
    assert!(
        !Client::builder(limits())
            .platform_roots(false)
            .platform_roots
    );

    // Native TLS reads the OS store itself; the trust outcome below is the
    // rustls + platform-roots contract only.
    if !cfg!(all(
        feature = "http-client-platform-roots",
        not(feature = "http-client")
    )) {
        return;
    }
    let (port, worker) = fixture(Identity::Chain, ok_response());
    let result = Client::new(limits())
        .unwrap()
        .get(&format!("https://localhost:{port}/"))
        .await;
    assert_eq!(result.is_ok(), expected, "{:?}", result.as_ref().err());
    assert_eq!(joined(worker).await, expected);
}

/// Run [`platform_roots_child`] in a fresh process with `envs` applied.
fn run_platform_roots_child(mode: &str, opt_in: Option<&str>) {
    let module = module_path!();
    let module = module.split_once("::").map_or(module, |(_, rest)| rest);
    let root = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/http-tls/chain-root.pem"
    );
    let mut command = std::process::Command::new(crate::NormalizedPath::current_exe().unwrap());
    command
        .args([
            &format!("{module}::platform_roots_child"),
            "--exact",
            "--nocapture",
        ])
        .env(PLATFORM_ROOTS_CHILD, mode)
        .env("SSL_CERT_FILE", root)
        .env_remove("SSL_CERT_DIR");
    match opt_in {
        Some(value) => command.env(PLATFORM_ROOTS_ENV, value),
        None => command.env_remove(PLATFORM_ROOTS_ENV),
    };
    let output = command.output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "mode={mode} opt_in={opt_in:?}\n{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn platform_roots_stay_off_without_opt_in() {
    // SSL_CERT_FILE alone changes nothing: only the bundled roots are used.
    run_platform_roots_child("env", None);
    run_platform_roots_child("env", Some("0"));
}

#[test]
fn platform_roots_env_opt_in_trusts_ssl_cert_file() {
    run_platform_roots_child("env", Some("1"));
}

#[test]
fn platform_roots_process_default_trusts_ssl_cert_file() {
    run_platform_roots_child("process", None);
}

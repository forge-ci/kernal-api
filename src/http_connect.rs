//! Connection setup layers below TLS: host resolution with caller-pinned
//! addresses, and TCP connect, each tagging its failures so the client can
//! report DNS, TCP and TLS failures as distinct [`ErrorKind`]s.

use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use hyper_util::client::legacy::connect::dns::{GaiResolver, Name};
use hyper_util::client::legacy::connect::HttpConnector;
use tower_service::Service;

use super::error::{classify, ErrorKind};

type BoxFuture<T> = Pin<Box<dyn Future<Output = io::Result<T>> + Send>>;

/// System resolver, except for hosts the caller pinned to fixed addresses.
#[derive(Clone)]
pub(super) struct Resolver {
    pinned: Arc<[(Box<str>, IpAddr)]>,
    system: GaiResolver,
}

impl Resolver {
    pub(super) fn new(pinned: Vec<(Box<str>, IpAddr)>) -> Self {
        Self {
            pinned: pinned.into(),
            system: GaiResolver::new(),
        }
    }
}

impl Service<Name> for Resolver {
    type Response = std::vec::IntoIter<SocketAddr>;
    type Error = io::Error;
    type Future = BoxFuture<Self::Response>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, name: Name) -> Self::Future {
        let host = name.as_str().to_ascii_lowercase();
        // Port 0 takes the URL's port (explicit or the scheme default).
        let pinned: Vec<SocketAddr> = self
            .pinned
            .iter()
            .filter(|(pinned, _)| **pinned == *host)
            .map(|(_, address)| SocketAddr::new(*address, 0))
            .collect();
        if !pinned.is_empty() {
            return Box::pin(std::future::ready(Ok(pinned.into_iter())));
        }
        let lookup = self.system.call(name);
        Box::pin(async move {
            lookup
                .await
                .map(|addresses| addresses.collect::<Vec<_>>().into_iter())
                .map_err(|error| classify(ErrorKind::Dns, error))
        })
    }
}

/// TCP only; the connector never consults proxy settings. Failures that are
/// not already tagged as DNS are TCP connect failures.
#[derive(Clone)]
pub(super) struct TcpConnector(HttpConnector<Resolver>);

impl TcpConnector {
    pub(super) fn new(resolver: Resolver) -> Self {
        let mut http = HttpConnector::new_with_resolver(resolver);
        http.enforce_http(false);
        http.set_nodelay(true);
        Self(http)
    }
}

impl Service<hyper::Uri> for TcpConnector {
    type Response = <HttpConnector<Resolver> as Service<hyper::Uri>>::Response;
    type Error = io::Error;
    type Future = BoxFuture<Self::Response>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.0
            .poll_ready(cx)
            .map_err(|error| classify(ErrorKind::Connect, error))
    }

    fn call(&mut self, uri: hyper::Uri) -> Self::Future {
        let connecting = self.0.call(uri);
        Box::pin(async move {
            connecting
                .await
                .map_err(|error| classify(ErrorKind::Connect, error))
        })
    }
}

/// Validate and normalize a host name for [`Resolver`] pinning. IP literals
/// are never looked up, so pinning one would be silently ignored.
pub(super) fn pinned_host(host: &str) -> io::Result<Box<str>> {
    let valid = !host.is_empty()
        && host.len() <= 253
        && host.parse::<IpAddr>().is_err()
        && host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_'));
    if valid {
        Ok(host.to_ascii_lowercase().into_boxed_str())
    } else {
        Err(super::error::error(
            ErrorKind::InvalidRequest,
            "HTTP resolve override needs an ASCII host name, not an address",
        ))
    }
}

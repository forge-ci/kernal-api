# HTTP client resource contract

The optional `http-client` capability owns GET, HEAD, POST, pull-based response
reads, and a blocking adapter driven by the caller's kernel runtime. Product
URLs, payload schemas, status interpretation, artifact publication and fallback
policy remain with the application. No backend types are public.

## TLS backend

Enable exactly one of the two features; both expose the same `http` module.

- `http-client` uses the platform's native TLS: OpenSSL on Linux,
  Security.framework on macOS, SChannel on Windows. Certificates are checked
  against the operating system's trust store.
- `http-client-rustls` uses rustls (ring provider) with the bundled Mozilla
  roots from `webpki-roots`, so the consumer links no OpenSSL and needs no
  system trust store (#427). rustls refuses a CA certificate presented as a
  leaf, so the native-TLS fixture tests run only under `http-client`.

- `http-client-platform-roots` (implies `http-client-rustls`) lets
  `ClientBuilder::platform_roots(true)` add the operating system's trust store
  to the bundled roots, for networks behind TLS inspection. Without the
  feature that option fails `build` with `Unsupported`; the plain
  `http-client-rustls` graph still links no system trust store. Platform
  certificates that fail to load are skipped; the bundled roots remain.
- With `http-client-platform-roots`, every new `ClientBuilder` also starts
  with `platform_roots` on when `KERNAL_API_TLS_PLATFORM_ROOTS` is `1`,
  `true`, `yes` or `on` (`http::PLATFORM_ROOTS_ENV`), or after
  `http::set_default_platform_roots(true)` (for applications mapping their own
  setting onto it). An explicit `platform_roots(false)` still wins. Without the
  feature the variable is ignored, so default builds are unchanged.
  `SSL_CERT_FILE` / `SSL_CERT_DIR`, when set, replace the OS store as the
  platform source (rustls-native-certs); the webpki roots always remain.

Enabling both links both backends and selects native TLS.
Both offer HTTP/2 over TLS via ALPN, with HTTP/1.1 fallback. Plain HTTP uses
HTTP/1.1. Inspect the negotiated protocol with `Response::version`.

## Metadata and buffering

`Limits::max_header_bytes` and `max_header_count` are acceptance ceilings checked
after response parsing. They do not configure an allocator or bound process RSS.
The private HTTP/1 transport has independent parser limits; selecting larger
application limits does not relax these:

- Hyper 1.11.0 defaults to at most 100 response header fields, including repeated
  fields. A caller's larger count ceiling does not promise those fields succeed.
- Its incomplete response-head parsing threshold is `8192 + 4096 * 100` bytes
  (417792). Buffer capacity rounding and read-ahead mean this is not an exact
  allocation or complete-response-head byte limit.
- Chunk trailers and chunk extensions have separate 16-KiB parsing ceilings.
  Trailers are not exposed by the facade, but still have to be parsed safely.
- Reads retain at most one transport data chunk, plus transport/TLS buffers.
  The caller buffer bounds each returned transfer, not every private allocation.
  Body bytes are counted cumulatively before a received chunk is accepted.

HTTP/2 has an independent 64 KiB header-list ceiling, including per-field
overhead. The client uses Hyper 1.11.0 (hyper-util 0.1.20 for the pool and
TCP connector, http-body-util 0.1.5 for body frames), with
hyper-tls 0.6.0 or hyper-rustls 0.27.10 for TLS; these and Bytes 1.12.1 are
exact optional private pins.
The Hyper constraint is intentional even though the facade does not name its
types: a library's lockfile alone does not constrain consumers' parser versions.
Reaudit `proto/h1/io.rs`, `role.rs`, and `decode.rs` when updating it. Real socket
regressions send excessive heads, fields, trailers and extensions with relaxed
application limits and require parser rejection, not a timeout. Those tests
verify rejection behavior, not an exact allocator/RSS measurement.

## URLs and proxies

URLs are absolute `http` or `https` with a host and no embedded credentials;
anything else is `InvalidData` before any lookup or connection. The fragment is
never sent. Unencoded path and query bytes are percent-encoded as a WHATWG URL
parser would, and dot segments are removed. The `Host` header carries the host
as written (lowercased; IPv6 literals keep their brackets) plus the port only
when it is not the scheme's default; TLS uses the same host, without brackets,
for SNI and verification. Relative `Location` values resolve per RFC 3986 and
the result is validated like any request URL.

Hosts are used exactly as written. There is no IDNA mapping and no
percent-decoding, so a host containing non-ASCII characters or a `%` escape
(`http://bücher.example/`, `http://b%C3%BCcher.example/`, an IPv6 zone id) is
rejected with `InvalidData` and the message `HTTP URL host must be ASCII; IDNA
and percent-encoded hosts are not converted`. A caller that needs an
internationalized name passes its ASCII `xn--` form, which is accepted as is.

The client never uses a proxy. `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY` and
`NO_PROXY` (and their lowercase forms) are ignored, and every request connects
directly to the URL's host.

### Behaviour changes from the reqwest-based client

The facade replaced reqwest 0.12.28 with an owned client on Hyper; the public
API did not change. Two behaviours did:

- **No environment proxy.** reqwest picked up the proxy environment variables
  above silently. A deployment that relied on that must now provide direct
  egress; proxy support would be a new, explicit facade option.
- **ASCII-only hosts.** reqwest IDNA-converted Unicode and percent-encoded
  hosts. They are now rejected with `InvalidData`, for the initial URL and for
  every redirect hop.

## Other safety defaults

Requests and response bodies have byte ceilings; URLs and application headers
are validated before copying. Connect, network-read and cumulative request/body
deadlines are finite. The connect timeout covers pool checkout or connection
setup, including DNS, TCP, and TLS. The read timeout bounds the wait for the
response head and each body frame. The total deadline bounds the entire
exchange, including redirects. A client and its clones share a per-origin
connection pool. Consume HTTP/1.1 response bodies to EOF to allow reuse. HTTP/2
can carry concurrent requests while a response is still streaming.

Set application headers such as `Range` through `Request::headers` and access
fields such as `Content-Range` and `ETag` with `Response::header`. For downloads,
set the cumulative `Limits::max_body_bytes` and read one owned chunk at a time
with `Response::next_chunk`. The client preserves content-encoded bytes and
headers without automatic decompression. With the `json` feature,
`Client::post_json` encodes a `json::Value`, and `Response::into_json` decodes
the unread body under the HTTP and JSON limits.

Redirects default to zero and are capped at 32. Cross-origin hops discard all
application headers. POST becomes GET for 301/302/303; 307/308 replay is allowed
only within one origin. HTTPS downgrade is rejected before connecting. TLS uses
normal certificate and hostname verification. Local test-only trust fixtures
exercise successful TLS, untrusted certificates, wrong hostnames and downgrades;
they never modify the operating-system trust store.

## Client options

`Client::builder(limits)` adds options that `Limits` does not carry, then
`build()` validates them:

- `platform_roots(bool)` -- see the TLS backend section.
- `add_root_certificate_der(&[u8])` -- trust one more root, in addition to the
  backend's defaults. Invalid DER fails `build` with `InvalidRequest`.
- `resolve(host, IpAddr)` -- connect to a fixed address for `host` instead of
  resolving it, like curl's `--resolve`. The port, `Host` header, TLS server
  name and certificate check still come from the URL. The host must be a name,
  not an IP literal.
- `cancel_token(CancelToken)` -- see Cancellation. `Client::with_cancel_token`
  makes a clone that shares the pool but uses a different token.

`BlockingClient::from_client(runtime, client)` drives a built client.

### `Host` override

A request may carry one `Host` header for an `http://` URL, as a `host[:port]`
authority without credentials; it replaces the derived value. This is for
loopback services that check a virtual-host name against DNS rebinding. An
`https://` URL with a `Host` header is `InvalidRequest`: HTTP/2 carries the
authority in a pseudo-header and TLS names the server separately, so use
`resolve` there. Cross-origin redirects drop the override with the other
application headers.

### Cancellation

`CancelToken` is a cloneable, one-way switch. Once `cancel()` is called (from
any thread), every pending connect, response-head wait and body read of a client
holding the token ends promptly with `ErrorKind::Cancelled`
(`io::ErrorKind::ConnectionAborted`), including a `BlockingResponse` read that
is blocked on another thread; new requests fail before connecting. Dropping the
future or response is still the way to cancel a single async operation.

### Error kinds

Every error from the client is an `io::Error` whose class `ErrorKind::of`
returns, so callers do not parse messages: `InvalidRequest`, `Dns`, `Connect`,
`Tls`, `ConnectTimeout`, `Timeout`, `Cancelled`, `InvalidResponse` and
`Protocol`. `ErrorKind::request_not_sent()` is true for the first five, which
fail before any request byte is written, so retrying cannot repeat a side
effect. `Protocol` covers connection failures after the request may have been
written. The `io::ErrorKind` values are unchanged: `InvalidData` for invalid
requests and responses, `TimedOut` for both timeouts, `Other` for transport
failures.

### Final URL

`Response::url()` (and `BlockingResponse::url()`) returns the URL that produced
the response after any redirects, normalized and percent-encoded as sent and
without a fragment.

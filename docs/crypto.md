# Blessed cryptography and encoding (#669)

Six opt-in features give applications one supported spelling for the
primitives they otherwise take straight from RustCrypto, dalek and `base64`.
Every public item is a `kernal-api` type; no backend type, trait, or error is
named in a public signature, so the backend can change without touching a
client. Applications own protocol design: nonce schedules, key-separation
labels, transcript binding, and key storage.

| Feature | Module items | Private backend |
| --- | --- | --- |
| `crypto-mac` | `crypto::{hmac_sha256, hmac_sha256_verify, HmacSha256}` | `hmac` 0.13, `sha2` 0.11 |
| `crypto-kdf` | `crypto::{hkdf_sha256, HkdfSha256}` | `hkdf` 0.13, `sha2` 0.11 |
| `crypto-x25519` | `crypto::{X25519StaticSecret, X25519EphemeralSecret, X25519PublicKey, X25519SharedSecret}` | `x25519-dalek` 3, `getrandom` |
| `crypto-aead` | `crypto::{ChaCha20Poly1305, chacha20poly1305_seal, chacha20poly1305_open}` | `chacha20poly1305` 0.11 |
| `secret-bytes` | `secret::{SecretBytes, SecretString, wipe, wipe_string, wipe_vec}` | `zeroize` |
| `encoding-base64` | `encoding::{Base64, Base64DecodeError}` | `base64` 0.23 |

`crypto-x25519` and `crypto-aead` enable `secret-bytes`. All `crypto-*`
failures are one `crypto::CryptoError` (`InvalidLength`,
`AuthenticationFailed`, `NonContributory`, `EntropyUnavailable`); messages never
contain key, plaintext, or tag bytes. `hash-sha256` keeps its own `sha2` 0.10
pin for existing digests; the 0.11 copy is private to the MAC and KDF.

## HMAC-SHA256

```rust,ignore
use kernal_api::crypto::{hmac_sha256, hmac_sha256_verify, HmacSha256};

let tag: [u8; 32] = hmac_sha256(key, message);
assert!(hmac_sha256_verify(key, message, &tag)); // constant-time

let mut mac = HmacSha256::new(key);
mac.update(&(secret.len() as u64).to_be_bytes());
mac.update(secret);
let tag = mac.finalize(); // or mac.verify(&tag) -> bool
```

Keys may be any length. `verify` accepts only a full 32-byte tag; truncated
tags are rejected rather than compared as a prefix.

## HKDF-SHA256

```rust,ignore
use kernal_api::crypto::{hkdf_sha256, HkdfSha256};

hkdf_sha256(salt, ikm, info, &mut okm)?;

let prk = HkdfSha256::new(salt, shared.expose());
prk.expand(b"client->server", send_key.as_mut_bytes())?;
prk.expand(b"server->client", recv_key.as_mut_bytes())?;
```

An empty salt is RFC 5869's "not provided". Output longer than
`HKDF_SHA256_MAX_OUTPUT` (8160 bytes) is `InvalidLength` and leaves `out`
untouched.

## X25519

```rust,ignore
use kernal_api::crypto::{X25519EphemeralSecret, X25519PublicKey};

let ours = X25519EphemeralSecret::generate()?;
send(ours.public_key().as_bytes());
let shared = ours.diffie_hellman(&X25519PublicKey::from_bytes(peer_bytes))?;
```

`X25519StaticSecret` is the reusable form (`generate`, `from_bytes`, `expose`
for persistence, `diffie_hellman(&self, ..)`); `X25519EphemeralSecret` is
consumed by `diffie_hellman`. Both are generated from the OS CSPRNG on the
caller's thread, are not `Clone`, are zeroized on drop, and have redacted
`Debug`. A low-order peer key, whose shared secret would be all zeroes, is
rejected with `NonContributory` rather than returned. `X25519SharedSecret` is
zeroized on drop; feed it to HKDF rather than using it as a key.

## ChaCha20-Poly1305

```rust,ignore
use kernal_api::crypto::ChaCha20Poly1305;

let cipher = ChaCha20Poly1305::new(&key); // &[u8; 32]
let sealed: Vec<u8> = cipher.seal(&nonce, aad, plaintext)?; // ciphertext || 16-byte tag
let opened: SecretBytes = cipher.open(&nonce, aad, &sealed)?;
```

The nonce is an explicit `&[u8; 12]`; it must never repeat under one key, and
the caller owns its schedule (usually a per-direction counter). `open` returns
nothing unless the tag authenticates and yields the plaintext as `SecretBytes`.
The one-shot `chacha20poly1305_seal` / `chacha20poly1305_open` take the key
directly. The keyed state is wiped on drop.

## Secrets

`SecretBytes` (a `Vec<u8>`) and `SecretString` zeroize their whole allocation
on drop and print `SecretBytes([REDACTED; n bytes])` for `Debug`. They have no
`Display`, `PartialEq` or `Hash`; borrow the contents with `expose()`. Copies
taken out of them are ordinary memory. `wipe`, `wipe_string` and `wipe_vec`
zero caller-owned buffers in a way the optimizer may not elide.

## Base64

```rust,ignore
use kernal_api::encoding::Base64;

let text = Base64::URL_SAFE_NO_PAD.encode(bytes);
let bytes = Base64::STANDARD.decode(text)?;
```

`STANDARD`, `STANDARD_NO_PAD`, `URL_SAFE` and `URL_SAFE_NO_PAD` are the four
RFC 4648 forms. Decoding is strict for the chosen form: a padded codec needs
canonical padding, an unpadded one rejects `=`, non-zero trailing bits are
rejected, and whitespace is not skipped. `encode_to_string` and
`decode_to_vec` append to caller buffers. Errors are `Base64DecodeError`
(`InvalidByte`, `InvalidLength`, `InvalidLastSymbol`, `InvalidPadding`).

## Tests

`tests/data/crypto_vectors.rs` checks RFC 4231, RFC 5869, RFC 7748 (sections
5.2 and 6.1) and RFC 8439 (section 2.8.2) vectors plus tamper and low-order
rejection; `tests/data/base64_codec.rs` checks RFC 4648 section 10 vectors,
strictness, and round-trips of every length in all four forms;
`tests/data/secret_bytes.rs` checks redaction and wiping.

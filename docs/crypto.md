# Cryptography, secrets and Base64

`kernal-api` gives applications one supported spelling for these primitives.
Every public item is a `kernal-api` type: no backend type, trait or error is
named in a public signature, so a backend can change without touching a
client. Applications own protocol design: nonce schedules, key-separation
labels, transcript binding and key storage.

| Feature | Items | Private backend |
| --- | --- | --- |
| `crypto` | `crypto::ed25519`, `crypto::minisign`, `crypto::hmac::{Sha256Key, Sha256Context}` | `ed25519-dalek`, `minisign-verify`, `ring`, `subtle` |
| `crypto-kdf` | `crypto::kdf::{hkdf_sha256, HkdfSha256}` | `hkdf` 0.13, `sha2` 0.11 |
| `crypto-x25519` | `crypto::x25519::{X25519StaticSecret, X25519EphemeralSecret, X25519PublicKey, X25519SharedSecret}` | `x25519-dalek` 3, `getrandom` |
| `crypto-aead` | `crypto::aead::{ChaCha20Poly1305, chacha20poly1305_seal, chacha20poly1305_open}` | `chacha20poly1305` 0.11 |
| `secret-bytes` | `secret::{SecretBytes, SecretString, wipe, wipe_string, wipe_vec}` | `zeroize` |
| `encoding` | `encoding::{base64_encode, base64_decode, base64_encode_with, base64_decode_with, Base64Form, Base64DecodeError}` | `base64` 0.22 |

The `crypto-*` features (#669) are additive to `crypto` and do not require it.
`crypto-x25519` and `crypto-aead` enable `secret-bytes`. Their failures are one
`crypto::CryptoError` (`InvalidLength`, `AuthenticationFailed`,
`NonContributory`, `EntropyUnavailable`); messages never contain key,
plaintext or tag bytes. `hash-sha256` has no
backend crate: it uses the CPU's SHA-256 instructions (SHA-NI, ARMv8 SHA2)
when detected at runtime and a portable loop otherwise.

## HMAC-SHA-256 (`crypto`)

```rust,ignore
use kernal_api::crypto::hmac::Sha256Key;

let key = Sha256Key::new(secret);
let tag: [u8; 32] = key.sign(message);
assert!(key.verify(message, &tag)); // constant-time

let mut mac = key.context(); // incremental
mac.update(&(value.len() as u64).to_be_bytes());
mac.update(value);
let tag = mac.finalize(); // or mac.verify(&tag) -> bool, constant-time
```

Only full 32-byte tags are verified.

## HKDF-SHA256 (`crypto-kdf`)

```rust,ignore
use kernal_api::crypto::kdf::{hkdf_sha256, HkdfSha256};

hkdf_sha256(salt, ikm, info, &mut okm)?;

let prk = HkdfSha256::new(salt, shared.expose());
prk.expand(b"client->server", send_key.as_mut_bytes())?;
prk.expand(b"server->client", recv_key.as_mut_bytes())?;
```

An empty salt is RFC 5869's "not provided". Output longer than
`HKDF_SHA256_MAX_OUTPUT` (8160 bytes) is `InvalidLength` and leaves `out`
untouched. The extracted key is wiped on drop and `Debug` is redacted.

## X25519 (`crypto-x25519`)

```rust,ignore
use kernal_api::crypto::x25519::{X25519EphemeralSecret, X25519PublicKey};

let ours = X25519EphemeralSecret::generate()?;
send(ours.public_key().as_bytes());
let shared = ours.diffie_hellman(&X25519PublicKey::from_bytes(peer_bytes))?;
```

`X25519StaticSecret` is the reusable form (`generate`, `from_bytes`, `expose`
to persist it, `diffie_hellman(&self, ..)`). `X25519EphemeralSecret` is used
up by `diffie_hellman`. Both are generated from the OS CSPRNG on the caller's
thread, are not `Clone`, are zeroized on drop and have redacted `Debug`. A
low-order peer key, whose shared secret would be all zeroes, is rejected with
`NonContributory`. `X25519SharedSecret` is zeroized on drop; put it through
HKDF rather than using it as a key.

## ChaCha20-Poly1305 (`crypto-aead`)

```rust,ignore
use kernal_api::crypto::aead::ChaCha20Poly1305;

let cipher = ChaCha20Poly1305::new(&key); // &[u8; 32]
let sealed: Vec<u8> = cipher.seal(&nonce, aad, plaintext)?; // ciphertext || 16-byte tag
let opened: SecretBytes = cipher.open(&nonce, aad, &sealed)?;
```

The nonce is an explicit `&[u8; 12]`. It must never repeat under one key, and
the caller owns its schedule (usually a per-direction counter). `open` returns
nothing unless the tag authenticates, and returns the plaintext as
`SecretBytes`. The one-shot `chacha20poly1305_seal` and
`chacha20poly1305_open` take the key directly. The keyed state is wiped on
drop.

## Secrets (`secret-bytes`)

`SecretBytes` (a `Vec<u8>`) and `SecretString` zeroize their whole allocation
on drop, and `Debug` prints `SecretBytes([REDACTED; n bytes])`. They have no
`Display`, `PartialEq` or `Hash`; read the contents with `expose()`. Copies
taken out of them are ordinary memory. `wipe`, `wipe_string` and `wipe_vec`
zero buffers the caller owns, in a way the optimizer may not elide.

## Base64 (`encoding`)

```rust,ignore
use kernal_api::encoding::{base64_decode, base64_encode_with, Base64Form};

let token = base64_encode_with(Base64Form::UrlSafeNoPad, bytes);
let bytes = base64_decode(text)?; // standard, padded
```

`Base64Form::{Standard, StandardNoPad, UrlSafe, UrlSafeNoPad}` are the four
RFC 4648 forms; `base64_encode` and `base64_decode` are the `Standard` form.
Decoding is strict for the chosen form: a padded form needs canonical padding,
an unpadded form rejects `=`, non-zero trailing bits are rejected, and
whitespace is not skipped.

## Tests

`tests/data/crypto_vectors.rs` checks the RFC 4231, RFC 5869, RFC 7748
(sections 5.2 and 6.1) and RFC 8439 (section 2.8.2) vectors, plus rejection of
tampered input and low-order keys. `tests/data/base64_codec.rs` checks the
RFC 4648 section 10 vectors, strictness, and round-trips of every length in
all four forms. `tests/data/secret_bytes.rs` checks redaction and wiping.

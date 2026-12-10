//! `secret::SecretBytes` / `SecretString`: redacted `Debug` and wiping (#669).

#![cfg(feature = "secret-bytes")]

use kernal_api::secret::{wipe, wipe_vec, SecretBytes, SecretString};

#[test]
fn debug_never_prints_contents() {
    let bytes = SecretBytes::new(b"correct horse".to_vec());
    let rendered = format!("{bytes:?} {:?}", SecretString::new("battery staple".into()));
    assert_eq!(
        rendered,
        "SecretBytes([REDACTED; 13 bytes]) SecretString([REDACTED; 14 bytes])"
    );
    assert_eq!(bytes.expose(), b"correct horse");
}

#[test]
fn containers_and_helpers_behave() {
    let mut secret = SecretBytes::zeroed(4);
    secret.as_mut_bytes().copy_from_slice(b"abcd");
    assert_eq!(secret.clone().expose(), b"abcd");
    assert_eq!(secret.len(), 4);
    assert!(SecretBytes::default().is_empty());
    let mut buffer = *b"key!";
    wipe(&mut buffer);
    assert_eq!(buffer, [0; 4]);
    let mut vec = b"key".to_vec();
    wipe_vec(&mut vec);
    assert!(vec.is_empty());
    let text: SecretBytes = SecretString::new("pw".into()).into();
    assert_eq!(text.expose(), b"pw");
}

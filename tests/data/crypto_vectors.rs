//! Published test vectors for the blessed `crypto` facade (#669): RFC 4231
//! (HMAC-SHA256), RFC 5869 (HKDF-SHA256), RFC 7748 (X25519) and RFC 8439
//! (ChaCha20-Poly1305). Each section compiles under its own feature.

#![cfg(any(
    feature = "crypto",
    feature = "crypto-kdf",
    feature = "crypto-x25519",
    feature = "crypto-aead"
))]

fn hex(text: &str) -> Vec<u8> {
    let text: String = text.split_whitespace().collect();
    assert_eq!(text.len() % 2, 0, "odd hex");
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).expect("hex digit"))
        .collect()
}

#[allow(
    dead_code,
    reason = "only some feature sections need fixed-width vectors"
)]
fn hex32(text: &str) -> [u8; 32] {
    hex(text).try_into().expect("32 bytes")
}

#[cfg(feature = "crypto")]
mod hmac_rfc4231 {
    use super::{hex, hex32};
    use kernal_api::crypto::hmac::Sha256Key;

    fn cases() -> Vec<(Vec<u8>, Vec<u8>, [u8; 32])> {
        vec![
            (
                vec![0x0b; 20],
                b"Hi There".to_vec(),
                hex32("b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"),
            ),
            (
                b"Jefe".to_vec(),
                b"what do ya want for nothing?".to_vec(),
                hex32("5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"),
            ),
            (
                vec![0xaa; 20],
                vec![0xdd; 50],
                hex32("773ea91e36800e46854db8ebd09181a72959098b3ef8c122d9635514ced565fe"),
            ),
            (
                (1..=25).collect(),
                vec![0xcd; 50],
                hex32("82558a389a443c0ea4cc819899f2083a85f0faa3e578f8077a2e3ff46729665b"),
            ),
            (
                vec![0xaa; 131],
                b"Test Using Larger Than Block-Size Key - Hash Key First".to_vec(),
                hex32("60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"),
            ),
            (
                vec![0xaa; 131],
                b"This is a test using a larger than block-size key and a larger than block-size data. The key needs to be hashed before being used by the HMAC algorithm.".to_vec(),
                hex32("9b09ffa71b942fcb27635fbcd5b0e944bfdc63644f0713938a7f51535c3a35e2"),
            ),
        ]
    }

    #[test]
    fn one_shot_incremental_and_verify_match_rfc4231() {
        for (key, data, expected) in cases() {
            let key = Sha256Key::new(&key);
            assert_eq!(key.sign(&data), expected);
            let mut mac = key.context();
            for chunk in data.chunks(7) {
                mac.update(chunk);
            }
            assert_eq!(mac.clone().finalize(), expected);
            assert!(mac.clone().verify(&expected));
            assert!(key.verify(&data, &expected));
            let mut wrong = expected;
            wrong[31] ^= 1;
            assert!(!key.verify(&data, &wrong));
            assert!(!mac.verify(&wrong));
        }
    }

    #[test]
    fn truncated_tag_rfc4231_case5_is_the_tag_prefix() {
        let key = Sha256Key::new(&[0x0c; 20]);
        let truncated = hex("a3b6167473100ee06e0c796c2955552b");
        assert_eq!(
            &key.sign(b"Test With Truncation")[..16],
            truncated.as_slice()
        );
    }

    #[test]
    fn debug_is_redacted() {
        assert_eq!(
            format!("{:?}", Sha256Key::new(b"k").context()),
            "Sha256Context([REDACTED])"
        );
    }
}

#[cfg(feature = "crypto-kdf")]
mod hkdf_rfc5869 {
    use super::hex;
    use kernal_api::crypto::kdf::{hkdf_sha256, HkdfSha256, HKDF_SHA256_MAX_OUTPUT};
    use kernal_api::crypto::CryptoError;

    #[test]
    fn matches_rfc5869_sha256_cases() {
        let cases = [
            (
                hex("0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b"),
                hex("000102030405060708090a0b0c"),
                hex("f0f1f2f3f4f5f6f7f8f9"),
                hex("3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865"),
            ),
            (
                (0x00..=0x4f).collect(),
                (0x60..=0xaf).collect(),
                (0xb0..=0xff).collect(),
                hex("b11e398dc80327a1c8e7f78c596a49344f012eda2d4efad8a050cc4c19afa97c59045a99cac7827271cb41c65e590e09da3275600c2f09b8367793a9aca3db71cc30c58179ec3e87c14c01d5c1f3434f1d87"),
            ),
            (
                hex("0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b"),
                Vec::new(),
                Vec::new(),
                hex("8da4e775a563c18f715f802a063c5a31b8a11f5c5ee1879ec3454e5f3c738d2d9d201395faa4b61a96c8"),
            ),
        ];
        for (ikm, salt, info, okm) in cases {
            let mut out = vec![0; okm.len()];
            hkdf_sha256(&salt, &ikm, &info, &mut out).expect("expand");
            assert_eq!(out, okm);
            let mut again = vec![0; okm.len()];
            HkdfSha256::new(&salt, &ikm)
                .expand(&info, &mut again)
                .expect("expand");
            assert_eq!(again, okm);
        }
    }

    #[test]
    fn output_limit_is_enforced() {
        let prk = HkdfSha256::new(b"salt", b"ikm");
        let mut max = vec![0; HKDF_SHA256_MAX_OUTPUT];
        prk.expand(b"", &mut max).expect("maximum output");
        let mut over = vec![7; HKDF_SHA256_MAX_OUTPUT + 1];
        assert_eq!(prk.expand(b"", &mut over), Err(CryptoError::InvalidLength));
        assert!(over.iter().all(|&byte| byte == 7));
        assert_eq!(format!("{prk:?}"), "HkdfSha256([REDACTED])");
    }
}

#[cfg(feature = "crypto-x25519")]
mod x25519_rfc7748 {
    use super::hex32;
    use kernal_api::crypto::x25519::{X25519EphemeralSecret, X25519PublicKey, X25519StaticSecret};
    use kernal_api::crypto::CryptoError;

    #[test]
    fn scalar_multiplication_vectors_section_5_2() {
        let cases = [
            (
                "a546e36bf0527c9d3b16154b82465edd62144c0ac1fc5a18506a2244ba449ac4",
                "e6db6867583030db3594c1a424b15f7c726624ec26b3353b10a903a6d0ab1c4c",
                "c3da55379de9c6908e94ea4df28d084f32eccf03491c71f754b4075577a28552",
            ),
            (
                "4b66e9d4d1b4673c5ad22691957d6af5c11b6421e0ea01d42ca4169e7918ba0d",
                "e5210f12786811d3f4b7959d0538ae2c31dbe7106fc03c3efc4cd549c715a493",
                "95cbde9476e8907d7aade45cb4b873f88b595a68799fa152e6f8f7647aac7957",
            ),
        ];
        for (scalar, u, out) in cases {
            let secret = X25519StaticSecret::from_bytes(hex32(scalar));
            let shared = secret
                .diffie_hellman(&X25519PublicKey::from_bytes(hex32(u)))
                .expect("contributory");
            assert_eq!(shared.expose(), &hex32(out));
        }
    }

    #[test]
    fn one_iteration_of_the_ladder_section_5_2() {
        let mut nine = [0_u8; 32];
        nine[0] = 9;
        let shared = X25519StaticSecret::from_bytes(nine)
            .diffie_hellman(&X25519PublicKey::from_bytes(nine))
            .expect("contributory");
        assert_eq!(
            shared.expose(),
            &hex32("422c8e7a6227d7bca1350b3e2bb7279f7897b87bb6854b783c60e80311ae3079")
        );
    }

    #[test]
    fn diffie_hellman_section_6_1() {
        let alice = X25519StaticSecret::from_bytes(hex32(
            "77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a",
        ));
        let bob = X25519StaticSecret::from_bytes(hex32(
            "5dab087e624a8a4b79e17f8b83800ee66f3bb1292618b6fd1c2f8b27ff88e0eb",
        ));
        assert_eq!(
            alice.public_key().to_bytes(),
            hex32("8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a")
        );
        assert_eq!(
            bob.public_key().to_bytes(),
            hex32("de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f")
        );
        let expected = hex32("4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742");
        assert_eq!(
            alice.diffie_hellman(&bob.public_key()).unwrap().expose(),
            &expected
        );
        assert_eq!(
            bob.diffie_hellman(&alice.public_key()).unwrap().expose(),
            &expected
        );
    }

    #[test]
    fn ephemeral_agreement_and_low_order_rejection() {
        let ours = X25519EphemeralSecret::generate().expect("entropy");
        let theirs = X25519StaticSecret::generate().expect("entropy");
        let our_public = ours.public_key();
        let a = ours.diffie_hellman(&theirs.public_key()).expect("agree");
        let b = theirs.diffie_hellman(&our_public).expect("agree");
        assert_eq!(a.expose(), b.expose());
        assert_eq!(
            theirs
                .diffie_hellman(&X25519PublicKey::from_bytes([0; 32]))
                .map(|_| ()),
            Err(CryptoError::NonContributory)
        );
        assert_eq!(format!("{a:?}"), "X25519SharedSecret([REDACTED])");
        assert_eq!(format!("{theirs:?}"), "X25519StaticSecret([REDACTED])");
    }
}

#[cfg(feature = "crypto-aead")]
mod chacha20poly1305_rfc8439 {
    use super::hex;
    use kernal_api::crypto::aead::{
        chacha20poly1305_open, chacha20poly1305_seal, ChaCha20Poly1305,
    };
    use kernal_api::crypto::CryptoError;

    const PLAINTEXT: &[u8] = b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.";

    fn key() -> [u8; 32] {
        std::array::from_fn(|i| 0x80 + i as u8)
    }

    fn nonce() -> [u8; 12] {
        hex("070000004041424344454647").try_into().unwrap()
    }

    #[test]
    fn section_2_8_2_seal_and_open() {
        let aad = hex("50515253c0c1c2c3c4c5c6c7");
        let mut expected = hex(
            "d31a8d34648e60db7b86afbc53ef7ec2a4aded51296e08fea9e2b5a736ee62d6
             3dbea45e8ca9671282fafb69da92728b1a71de0a9e060b2905d6a5b67ecd3b36
             92ddbd7f2d778b8c9803aee328091b58fab324e4fad675945585808b4831d7bc
             3ff4def08e4b7a9de576d26586cec64b6116",
        );
        expected.extend(hex("1ae10b594f09e26a7e902ecbd0600691"));
        let sealed = chacha20poly1305_seal(&key(), &nonce(), &aad, PLAINTEXT).expect("seal");
        assert_eq!(sealed, expected);
        let opened = chacha20poly1305_open(&key(), &nonce(), &aad, &sealed).expect("open");
        assert_eq!(opened.expose(), PLAINTEXT);
    }

    #[test]
    fn tampering_fails_authentication() {
        let cipher = ChaCha20Poly1305::new(&key());
        let sealed = cipher.seal(&nonce(), b"aad", b"payload").expect("seal");
        let mut flipped = sealed.clone();
        flipped[0] ^= 1;
        let mut other_nonce = nonce();
        other_nonce[11] ^= 1;
        for result in [
            cipher.open(&nonce(), b"aad", &flipped),
            cipher.open(&nonce(), b"AAD", &sealed),
            cipher.open(&other_nonce, b"aad", &sealed),
            cipher.open(&nonce(), b"aad", &sealed[..sealed.len() - 1]),
            cipher.open(&nonce(), b"aad", &[]),
        ] {
            assert_eq!(result.map(|_| ()), Err(CryptoError::AuthenticationFailed));
        }
        assert_eq!(
            cipher.open(&nonce(), b"aad", &sealed).unwrap().expose(),
            b"payload"
        );
        assert_eq!(format!("{cipher:?}"), "ChaCha20Poly1305([REDACTED])");
    }
}

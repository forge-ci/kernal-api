//! `encoding::Base64`: RFC 4648 section 10 vectors, alphabet and padding
//! strictness, and round-trips in all four forms (#669).

#![cfg(feature = "encoding-base64")]

use kernal_api::encoding::{Base64, Base64DecodeError};

const FORMS: [Base64; 4] = [
    Base64::STANDARD,
    Base64::STANDARD_NO_PAD,
    Base64::URL_SAFE,
    Base64::URL_SAFE_NO_PAD,
];

#[test]
fn rfc4648_section_10_vectors() {
    for (plain, padded) in [
        ("", ""),
        ("f", "Zg=="),
        ("fo", "Zm8="),
        ("foo", "Zm9v"),
        ("foob", "Zm9vYg=="),
        ("fooba", "Zm9vYmE="),
        ("foobar", "Zm9vYmFy"),
    ] {
        let unpadded = padded.trim_end_matches('=');
        assert_eq!(Base64::STANDARD.encode(plain), padded);
        assert_eq!(Base64::URL_SAFE.encode(plain), padded);
        assert_eq!(Base64::STANDARD_NO_PAD.encode(plain), unpadded);
        assert_eq!(Base64::URL_SAFE_NO_PAD.encode(plain), unpadded);
        assert_eq!(Base64::STANDARD.decode(padded).unwrap(), plain.as_bytes());
        assert_eq!(
            Base64::URL_SAFE_NO_PAD.decode(unpadded).unwrap(),
            plain.as_bytes()
        );
    }
}

#[test]
fn alphabets_differ_only_in_62_and_63() {
    let bytes = [0xfb, 0xff, 0xbf];
    assert_eq!(Base64::STANDARD.encode(bytes), "+/+/");
    assert_eq!(Base64::URL_SAFE.encode(bytes), "-_-_");
    assert_eq!(Base64::STANDARD.encode([0xfb, 0xff]), "+/8=");
    assert_eq!(Base64::URL_SAFE_NO_PAD.encode([0xfb, 0xff]), "-_8");
    assert!(matches!(
        Base64::STANDARD.decode("-_-_"),
        Err(Base64DecodeError::InvalidByte {
            offset: 0,
            byte: b'-'
        })
    ));
    assert!(Base64::URL_SAFE.decode("+/+/").is_err());
}

#[test]
fn padding_is_strict_for_the_chosen_form() {
    assert_eq!(
        Base64::STANDARD.decode("Zg"),
        Err(Base64DecodeError::InvalidPadding)
    );
    assert!(Base64::STANDARD_NO_PAD.decode("Zg==").is_err());
    assert!(
        Base64::STANDARD.decode("Zh==").is_err(),
        "non-zero trailing bits"
    );
    assert!(Base64::STANDARD.decode("Z").is_err());
    assert!(
        Base64::STANDARD.decode("Zm9v\n").is_err(),
        "whitespace is not skipped"
    );
}

#[test]
fn every_form_round_trips_every_length() {
    for length in 0..=96_usize {
        let bytes: Vec<u8> = (0..length).map(|i| (i * 37 + 11) as u8).collect();
        for form in FORMS {
            let text = form.encode(&bytes);
            assert_eq!(
                form.decode(&text).unwrap(),
                bytes,
                "{form:?} length {length}"
            );
            let mut appended = String::from(">");
            form.encode_to_string(&bytes, &mut appended);
            assert_eq!(&appended[1..], text);
            let mut out = vec![1];
            form.decode_to_vec(&text, &mut out).unwrap();
            assert_eq!(&out[1..], bytes.as_slice());
        }
    }
}

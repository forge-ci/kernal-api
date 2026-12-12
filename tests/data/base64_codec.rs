//! `encoding` Base64: RFC 4648 section 10 vectors, alphabet and padding
//! strictness, and round-trips in all four forms (#669).

#![cfg(feature = "encoding")]

use kernal_api::encoding::{
    base64_decode, base64_decode_with, base64_encode, base64_encode_with, Base64Form,
};

const FORMS: [Base64Form; 4] = [
    Base64Form::Standard,
    Base64Form::StandardNoPad,
    Base64Form::UrlSafe,
    Base64Form::UrlSafeNoPad,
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
        let bytes = plain.as_bytes();
        assert_eq!(base64_encode(bytes), padded);
        assert_eq!(base64_encode_with(Base64Form::Standard, bytes), padded);
        assert_eq!(base64_encode_with(Base64Form::UrlSafe, bytes), padded);
        assert_eq!(
            base64_encode_with(Base64Form::StandardNoPad, bytes),
            unpadded
        );
        assert_eq!(
            base64_encode_with(Base64Form::UrlSafeNoPad, bytes),
            unpadded
        );
        assert_eq!(base64_decode(padded).unwrap(), bytes);
        assert_eq!(
            base64_decode_with(Base64Form::UrlSafeNoPad, unpadded).unwrap(),
            bytes
        );
    }
}

#[test]
fn alphabets_differ_only_in_62_and_63() {
    let bytes = [0xfb, 0xff, 0xbf];
    assert_eq!(base64_encode_with(Base64Form::Standard, &bytes), "+/+/");
    assert_eq!(base64_encode_with(Base64Form::UrlSafe, &bytes), "-_-_");
    assert_eq!(
        base64_encode_with(Base64Form::UrlSafeNoPad, &[0xfb, 0xff]),
        "-_8"
    );
    assert!(base64_decode_with(Base64Form::Standard, "-_-_").is_err());
    assert!(base64_decode_with(Base64Form::UrlSafe, "+/+/").is_err());
}

#[test]
fn padding_is_strict_for_the_chosen_form() {
    assert!(base64_decode_with(Base64Form::Standard, "Zg").is_err());
    assert!(base64_decode_with(Base64Form::StandardNoPad, "Zg==").is_err());
    assert!(base64_decode_with(Base64Form::UrlSafeNoPad, "Zg").is_ok());
    assert!(
        base64_decode_with(Base64Form::Standard, "Zh==").is_err(),
        "trailing bits"
    );
    assert!(
        base64_decode_with(Base64Form::Standard, "Zm9v\n").is_err(),
        "whitespace"
    );
}

#[test]
fn every_form_round_trips_every_length() {
    for length in 0..=96_usize {
        let bytes: Vec<u8> = (0..length).map(|i| (i * 37 + 11) as u8).collect();
        for form in FORMS {
            let text = base64_encode_with(form, &bytes);
            assert_eq!(
                base64_decode_with(form, &text).unwrap(),
                bytes,
                "{form:?} {length}"
            );
        }
    }
}

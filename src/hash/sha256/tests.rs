//! Both compression paths, each forced, against reference digests (#775).

use super::*;

/// The hardware path alone: the scalar fallback must not stand in for it.
fn hardware(state: &mut [u32; 8], blocks: &[[u8; 64]]) {
    assert!(crate::host_sha256_compress_accelerated(state, blocks));
}

/// The scalar fallback always, plus the hardware path where the CPU has one.
fn paths() -> Vec<(&'static str, Compress)> {
    let mut paths: Vec<(&'static str, Compress)> = vec![("scalar", compress_scalar)];
    if crate::host_sha256_compress_accelerated(&mut [0; 8], &[]) {
        paths.push(("hardware", hardware));
    }
    paths
}

/// Hash `bytes`, cut into the repeating chunk lengths in `splits`.
fn digest(compress: Compress, bytes: &[u8], splits: &[usize]) -> String {
    let mut hasher = Sha256Hasher::new();
    let mut rest = bytes;
    for &split in splits.iter().cycle() {
        if rest.is_empty() {
            break;
        }
        let (head, tail) = rest.split_at(split.min(rest.len()));
        hasher.update_with(head, compress);
        rest = tail;
    }
    hasher.finalize_with(compress).to_hex()
}

#[test]
fn nist_vectors_on_every_path() {
    let million = vec![b'a'; 1_000_000];
    let vectors: [(&[u8], &str); 5] = [
        (
            b"",
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        ),
        (
            b"abc",
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        ),
        (
            b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq",
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
        ),
        (
            b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmn\
              hijklmnoijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu",
            "cf5b16a778af8380036ce59e7b0492370b249b11e8f07a51afac45037afee9d1",
        ),
        (
            &million,
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0",
        ),
    ];
    for (name, compress) in paths() {
        for (message, expected) in vectors {
            let actual = digest(compress, message, &[usize::MAX]);
            assert_eq!(actual, expected, "{name}, {} bytes", message.len());
        }
    }
}

#[test]
fn block_boundary_lengths_in_uneven_chunks_on_every_path() {
    // SHA-256 of the bytes `i % 251`, from Python's `hashlib`.
    let vectors = [
        (
            0,
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        ),
        (
            1,
            "6e340b9cffb37a989ca544e6bb780a2c78901d3fb33738768511a30617afa01d",
        ),
        (
            55,
            "463eb28e72f82e0a96c0a4cc53690c571281131f672aa229e0d45ae59b598b59",
        ),
        (
            56,
            "da2ae4d6b36748f2a318f23e7ab1dfdf45acdc9d049bd80e59de82a60895f562",
        ),
        (
            63,
            "29af2686fd53374a36b0846694cc342177e428d1647515f078784d69cdb9e488",
        ),
        (
            64,
            "fdeab9acf3710362bd2658cdc9a29e8f9c757fcf9811603a8c447cd1d9151108",
        ),
        (
            65,
            "4bfd2c8b6f1eec7a2afeb48b934ee4b2694182027e6d0fc075074f2fabb31781",
        ),
        (
            119,
            "da18797ed7c3a777f0847f429724a2d8cd5138e6ed2895c3fa1a6d39d18f7ec6",
        ),
        (
            120,
            "f52b23db1fbb6ded89ef42a23ce0c8922c45f25c50b568a93bf1c075420bbb7c",
        ),
        (
            127,
            "92ca0fa6651ee2f97b884b7246a562fa71250fedefe5ebf270d31c546bfea976",
        ),
        (
            128,
            "471fb943aa23c511f6f72f8d1652d9c880cfa392ad80503120547703e56a2be5",
        ),
        (
            129,
            "5099c6a56203f9687f7d33f4bfdf576d31dc91f6b695ecea38b2770c87631135",
        ),
        (
            1000,
            "4e4c294b331f7a2099a379bec34b9f9fc03dc46ab465d998f4d683da53487e6d",
        ),
    ];
    let splits: [&[usize]; 5] = [&[usize::MAX], &[1], &[63, 1, 65], &[7, 128, 3], &[64]];
    for (name, compress) in paths() {
        for (length, expected) in vectors {
            let message: Vec<u8> = (0..length).map(|i| (i % 251) as u8).collect();
            for split in splits {
                let actual = digest(compress, &message, split);
                assert_eq!(actual, expected, "{name}, {length} bytes, {split:?}");
            }
        }
    }
}

#[test]
fn random_inputs_agree_across_paths_and_chunkings() {
    // xorshift64 with a fixed seed: reproducible without a dev-dependency.
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for case in 0..500 {
        let length = (next() % 2048) as usize;
        // Start at a random offset so the hardware loads are often unaligned.
        let offset = (next() % 16) as usize;
        let buffer: Vec<u8> = (0..offset + length).map(|_| next() as u8).collect();
        let message = &buffer[offset..];
        let splits = [1 + (next() % 200) as usize, 1 + (next() % 70) as usize];
        let expected = digest(compress_scalar, message, &[usize::MAX]);
        assert_eq!(sha256_bytes(message).to_hex(), expected, "case {case}");
        for (name, compress) in paths() {
            let actual = digest(compress, message, &splits);
            assert_eq!(actual, expected, "{name}, case {case}, {length} bytes");
        }
    }
}

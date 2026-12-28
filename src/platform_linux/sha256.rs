//! Hardware SHA-256 block compression for `crate::hash` (#775).
//!
//! Arch dispatch may only live in the concrete host trees
//! (docs/platform-boundary.md), so this file is carried identically by all
//! three; the `copies_stay_identical` test below keeps it that way.
//!
//! The kernels are `asm!` blocks rather than `std::arch` intrinsics so that
//! their speed does not depend on the optimizer inlining them: dependents
//! build this crate at opt-level 0 or 1.

/// Compress `blocks` into `state` with the CPU's SHA-256 instructions.
///
/// Returns `false`, leaving `state` untouched, when this CPU has none. The
/// feature probes are cached by `std`.
pub(crate) fn compress_accelerated(state: &mut [u32; 8], blocks: &[[u8; 64]]) -> bool {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("sha")
        && std::arch::is_x86_feature_detected!("sse2")
        && std::arch::is_x86_feature_detected!("ssse3")
        && std::arch::is_x86_feature_detected!("sse4.1")
    {
        // SAFETY: every feature `compress_sha_ni` enables was just detected.
        unsafe { compress_sha_ni(state, blocks) };
        return true;
    }
    #[cfg(target_arch = "aarch64")]
    if std::arch::is_aarch64_feature_detected!("sha2") {
        // SAFETY: the feature `compress_sha2` enables was just detected.
        unsafe { compress_sha2(state, blocks) };
        return true;
    }
    let _ = (state, blocks);
    false
}

/// Load message words `$at..$at + 16` into `$m`, big-endian.
#[cfg(target_arch = "x86_64")]
macro_rules! ni_load {
    ($m:literal, $at:literal) => {
        concat!(
            "movdqu ",
            $m,
            ", [{data} + ",
            $at,
            "]\n",
            "pshufb ",
            $m,
            ", {mask}"
        )
    };
}

/// Four rounds on the schedule words in `$cur`, constants at byte `$k`.
/// `sha256rnds2` takes the round message in xmm0 implicitly.
#[cfg(target_arch = "x86_64")]
macro_rules! ni_rounds {
    ($cur:literal, $k:literal) => {
        ni_rounds!($cur, $k, "")
    };
    ($cur:literal, $k:literal, $between:expr) => {
        concat!(
            "movdqa xmm0, ",
            $cur,
            "\n",
            "paddd xmm0, [{k} + ",
            $k,
            "]\n",
            "sha256rnds2 {cdgh}, {abef}\n",
            $between,
            "pshufd xmm0, xmm0, 0x0E\n",
            "sha256rnds2 {abef}, {cdgh}",
        )
    };
}

/// Complete the four schedule words following `$cur` into `$next`.
#[cfg(target_arch = "x86_64")]
macro_rules! ni_msg2 {
    ($cur:literal, $prev:literal, $next:literal) => {
        concat!(
            "movdqa {tmp}, ",
            $cur,
            "\n",
            "palignr {tmp}, ",
            $prev,
            ", 4\n",
            "paddd ",
            $next,
            ", {tmp}\n",
            "sha256msg2 ",
            $next,
            ", ",
            $cur,
            "\n",
        )
    };
}

/// Start the schedule words that will replace `$prev`.
#[cfg(target_arch = "x86_64")]
macro_rules! ni_msg1 {
    ($prev:literal, $cur:literal) => {
        concat!("sha256msg1 ", $prev, ", ", $cur)
    };
}

/// Four rounds on `$m0`, extending the schedule when the three other registers
/// are named.
#[cfg(target_arch = "aarch64")]
macro_rules! arm_rounds {
    ($m0:literal) => {
        concat!(
            "ld1 {{{t:v}.4s}}, [{k}], #16\n",
            "add {t:v}.4s, {t:v}.4s, {",
            $m0,
            ":v}.4s\n",
            "mov {prev:v}.16b, {abcd:v}.16b\n",
            "sha256h {abcd:q}, {efgh:q}, {t:v}.4s\n",
            "sha256h2 {efgh:q}, {prev:q}, {t:v}.4s",
        )
    };
    ($m0:literal, $m1:literal, $m2:literal, $m3:literal) => {
        concat!(
            arm_rounds!($m0),
            "\n",
            "sha256su0 {",
            $m0,
            ":v}.4s, {",
            $m1,
            ":v}.4s\n",
            "sha256su1 {",
            $m0,
            ":v}.4s, {",
            $m2,
            ":v}.4s, {",
            $m3,
            ":v}.4s",
        )
    };
}

/// FIPS 180-4 round constants, aligned for use as a vector memory operand.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
#[repr(C, align(16))]
struct RoundConstants([u32; 64]);

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
static K: RoundConstants = RoundConstants([
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
]);

/// # Safety
///
/// The CPU must support SHA-NI, SSE2, SSSE3 and SSE4.1.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sha,sse2,ssse3,sse4.1")]
unsafe fn compress_sha_ni(state: &mut [u32; 8], blocks: &[[u8; 64]]) {
    if blocks.is_empty() {
        return;
    }
    /// `pshufb` control that byte-swaps each 32-bit message word.
    #[repr(C, align(16))]
    struct ByteSwap([u8; 16]);
    static BYTE_SWAP: ByteSwap = ByteSwap([3, 2, 1, 0, 7, 6, 5, 4, 11, 10, 9, 8, 15, 14, 13, 12]);

    // SAFETY: `state` is 32 readable and writable bytes; `data` walks exactly
    // `blocks.len() * 64` initialised bytes (`blocks` is non-empty, so the
    // loop count is never zero); `k` points at 256 bytes of 16-byte aligned
    // constants. Every clobbered register is declared and the stack is unused.
    unsafe {
        std::arch::asm!(
            // state words {a,b,c,d},{e,f,g,h} -> the ABEF / CDGH layout
            "movdqu {tmp}, [{state}]",
            "movdqu {cdgh}, [{state} + 16]",
            "pshufd {tmp}, {tmp}, 0xB1",
            "pshufd {cdgh}, {cdgh}, 0x1B",
            "movdqa {abef}, {tmp}",
            "palignr {abef}, {cdgh}, 8",
            "pblendw {cdgh}, {tmp}, 0xF0",
            "movdqa {mask}, [{swap}]",
            "2:",
            "movdqa {abef_in}, {abef}",
            "movdqa {cdgh_in}, {cdgh}",
            ni_load!("{m0}", 0),
            ni_rounds!("{m0}", 0),
            ni_load!("{m1}", 16),
            ni_rounds!("{m1}", 16),
            ni_msg1!("{m0}", "{m1}"),
            ni_load!("{m2}", 32),
            ni_rounds!("{m2}", 32),
            ni_msg1!("{m1}", "{m2}"),
            ni_load!("{m3}", 48),
            ni_rounds!("{m3}", 48, ni_msg2!("{m3}", "{m2}", "{m0}")),
            ni_msg1!("{m2}", "{m3}"),
            ni_rounds!("{m0}", 64, ni_msg2!("{m0}", "{m3}", "{m1}")),
            ni_msg1!("{m3}", "{m0}"),
            ni_rounds!("{m1}", 80, ni_msg2!("{m1}", "{m0}", "{m2}")),
            ni_msg1!("{m0}", "{m1}"),
            ni_rounds!("{m2}", 96, ni_msg2!("{m2}", "{m1}", "{m3}")),
            ni_msg1!("{m1}", "{m2}"),
            ni_rounds!("{m3}", 112, ni_msg2!("{m3}", "{m2}", "{m0}")),
            ni_msg1!("{m2}", "{m3}"),
            ni_rounds!("{m0}", 128, ni_msg2!("{m0}", "{m3}", "{m1}")),
            ni_msg1!("{m3}", "{m0}"),
            ni_rounds!("{m1}", 144, ni_msg2!("{m1}", "{m0}", "{m2}")),
            ni_msg1!("{m0}", "{m1}"),
            ni_rounds!("{m2}", 160, ni_msg2!("{m2}", "{m1}", "{m3}")),
            ni_msg1!("{m1}", "{m2}"),
            ni_rounds!("{m3}", 176, ni_msg2!("{m3}", "{m2}", "{m0}")),
            ni_msg1!("{m2}", "{m3}"),
            ni_rounds!("{m0}", 192, ni_msg2!("{m0}", "{m3}", "{m1}")),
            ni_msg1!("{m3}", "{m0}"),
            ni_rounds!("{m1}", 208, ni_msg2!("{m1}", "{m0}", "{m2}")),
            ni_rounds!("{m2}", 224, ni_msg2!("{m2}", "{m1}", "{m3}")),
            ni_rounds!("{m3}", 240),
            "paddd {abef}, {abef_in}",
            "paddd {cdgh}, {cdgh_in}",
            "add {data}, 64",
            "dec {count}",
            "jnz 2b",
            // back to {a,b,c,d},{e,f,g,h}
            "pshufd {tmp}, {abef}, 0x1B",
            "pshufd {cdgh}, {cdgh}, 0xB1",
            "movdqa {abef}, {tmp}",
            "pblendw {abef}, {cdgh}, 0xF0",
            "palignr {cdgh}, {tmp}, 8",
            "movdqu [{state}], {abef}",
            "movdqu [{state} + 16], {cdgh}",
            state = in(reg) state.as_mut_ptr(),
            data = inout(reg) blocks.as_ptr() => _,
            count = inout(reg) blocks.len() => _,
            k = in(reg) K.0.as_ptr(),
            swap = in(reg) BYTE_SWAP.0.as_ptr(),
            abef = out(xmm_reg) _,
            cdgh = out(xmm_reg) _,
            abef_in = out(xmm_reg) _,
            cdgh_in = out(xmm_reg) _,
            m0 = out(xmm_reg) _,
            m1 = out(xmm_reg) _,
            m2 = out(xmm_reg) _,
            m3 = out(xmm_reg) _,
            tmp = out(xmm_reg) _,
            mask = out(xmm_reg) _,
            // `sha256rnds2` takes the round message in xmm0 implicitly.
            out("xmm0") _,
            options(nostack),
        );
    }
}

/// # Safety
///
/// The CPU must support the AArch64 SHA2 extension.
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "sha2")]
unsafe fn compress_sha2(state: &mut [u32; 8], blocks: &[[u8; 64]]) {
    if blocks.is_empty() {
        return;
    }
    // SAFETY: `state` is 32 readable and writable bytes; `data` walks exactly
    // `blocks.len() * 64` initialised bytes (`blocks` is non-empty, so the
    // loop count is never zero); `k` is rewound after reading its 256 bytes.
    // Every clobbered register is declared and the stack is unused.
    unsafe {
        std::arch::asm!(
            "ld1 {{{abcd:v}.4s, {efgh:v}.4s}}, [{state}]",
            "2:",
            "ld1 {{{m0:v}.16b}}, [{data}], #16",
            "ld1 {{{m1:v}.16b}}, [{data}], #16",
            "ld1 {{{m2:v}.16b}}, [{data}], #16",
            "ld1 {{{m3:v}.16b}}, [{data}], #16",
            "rev32 {m0:v}.16b, {m0:v}.16b",
            "rev32 {m1:v}.16b, {m1:v}.16b",
            "rev32 {m2:v}.16b, {m2:v}.16b",
            "rev32 {m3:v}.16b, {m3:v}.16b",
            "mov {abcd_in:v}.16b, {abcd:v}.16b",
            "mov {efgh_in:v}.16b, {efgh:v}.16b",
            arm_rounds!("m0", "m1", "m2", "m3"),
            arm_rounds!("m1", "m2", "m3", "m0"),
            arm_rounds!("m2", "m3", "m0", "m1"),
            arm_rounds!("m3", "m0", "m1", "m2"),
            arm_rounds!("m0", "m1", "m2", "m3"),
            arm_rounds!("m1", "m2", "m3", "m0"),
            arm_rounds!("m2", "m3", "m0", "m1"),
            arm_rounds!("m3", "m0", "m1", "m2"),
            arm_rounds!("m0", "m1", "m2", "m3"),
            arm_rounds!("m1", "m2", "m3", "m0"),
            arm_rounds!("m2", "m3", "m0", "m1"),
            arm_rounds!("m3", "m0", "m1", "m2"),
            arm_rounds!("m0"),
            arm_rounds!("m1"),
            arm_rounds!("m2"),
            arm_rounds!("m3"),
            "add {abcd:v}.4s, {abcd:v}.4s, {abcd_in:v}.4s",
            "add {efgh:v}.4s, {efgh:v}.4s, {efgh_in:v}.4s",
            "sub {k}, {k}, #256",
            "subs {count}, {count}, #1",
            "b.ne 2b",
            "st1 {{{abcd:v}.4s, {efgh:v}.4s}}, [{state}]",
            state = in(reg) state.as_mut_ptr(),
            data = inout(reg) blocks.as_ptr() => _,
            count = inout(reg) blocks.len() => _,
            k = inout(reg) K.0.as_ptr() => _,
            abcd = out(vreg) _,
            efgh = out(vreg) _,
            abcd_in = out(vreg) _,
            efgh_in = out(vreg) _,
            m0 = out(vreg) _,
            m1 = out(vreg) _,
            m2 = out(vreg) _,
            m3 = out(vreg) _,
            t = out(vreg) _,
            prev = out(vreg) _,
            options(nostack),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hardware_is_used_whenever_the_cpu_has_it() {
        #[cfg(target_arch = "x86_64")]
        let supported = std::arch::is_x86_feature_detected!("sha");
        #[cfg(target_arch = "aarch64")]
        let supported = std::arch::is_aarch64_feature_detected!("sha2");
        #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
        let supported = false;
        assert_eq!(compress_accelerated(&mut [0; 8], &[[0; 64]]), supported);
    }

    #[test]
    fn copies_stay_identical() {
        let linux = include_str!("../platform_linux/sha256.rs");
        assert_eq!(linux, include_str!("../platform_macos/sha256.rs"));
        assert_eq!(linux, include_str!("../platform_win/sha256.rs"));
    }
}

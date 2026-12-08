//! Bounded text comparison without application-specific normalization or ranking.

/// Maximum UTF-8 bytes in either argument to [`name_similarity`].
pub const MAX_SIMILARITY_INPUT_BYTES: usize = 4096;
/// Maximum product of the two Unicode scalar counts.
pub const MAX_SIMILARITY_WORK: usize = 1_048_576;

/// Resource rejection before invoking the private scoring implementation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SimilarityError {
    #[error("similarity input exceeds the byte limit")]
    InputTooLarge,
    #[error("similarity comparison exceeds the work limit")]
    WorkLimitExceeded,
}

/// Score two names using Jaro-Winkler similarity, from 0 (unrelated) to 1 (equal).
///
/// Operates on Unicode scalar values, not bytes or grapheme clusters. It performs
/// no case folding or Unicode normalization. Both empty inputs score 1; exactly
/// one empty input scores 0. Callers own candidate selection and tie policy.
///
/// Both byte limits and the scalar-count product limit are checked before the
/// backend allocates matching flags or scores, including for equal inputs.
/// This bounds quadratic comparison work and linear scratch storage, not elapsed
/// time. This synchronous CPU operation has no cancellation or runtime dependency.
pub fn name_similarity(left: &str, right: &str) -> Result<f64, SimilarityError> {
    if left.len() > MAX_SIMILARITY_INPUT_BYTES || right.len() > MAX_SIMILARITY_INPUT_BYTES {
        return Err(SimilarityError::InputTooLarge);
    }
    // Byte limits also bound scalar counts, so this product cannot overflow.
    if left.chars().count() * right.chars().count() > MAX_SIMILARITY_WORK {
        return Err(SimilarityError::WorkLimitExceeded);
    }
    Ok(jaro_winkler(left, right))
}

fn jaro(left: &str, right: &str) -> f64 {
    let a: Vec<char> = left.chars().collect();
    let b: Vec<char> = right.chars().collect();
    let a_len = a.len();
    let b_len = b.len();
    if a_len == 0 && b_len == 0 {
        return 1.0;
    }
    if a_len == 0 || b_len == 0 {
        return 0.0;
    }
    let search_range = (a_len.max(b_len) / 2).saturating_sub(1);
    let mut b_consumed = vec![false; b_len];
    let mut a_matches = Vec::new();
    let mut b_matches = Vec::new();
    for (i, &ca) in a.iter().enumerate() {
        let low = i.saturating_sub(search_range);
        let high = (i + search_range + 1).min(b_len);
        if low >= high {
            continue;
        }
        for (j, consumed) in b_consumed[low..high].iter_mut().enumerate() {
            let b_idx = low + j;
            if !*consumed && b[b_idx] == ca {
                *consumed = true;
                a_matches.push(ca);
                b_matches.push((b_idx, b[b_idx]));
                break;
            }
        }
    }
    let matches = a_matches.len();
    if matches == 0 {
        return 0.0;
    }
    b_matches.sort_unstable_by_key(|&(idx, _)| idx);
    let transpositions = a_matches
        .iter()
        .zip(b_matches.iter())
        .filter(|(&ca, &(_, cb))| ca != cb)
        .count();
    let m = matches as f64;
    (m / a_len as f64 + m / b_len as f64 + (m - (transpositions as f64) / 2.0) / m) / 3.0
}

fn jaro_winkler(left: &str, right: &str) -> f64 {
    let jaro_distance = jaro(left, right);
    let prefix_length = left
        .chars()
        .zip(right.chars())
        .take(4)
        .take_while(|(a, b)| a == b)
        .count();
    let mut winkler = jaro_distance;
    if jaro_distance > 0.7 {
        winkler += 0.1 * prefix_length as f64 * (1.0 - jaro_distance);
    }
    winkler.min(1.0)
}

#[cfg(test)]
mod error_message_tests {
    use super::SimilarityError;

    #[test]
    fn messages_remain_stable() {
        assert_eq!(
            SimilarityError::InputTooLarge.to_string(),
            "similarity input exceeds the byte limit"
        );
        assert_eq!(
            SimilarityError::WorkLimitExceeded.to_string(),
            "similarity comparison exceeds the work limit"
        );
    }
}

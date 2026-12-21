#[inline]
pub(crate) fn eq_ascii_ci(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(&x, &y)| x.eq_ignore_ascii_case(&y))
}

#[inline]
pub(crate) fn starts_with_ascii_ci(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.len() >= needle.len()
        && haystack[..needle.len()]
            .iter()
            .zip(needle)
            .all(|(&h, &n)| h.eq_ignore_ascii_case(&n))
}

#[inline]
fn find_byte_pair(haystack: &[u8], lo: u8, hi: u8) -> Option<usize> {
    const ONES: u64 = 0x0101_0101_0101_0101;
    const HIGHS: u64 = 0x8080_8080_8080_8080;
    let lo_mask = u64::from_le_bytes([lo; 8]);
    let hi_mask = u64::from_le_bytes([hi; 8]);
    let mut i = 0usize;
    while i + 8 <= haystack.len() {
        let chunk = u64::from_le_bytes([
            haystack[i],
            haystack[i + 1],
            haystack[i + 2],
            haystack[i + 3],
            haystack[i + 4],
            haystack[i + 5],
            haystack[i + 6],
            haystack[i + 7],
        ]);
        let xlo = chunk ^ lo_mask;
        let xhi = chunk ^ hi_mask;
        let m = (xlo.wrapping_sub(ONES) & !xlo & HIGHS) | (xhi.wrapping_sub(ONES) & !xhi & HIGHS);
        if m != 0 {
            let rel = (m.trailing_zeros() as usize) >> 3;
            if rel < 8 {
                let b = haystack[i + rel];
                if b == lo || b == hi {
                    return Some(i + rel);
                }
            }
            for k in 0..8 {
                let b = haystack[i + k];
                if b == lo || b == hi {
                    return Some(i + k);
                }
            }
        }
        i += 8;
    }
    while i < haystack.len() {
        let b = haystack[i];
        if b == lo || b == hi {
            return Some(i);
        }
        i += 1;
    }
    None
}

#[inline]
pub(crate) fn find_ascii_ci(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    let nlen = needle.len();
    if nlen > haystack.len() {
        return None;
    }
    let first_lower = needle[0].to_ascii_lowercase();
    let first_upper = first_lower.to_ascii_uppercase();
    let max_start = haystack.len() - nlen;
    let mut i = 0usize;
    while i <= max_start {
        let rel = find_byte_pair(&haystack[i..=max_start], first_lower, first_upper)?;
        let pos = i + rel;
        if nlen == 1 {
            return Some(pos);
        }
        let mut j = 1usize;
        while j < nlen {
            if !haystack[pos + j].eq_ignore_ascii_case(&needle[j]) {
                break;
            }
            j += 1;
        }
        if j == nlen {
            return Some(pos);
        }
        i = pos + 1;
    }
    None
}

#[inline]
pub(crate) fn contains_ascii_ci(haystack: &[u8], needle_lower: &[u8]) -> bool {
    find_ascii_ci(haystack, needle_lower).is_some()
}

pub(crate) fn is_word_boundary_match_ascii_ci(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    if needle.len() > haystack.len() {
        return false;
    }
    let mut start = 0usize;
    while start <= haystack.len() - needle.len() {
        let Some(rel) = find_ascii_ci(&haystack[start..], needle) else {
            return false;
        };
        let abs = start + rel;
        if abs == 0 {
            return true;
        }
        if !haystack[abs - 1].is_ascii_alphanumeric() {
            return true;
        }
        start = abs + needle.len();
    }
    false
}

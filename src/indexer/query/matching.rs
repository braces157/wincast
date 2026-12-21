use super::{KindFilter, ParsedQuery};

impl ParsedQuery {
    #[inline]
    pub fn matches_kind_and_ext(
        &self,
        ext_hash: u16,
        is_dir: bool,
        raw_name: &str,
        is_ascii: bool,
    ) -> bool {
        match self.kind {
            KindFilter::Any => {}
            KindFilter::FilesOnly if is_dir => return false,
            KindFilter::FoldersOnly if !is_dir => return false,
            _ => {}
        }
        if self.extensions.is_empty() {
            return true;
        }
        if is_dir || ext_hash == 0 {
            return false;
        }
        if !self.extensions.iter().any(|(h, _)| *h == ext_hash) {
            return false;
        }
        let raw_ext = extract_ext_lower(raw_name);
        if is_ascii {
            self.extensions
                .iter()
                .any(|(_, e)| raw_ext.eq_ignore_ascii_case(e))
        } else {
            let lower = raw_ext.to_lowercase();
            self.extensions.iter().any(|(_, e)| e.as_str() == lower)
        }
    }

    pub fn matches_name_raw(
        &self,
        raw_name: &str,
        is_ascii: bool,
        ext_hash: u16,
        is_dir: bool,
        scratch: &mut String,
    ) -> bool {
        match self.kind {
            KindFilter::Any => {}
            KindFilter::FilesOnly if is_dir => return false,
            KindFilter::FoldersOnly if !is_dir => return false,
            _ => {}
        }

        if !self.extensions.is_empty() {
            if is_dir || ext_hash == 0 {
                return false;
            }
            if !self.extensions.iter().any(|(h, _)| *h == ext_hash) {
                return false;
            }
        }

        if is_ascii {
            if !self.extensions.is_empty() {
                let raw_ext = extract_ext_lower(raw_name);
                if !self
                    .extensions
                    .iter()
                    .any(|(_, e)| raw_ext.eq_ignore_ascii_case(e))
                {
                    return false;
                }
            }
            for term in &self.terms {
                if term.match_path {
                    continue;
                }
                let hit = term.pattern.matches_ascii_ci(raw_name);
                if term.negated {
                    if hit {
                        return false;
                    }
                } else if !hit {
                    return false;
                }
            }
            return true;
        }

        scratch.clear();
        for ch in raw_name.chars() {
            for lc in ch.to_lowercase() {
                scratch.push(lc);
            }
        }
        self.matches_name_fast(scratch.as_str(), ext_hash, is_dir)
    }

    pub fn matches_name_fast(&self, lower_name: &str, ext_hash: u16, is_dir: bool) -> bool {
        match self.kind {
            KindFilter::Any => {}
            KindFilter::FilesOnly if is_dir => return false,
            KindFilter::FoldersOnly if !is_dir => return false,
            _ => {}
        }

        if !self.extensions.is_empty() {
            if is_dir || ext_hash == 0 {
                return false;
            }
            let hash_hit = self.extensions.iter().any(|(h, _)| *h == ext_hash);
            if !hash_hit {
                return false;
            }
            let actual_ext = extract_ext_lower(lower_name);
            if !self
                .extensions
                .iter()
                .any(|(_, e)| e.as_str() == actual_ext)
            {
                return false;
            }
        }

        for term in &self.terms {
            if term.match_path {
                continue;
            }
            let hit = term.pattern.matches(lower_name);
            if term.negated {
                if hit {
                    return false;
                }
            } else if !hit {
                return false;
            }
        }
        true
    }

    pub fn matches_path(&self, lower_path: &str) -> bool {
        for term in &self.terms {
            if !term.match_path {
                continue;
            }
            let hit = term.pattern.matches(lower_path);
            if term.negated {
                if hit {
                    return false;
                }
            } else if !hit {
                return false;
            }
        }
        true
    }
}
#[inline]
fn fold_ext_hash(h: u32) -> u16 {
    let folded = (((h >> 16) ^ (h & 0xFFFF)) & 0x0FFF) as u16;
    if folded == 0 { 1 } else { folded }
}

pub fn hash_ext(ext_lower: &str) -> u16 {
    if ext_lower.is_empty() {
        return 0;
    }
    let mut h: u32 = 2166136261;
    for b in ext_lower.as_bytes() {
        h ^= u32::from(*b);
        h = h.wrapping_mul(16777619);
    }
    fold_ext_hash(h)
}

pub fn hash_ext_raw(raw_name: &str) -> u16 {
    let ext = extract_ext_lower(raw_name);
    if ext.is_empty() {
        return 0;
    }
    if ext.is_ascii() {
        let mut h: u32 = 2166136261;
        for &b in ext.as_bytes() {
            h ^= u32::from(b.to_ascii_lowercase());
            h = h.wrapping_mul(16777619);
        }
        fold_ext_hash(h)
    } else {
        hash_ext(&ext.to_lowercase())
    }
}

pub fn extract_ext_lower(lower_name: &str) -> &str {
    match lower_name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && !ext.is_empty() && ext.len() <= 16 => ext,
        _ => "",
    }
}

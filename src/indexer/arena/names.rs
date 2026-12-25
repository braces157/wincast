use super::column::Column;
use memchr::memmem::Finder;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::ops::Range;

/// Marks names whose real form is in `odd`.
const ODD: u32 = 1 << 31;
/// Offsets have 31 bits. No real disk comes close.
const MAX_BYTES: usize = ODD as usize - 1;
/// In a list of new ids: the name is still in use, but has no new id yet.
pub(super) const IN_USE: u32 = u32::MAX - 1;
pub(super) const UNUSED: u32 = u32::MAX;
const EMPTY_SLOT: u32 = u32::MAX;
const FIRST_SLOTS: usize = 1 << 12;

/// The names of all entries. A disk repeats most of its names, so each is stored once.
///
/// They are kept in lowercase and back to back, so that a search can run over all of them at once.
#[derive(Default)]
pub(super) struct Names {
    pub(super) lower: Column<u8>,
    /// Where each name starts. The top bit marks names that are in `odd`.
    pub(super) starts: Column<u32>,
    /// One bit for each byte of `lower`, set where the real name has a capital letter.
    pub(super) capitals: Column<u64>,
    /// Which letters are in each name, one bit for each kind.
    pub(super) letters: Column<u32>,
    /// Names with capital letters outside ASCII, which a bit cannot describe.
    pub(super) odd: HashMap<u32, Box<str>>,
}

impl Names {
    pub(super) fn len(&self) -> usize {
        self.starts.len()
    }

    pub(super) fn is_full(&self, extra: usize) -> bool {
        // Some letters take up more bytes in lowercase.
        self.lower.len() + 3 * extra > MAX_BYTES
    }

    #[inline]
    pub(super) fn range(&self, id: u32) -> Range<usize> {
        let (starts, at) = (&*self.starts, id as usize);
        let end = starts
            .get(at + 1)
            .map_or(self.lower.len(), |next| (next & !ODD) as usize);
        (starts[at] & !ODD) as usize..end
    }

    /// The name in lowercase.
    #[inline]
    pub(super) fn lower(&self, id: u32) -> &str {
        // SAFETY: `push` stores whole strings, and `is_valid` checked the ones from a file.
        unsafe { std::str::from_utf8_unchecked(&self.lower[self.range(id)]) }
    }

    /// The name as it is on the disk.
    pub(super) fn real(&self, id: u32) -> String {
        let mut name = String::new();
        self.push_real(id, &mut name);
        name
    }

    pub(super) fn push_real(&self, id: u32, out: &mut String) {
        if self.starts[id as usize] & ODD != 0
            && let Some(name) = self.odd.get(&id)
        {
            out.push_str(name);
            return;
        }
        let (start, lower) = (self.range(id).start, self.lower(id));
        let mut copied = 0;
        for (at, byte) in lower.bytes().enumerate() {
            let bit = start + at;
            if self.capitals[bit / 64] >> (bit % 64) & 1 == 1 && byte.is_ascii_lowercase() {
                out.push_str(&lower[copied..at]);
                out.push(char::from(byte.to_ascii_uppercase()));
                copied = at + 1;
            }
        }
        out.push_str(&lower[copied..]);
    }

    pub(super) fn push(&mut self, name: &str) -> u32 {
        let (id, start) = (self.starts.len() as u32, self.lower.len());
        let lower = lowercase(name);
        self.starts.grow_gently(1);
        self.starts.push(start as u32);
        self.letters.grow_gently(1);
        self.letters.push(letters_in(&lower));
        self.lower.grow_gently(lower.len());
        self.lower.extend(lower.as_bytes());
        self.fit_capitals();
        let pairs = name.as_bytes().chunks(64).zip(lower.as_bytes().chunks(64));
        for (part, (real, lower)) in pairs.enumerate() {
            let bits = (0..)
                .zip(real.iter().zip(lower))
                .fold(0, |bits, (at, (real, lower))| {
                    let is_capital =
                        real.is_ascii_uppercase() && real.to_ascii_lowercase() == *lower;
                    bits | u64::from(is_capital) << at
                });
            self.add_capitals(start + part * 64, bits);
        }
        if !name.is_ascii() && self.real(id) != name {
            *self.starts.edit(id as usize) |= ODD;
            self.odd.insert(id, name.into());
        }
        id
    }

    /// Adds a name of `other` at the end.
    fn push_from(&mut self, other: &Self, id: u32) -> u32 {
        let new_id = self.starts.len() as u32;
        let (range, start) = (other.range(id), self.lower.len());
        let odd = other.starts[id as usize] & ODD;
        self.starts.push(start as u32 | odd);
        self.letters.push(other.letters[id as usize]);
        self.lower.extend(&other.lower[range.clone()]);
        self.fit_capitals();
        for at in range.clone().step_by(64) {
            let (word, shift) = (at / 64, at % 64);
            let mut bits = other.capitals[word] >> shift;
            if shift > 0 {
                let next = other.capitals.get(word + 1).copied().unwrap_or(0);
                bits |= next << (64 - shift);
            }
            let left = range.end - at;
            if left < 64 {
                bits &= (1 << left) - 1;
            }
            self.add_capitals(start + at - range.start, bits);
        }
        if let Some(name) = other.odd.get(&id) {
            self.odd.insert(new_id, name.clone());
        }
        new_id
    }

    fn fit_capitals(&mut self) {
        let missing = self.lower.len().div_ceil(64) - self.capitals.len();
        self.capitals.grow_gently(missing);
        for _ in 0..missing {
            self.capitals.push(0);
        }
    }

    fn add_capitals(&mut self, at: usize, bits: u64) {
        let (word, shift) = (at / 64, at % 64);
        for (word, bits) in [
            (word, bits << shift),
            (word + 1, bits.checked_shr(64 - shift as u32).unwrap_or(0)),
        ] {
            if bits != 0 && word < self.capitals.len() {
                *self.capitals.edit(word) |= bits;
            }
        }
    }

    fn with_room(names: usize, bytes: usize) -> Self {
        Self {
            lower: Vec::with_capacity(bytes).into(),
            starts: Vec::with_capacity(names).into(),
            capitals: Vec::with_capacity(bytes.div_ceil(64)).into(),
            letters: Vec::with_capacity(names).into(),
            odd: HashMap::new(),
        }
    }

    /// Whether every name is whole text, for a list that was read from a file.
    pub(super) fn is_valid(&self) -> bool {
        let Ok(text) = std::str::from_utf8(&self.lower) else {
            return false;
        };
        let mut before = 0;
        self.capitals.len() == text.len().div_ceil(64)
            && self.letters.len() == self.starts.len()
            && self.starts.iter().all(|start| {
                let start = (start & !ODD) as usize;
                let is_next = start >= before && text.is_char_boundary(start);
                before = start;
                is_next
            })
    }

    /// Sorts in the names from `sorted` on, and drops those that are not `IN_USE`.
    /// Writes down the new id of each name.
    pub(super) fn sorted_again(&self, sorted: u32, new_ids: &mut [u32]) -> Self {
        let is_used = |id: &u32| new_ids[*id as usize] == IN_USE;
        let used = || (0..self.len() as u32).filter(is_used);
        let bytes = used().map(|id| self.range(id).len()).sum();
        let mut names = Self::with_room(used().count(), bytes);
        let mut late: Vec<u32> = (sorted..self.len() as u32).filter(is_used).collect();
        late.sort_by(|&a, &b| self.order(a, b));
        let mut late = late.into_iter().peekable();
        let mut last_late: Option<u32> = None;
        for id in 0..=sorted {
            while let Some(new) = late.next_if(|&new| id == sorted || self.order(new, id).is_lt()) {
                // Two entries may have brought the same new name.
                new_ids[new as usize] = match last_late {
                    Some(last) if self.order(last, new).is_eq() => new_ids[last as usize],
                    _ => names.push_from(self, new),
                };
                last_late = Some(new);
            }
            if id < sorted && new_ids[id as usize] == IN_USE {
                new_ids[id as usize] = names.push_from(self, id);
            }
        }
        names
    }

    fn order(&self, a: u32, b: u32) -> Ordering {
        let real = || self.real(a).cmp(&self.real(b));
        self.lower(a).cmp(self.lower(b)).then_with(real)
    }

    /// The ids below `sorted` that are `lower` in lowercase.
    pub(super) fn same_as(&self, sorted: u32, lower: &str) -> Range<u32> {
        let start = self.first_where(sorted, |name| name >= lower);
        let end = (start..sorted)
            .find(|&id| self.lower(id) != lower)
            .unwrap_or(sorted);
        start..end
    }

    /// The ids below `sorted` that start with `prefix`, which must be lowercase.
    pub(super) fn starting_with(&self, sorted: u32, prefix: &str) -> Range<u32> {
        let start = self.first_where(sorted, |name| name >= prefix);
        let end = self.first_where(sorted, |name| name >= prefix && !name.starts_with(prefix));
        start..end
    }

    fn first_where(&self, sorted: u32, reached: impl Fn(&str) -> bool) -> u32 {
        let (mut low, mut high) = (0, sorted);
        while low < high {
            let middle = low + (high - low) / 2;
            if reached(self.lower(middle)) {
                high = middle;
            } else {
                low = middle + 1;
            }
        }
        low
    }

    /// Visits those of `ids` that contain the text.
    pub(super) fn containing(&self, ids: Range<u32>, text: &Finder, mut visit: impl FnMut(u32)) {
        let Some(last) = ids.clone().next_back() else {
            return;
        };
        let all = &self.lower[..self.range(last).end];
        let mut at = self.range(ids.start).start;
        let mut id = ids.start;
        while let Some(found) = text.find(&all[at..]) {
            let start = at + found;
            id = self.at_byte(id..ids.end, start);
            at = self.range(id).end;
            // The names have nothing between them, so text may begin in one and end in the next.
            if start + text.needle().len() <= at {
                visit(id);
            }
            if at == all.len() {
                break;
            }
        }
    }

    /// The one of `ids` that covers this byte.
    fn at_byte(&self, ids: Range<u32>, byte: usize) -> u32 {
        let starts = &self.starts[ids.start as usize..ids.end as usize];
        let is_before = |start: &u32| (start & !ODD) as usize <= byte;
        // It is usually one of the next few.
        let mut step = 8;
        while step < starts.len() && is_before(&starts[step]) {
            step *= 4;
        }
        let near = &starts[..step.min(starts.len())];
        ids.start + (near.partition_point(is_before) as u32).saturating_sub(1)
    }
}

pub(super) fn lowercase(text: &str) -> String {
    match text.is_ascii() {
        true => text.to_ascii_lowercase(),
        false => folded(text).collect(),
    }
}

fn folded(name: &str) -> impl Iterator<Item = char> + '_ {
    name.chars().flat_map(char::to_lowercase)
}

/// One bit for each letter, and a few for other characters. A name that lacks one of a word's
/// bits cannot contain its letters. Names outside ASCII have them all, as `e` also fits `é`.
pub(super) fn letters_in(lower: &str) -> u32 {
    if !lower.is_ascii() {
        return u32::MAX;
    }
    lower.bytes().fold(0, |letters, byte| {
        let bit = match byte {
            b'a'..=b'z' => byte - b'a',
            b'0'..=b'3' => 26,
            b'4'..=b'9' => 27,
            b'.' => 28,
            b'-' | b'_' => 29,
            b' ' => 30,
            _ => 31,
        };
        letters | 1 << bit
    })
}

/// Stands for a lowercase name inside a folder.
pub(super) fn place_hash(folder: u32, lower: &str) -> u64 {
    mix(hash(lower.as_bytes()), u64::from(folder))
}

/// Names while a whole disk loads. They are in their real form and in no order.
#[derive(Default)]
pub(super) struct NewNames {
    bytes: Vec<u8>,
    starts: Vec<u32>,
    slots: Vec<u32>,
}

impl NewNames {
    pub(super) fn len(&self) -> usize {
        self.starts.len()
    }

    pub(super) fn is_full(&self, extra: usize) -> bool {
        self.bytes.len() + 3 * extra > MAX_BYTES
    }

    fn range(&self, id: u32) -> Range<usize> {
        let at = id as usize;
        let end = self
            .starts
            .get(at + 1)
            .map_or(self.bytes.len(), |&next| next as usize);
        self.starts[at] as usize..end
    }

    pub(super) fn get(&self, id: u32) -> &str {
        // SAFETY: `add` only stores whole strings.
        unsafe { std::str::from_utf8_unchecked(&self.bytes[self.range(id)]) }
    }

    /// The id of this name, which is stored if it is new.
    pub(super) fn add(&mut self, name: &str) -> u32 {
        if self.starts.len() * 4 >= self.slots.len() * 3 {
            self.make_slots();
        }
        let slot = self.slot(name);
        if self.slots[slot] == EMPTY_SLOT {
            self.slots[slot] = self.starts.len() as u32;
            self.starts.push(self.bytes.len() as u32);
            self.bytes.extend_from_slice(name.as_bytes());
        }
        self.slots[slot]
    }

    fn make_slots(&mut self) {
        self.slots = vec![EMPTY_SLOT; (self.slots.len() * 2).max(FIRST_SLOTS)];
        for id in 0..self.starts.len() as u32 {
            let slot = self.slot(self.get(id));
            self.slots[slot] = id;
        }
    }

    fn slot(&self, name: &str) -> usize {
        let mask = self.slots.len() - 1;
        let mut at = hash(name.as_bytes()) as usize & mask;
        while self.slots[at] != EMPTY_SLOT && self.get(self.slots[at]) != name {
            at = (at + 1) & mask;
        }
        at
    }

    /// Sorts the names that are `IN_USE`. Writes down the new id of each one.
    pub(super) fn into_sorted(mut self, new_ids: &mut [u32]) -> Names {
        self.slots = Vec::new();
        let used = (0..self.len() as u32).filter(|&id| new_ids[id as usize] == IN_USE);
        // Comparing the first eight letters avoids reading most names twice.
        let mut order: Vec<(u64, u32)> = used.map(|id| (sort_key(self.get(id)), id)).collect();
        order.sort_unstable_by(|a, b| {
            let names = || {
                let (a, b) = (self.get(a.1), self.get(b.1));
                folded(a).cmp(folded(b)).then_with(|| a.cmp(b))
            };
            a.0.cmp(&b.0).then_with(names)
        });
        let bytes = order.iter().map(|&(_, id)| self.range(id).len()).sum();
        let mut names = Names::with_room(order.len(), bytes);
        for (_, id) in order {
            new_ids[id as usize] = names.push(self.get(id));
        }
        names
    }
}

/// The first eight bytes of the lowercase name.
fn sort_key(name: &str) -> u64 {
    let mut key = [0; 8];
    let mut utf8 = [0; 4];
    let mut at = 0;
    for character in folded(name) {
        for &byte in character.encode_utf8(&mut utf8).as_bytes() {
            let Some(slot) = key.get_mut(at) else {
                return u64::from_be_bytes(key);
            };
            *slot = byte;
            at += 1;
        }
    }
    u64::from_be_bytes(key)
}

/// Both halves of the product, so that every bit of the input reaches every bit of the hash.
pub(super) fn mix(hash: u64, word: u64) -> u64 {
    let product = u128::from(hash ^ word ^ 0x2D35_8DCC_AA6C_78A5) * 0x9E37_79B9_7F4A_7C15;
    product as u64 ^ (product >> 64) as u64
}

pub(super) fn hash(bytes: &[u8]) -> u64 {
    let (words, rest) = bytes.as_chunks::<8>();
    let hash = words.iter().fold(bytes.len() as u64, |hash, word| {
        mix(hash, u64::from_le_bytes(*word))
    });
    let mut tail = [0; 8];
    tail[..rest.len()].copy_from_slice(rest);
    mix(hash, u64::from_le_bytes(tail))
}

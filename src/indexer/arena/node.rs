use super::{FLAG_ALIVE, FLAG_IS_DIR, FLAG_NON_ASCII, MAX_DEPTH};

const NAME_LEN_MASK: u32 = 0x3FF;
const EXT_HASH_SHIFT: u32 = 10;
const EXT_HASH_MASK: u32 = 0xFFF;
const DEPTH_SHIFT: u32 = 22;
const DEPTH_MASK: u32 = 0x3F;
const META_IS_DIR: u32 = 1 << 28;
const META_ALIVE: u32 = 1 << 29;
const META_NON_ASCII: u32 = 1 << 30;

#[derive(Debug, Clone, Copy)]
pub(super) struct FileNode {
    pub(super) parent: u32,
    pub(super) name_off: u32,
    pub(super) meta: u32,
}

const _: () = assert!(std::mem::size_of::<FileNode>() == 12);

impl FileNode {
    #[inline]
    pub(super) fn new(
        parent: u32,
        name_off: u32,
        name_len: u16,
        ext_hash: u16,
        flags: u8,
        depth: u8,
    ) -> Self {
        let meta = (u32::from(name_len) & NAME_LEN_MASK)
            | ((u32::from(ext_hash) & EXT_HASH_MASK) << EXT_HASH_SHIFT)
            | (u32::from(depth.min(MAX_DEPTH)) << DEPTH_SHIFT)
            | (if (flags & FLAG_IS_DIR) != 0 {
                META_IS_DIR
            } else {
                0
            })
            | (if (flags & FLAG_ALIVE) != 0 {
                META_ALIVE
            } else {
                0
            })
            | (if (flags & FLAG_NON_ASCII) != 0 {
                META_NON_ASCII
            } else {
                0
            });
        Self {
            parent,
            name_off,
            meta,
        }
    }

    #[inline]
    pub(super) fn name_len(self) -> u16 {
        (self.meta & NAME_LEN_MASK) as u16
    }

    #[inline]
    pub(super) fn set_name_len(&mut self, len: u16) {
        self.meta = (self.meta & !NAME_LEN_MASK) | (u32::from(len) & NAME_LEN_MASK);
    }

    #[inline]
    pub(super) fn ext_hash(self) -> u16 {
        ((self.meta >> EXT_HASH_SHIFT) & EXT_HASH_MASK) as u16
    }

    #[inline]
    pub(super) fn set_ext_hash(&mut self, ext_hash: u16) {
        self.meta = (self.meta & !(EXT_HASH_MASK << EXT_HASH_SHIFT))
            | ((u32::from(ext_hash) & EXT_HASH_MASK) << EXT_HASH_SHIFT);
    }

    #[inline]
    pub(super) fn depth(self) -> u8 {
        ((self.meta >> DEPTH_SHIFT) & DEPTH_MASK) as u8
    }

    #[inline]
    pub(super) fn set_depth(&mut self, depth: u8) {
        self.meta = (self.meta & !(DEPTH_MASK << DEPTH_SHIFT))
            | (u32::from(depth.min(MAX_DEPTH)) << DEPTH_SHIFT);
    }

    #[inline]
    pub(super) fn is_dir(self) -> bool {
        (self.meta & META_IS_DIR) != 0
    }

    #[inline]
    pub(super) fn set_dir(&mut self, is_dir: bool) {
        if is_dir {
            self.meta |= META_IS_DIR;
        } else {
            self.meta &= !META_IS_DIR;
        }
    }

    #[inline]
    pub(super) fn is_alive(self) -> bool {
        (self.meta & META_ALIVE) != 0
    }

    #[inline]
    pub(super) fn set_alive(&mut self, alive: bool) {
        if alive {
            self.meta |= META_ALIVE;
        } else {
            self.meta &= !META_ALIVE;
        }
    }

    #[inline]
    pub(super) fn is_ascii(self) -> bool {
        (self.meta & META_NON_ASCII) == 0
    }

    #[inline]
    pub(super) fn set_non_ascii(&mut self, non_ascii: bool) {
        if non_ascii {
            self.meta |= META_NON_ASCII;
        } else {
            self.meta &= !META_NON_ASCII;
        }
    }
}

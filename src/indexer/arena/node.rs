use super::column::Plain;

const NAME_BITS: u32 = 25;
const NAME_MASK: u32 = (1 << NAME_BITS) - 1;
const DEPTH_MASK: u32 = 0x1F;
const IS_DIR: u32 = 1 << 30;
const ALIVE: u32 = 1 << 31;

/// Names have 25-bit ids, and there are never more names than nodes.
pub(super) const MAX_NODES: usize = 1 << NAME_BITS;

/// One file or folder. A big disk has millions, so it is packed into eight bytes.
#[derive(Debug, Clone, Copy)]
#[repr(C)]
pub(super) struct FileNode {
    pub(super) parent: u32,
    packed: u32,
}

const _: () = assert!(size_of::<FileNode>() == 8);

// SAFETY: Two numbers without padding. Every value of `packed` can be taken apart.
unsafe impl Plain for FileNode {}

impl FileNode {
    pub(super) fn new(parent: u32, name: u32, is_dir: bool, depth: u8) -> Self {
        let mut node = Self {
            parent,
            packed: ALIVE,
        };
        node.set_name(name);
        node.set_dir(is_dir);
        node.set_depth(depth);
        node
    }

    #[inline]
    pub(super) fn name(self) -> u32 {
        self.packed & NAME_MASK
    }

    #[inline]
    pub(super) fn set_name(&mut self, name: u32) {
        self.packed = (self.packed & !NAME_MASK) | (name & NAME_MASK);
    }

    /// Folders between this node and its root, up to 31.
    #[inline]
    pub(super) fn depth(self) -> u8 {
        ((self.packed >> NAME_BITS) & DEPTH_MASK) as u8
    }

    #[inline]
    pub(super) fn set_depth(&mut self, depth: u8) {
        let depth = u32::from(depth).min(DEPTH_MASK);
        self.packed = (self.packed & !(DEPTH_MASK << NAME_BITS)) | (depth << NAME_BITS);
    }

    #[inline]
    pub(super) fn is_dir(self) -> bool {
        self.packed & IS_DIR != 0
    }

    #[inline]
    pub(super) fn set_dir(&mut self, is_dir: bool) {
        self.packed = (self.packed & !IS_DIR) | if is_dir { IS_DIR } else { 0 };
    }

    #[inline]
    pub(super) fn is_alive(self) -> bool {
        self.packed & ALIVE != 0
    }

    #[inline]
    pub(super) fn kill(&mut self) {
        self.packed &= !ALIVE;
    }
}

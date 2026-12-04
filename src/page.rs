pub use memory::page::{Allocator, PAGE_SIZE};

use crate::lock::SpinLock;

/// Holds no page until `kmain` replaces it with `Allocator::new`.
pub static ALLOCATOR: SpinLock<Allocator> = SpinLock::new(Allocator::empty());

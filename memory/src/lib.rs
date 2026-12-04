//! The allocator of physical pages and the Sv39 page tables.

#![cfg_attr(not(test), no_std)]

pub mod page;
pub mod paging;

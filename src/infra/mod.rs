//! Filesystem, index store and git access.

pub mod alloc_stats;
pub mod file_access;
pub mod former_name;
pub mod git;
pub mod lock;
pub mod memory_limit;
pub mod scan;
pub mod store;
#[cfg(test)]
pub mod testdir;
mod tracked;
pub mod walk;
#[cfg(target_os = "macos")]
mod walk_bulk;

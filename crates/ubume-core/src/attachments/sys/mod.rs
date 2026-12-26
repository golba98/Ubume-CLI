//! The permissions and the durability of stored pictures, which differ between systems.

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::{create_private_dir, create_private_file, make_read_only, sync_directory};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{create_private_dir, create_private_file, make_read_only, sync_directory};

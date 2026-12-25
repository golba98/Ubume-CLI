//! What the file layer must ask the operating system: which file a path names, whether it has
//! changed, and who may read and write what is put in its place.

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub(crate) use unix::{
    copy_access, create_private_dir, create_private_file, identity, kept_permissions, replace,
    version,
};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(crate) use windows::{
    copy_access, create_private_dir, create_private_file, identity, kept_permissions, replace,
    version,
};

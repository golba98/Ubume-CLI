use std::fs::Metadata;
use std::io;
use std::path::Path;

/// The temporary folder is the user's own on Windows, and a new folder inherits its access list.
pub(in crate::context) fn create_private_dir(path: &Path) -> io::Result<()> {
    std::fs::create_dir(path)
}

/// Windows has no owner or mode bits here; the harness trusts its temporary folder too.
pub(in crate::context) fn is_private(_found: &Metadata) -> bool {
    true
}

pub(in crate::context) fn has_protected_ancestors(_path: &Path) -> bool {
    true
}

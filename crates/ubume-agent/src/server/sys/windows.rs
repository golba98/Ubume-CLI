//! Windows ends a process without telling it. Ubume ends the whole process tree there, and what
//! runs in a job object ends with the runtime.

use std::io;

pub fn on_end_signal(_handler: impl FnMut(u8) + Send + 'static) -> io::Result<()> {
    Ok(())
}

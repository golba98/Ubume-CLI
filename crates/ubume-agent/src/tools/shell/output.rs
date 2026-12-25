//! What is kept of one of a command's outputs: its end in memory and, once that is not all of
//! it, the whole in a file. Reference: `OutputCollector` of `dsh-subprocess-local`.

use std::fs::File;
use std::io::Write;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use ubume_core::path::Flavor;

use super::render::StreamOutput;
use super::sys;

/// Numbers the files of this process.
static SPILLS: AtomicU64 = AtomicU64::new(0);

/// Letters and digits from random bytes.
fn random<const LENGTH: usize>(alphabet: &[u8]) -> String {
    let bytes = uuid::Uuid::new_v4().into_bytes();
    // The first six bytes of such a number are all random.
    let characters = bytes.iter().take(LENGTH);
    characters
        .map(|byte| char::from(alphabet[usize::from(*byte) % alphabet.len()]))
        .collect()
}

/// The folder the long outputs of one tool go to. It is made when one is first needed, for
/// this user only: what a command writes may be secret.
pub(super) struct SpillDir {
    temp: String,
    flavor: Flavor,
    made: Mutex<Option<String>>,
}

impl SpillDir {
    pub(super) fn new(temp: String, flavor: Flavor) -> SpillDir {
        SpillDir {
            temp,
            flavor,
            made: Mutex::default(),
        }
    }

    /// A new file for an output called `label`, and its path.
    fn create(&self, label: &str) -> std::io::Result<(File, String)> {
        const NAME: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
        let mut made = self.made.lock().unwrap_or_else(PoisonError::into_inner);
        let folder = match &*made {
            Some(folder) => folder.clone(),
            None => {
                let name = format!("dsh-subprocess-{}", random::<6>(NAME));
                let folder = self.flavor.join(&[&self.temp, &name]);
                sys::create_private_dir(&folder)?;
                made.insert(folder).clone()
            }
        };
        let hex = uuid::Uuid::new_v4().simple().to_string();
        let name = format!(
            "dsh-subprocess-{}-{}-{}-{label}.log",
            std::process::id(),
            SPILLS.fetch_add(1, Ordering::Relaxed) + 1,
            &hex[..12],
        );
        let path = self.flavor.join(&[&folder, &name]);
        Ok((sys::create_private_file(&path)?, path))
    }
}

/// One output, as it arrives.
pub(super) struct Collector {
    max_bytes: usize,
    max_spill_bytes: u64,
    label: &'static str,
    dir: Arc<SpillDir>,
    /// The last `max_bytes` of the output.
    tail: Vec<u8>,
    /// Every byte that ever arrived.
    total: u64,
    /// The file while it is written to, and its path.
    spill: Option<(Option<File>, String)>,
    spill_disabled: bool,
}

impl Collector {
    pub(super) fn new(
        max_bytes: usize,
        max_spill_bytes: u64,
        label: &'static str,
        dir: Arc<SpillDir>,
    ) -> Collector {
        Collector {
            max_bytes,
            max_spill_bytes,
            label,
            dir,
            tail: Vec::new(),
            total: 0,
            spill: None,
            spill_disabled: false,
        }
    }

    pub(super) fn push(&mut self, piece: &[u8]) {
        self.total += piece.len() as u64;
        let overflows = self.tail.len() + piece.len() > self.max_bytes;
        if !self.spill_disabled && (overflows || self.spill.is_some()) && self.write(piece).is_err()
        {
            // The file would not be the whole output any more.
            self.discard_spill();
        }
        self.tail.extend_from_slice(piece);
        let excess = self.tail.len().saturating_sub(self.max_bytes);
        self.tail.drain(..excess);
    }

    fn write(&mut self, piece: &[u8]) -> std::io::Result<()> {
        if self.total > self.max_spill_bytes {
            self.discard_spill();
            return Ok(());
        }
        if self.spill.is_none() {
            let (mut file, path) = self.dir.create(self.label)?;
            // Nothing has been dropped yet: this is all that came before.
            let written = file.write_all(&self.tail);
            self.spill = Some((Some(file), path));
            written?;
        }
        match &mut self.spill {
            Some((Some(file), _)) => file.write_all(piece),
            _ => Ok(()),
        }
    }

    /// Removes the file and writes no other.
    fn discard_spill(&mut self) {
        self.spill_disabled = true;
        if let Some((file, path)) = self.spill.take() {
            drop(file);
            let _ = std::fs::remove_file(path);
        }
    }

    /// Closes the file: the output has ended.
    pub(super) fn seal(&mut self) {
        if let Some((file, _)) = &mut self.spill {
            *file = None;
        }
    }

    /// What arrived after the first `from` bytes, and how many have arrived now. When some of
    /// that was already dropped, all that is left, marked as truncated.
    pub(super) fn read_from(&self, from: u64) -> (StreamOutput, u64) {
        let start = self.total - self.tail.len() as u64;
        let lossy = from < start;
        let skip = usize::try_from(from.saturating_sub(start)).unwrap_or(usize::MAX);
        let bytes = &self.tail[skip.min(self.tail.len())..];
        let output = StreamOutput {
            text: String::from_utf8_lossy(bytes).into_owned(),
            truncated: lossy,
            spill_path: self.spill.as_ref().map(|(_, path)| path.clone()),
        };
        (output, self.total)
    }
}

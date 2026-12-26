//! Raw-mode reference counting for stdin, and the root lease that keeps it above zero.
//!
//! Every input consumer (a focused panel, an active key handler) holds one raw-mode
//! reference. When the count falls to zero the input reader stops reading stdin, and when it
//! rises from zero it starts again. If the last consumer goes away and a replacement arrives
//! in the same update (the composer moving between shells when an overlay closes, say), the
//! reader is detached and re-attached; two such cycles in one tick put stdin into a state in
//! which no further keys arrive. The app therefore holds one [`StdinRawModeLease`] for its
//! whole lifetime, so the count never reaches zero while it runs.
//!
//! The lease is a no-op when stdin does not support raw mode (piped input).

/// A change the stdin owner must make after a raw-mode reference changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawModeEffect {
    /// Put the terminal into raw mode and keep the process alive for stdin.
    EnableRawMode,
    /// Start reading stdin.
    AttachReader,
    /// Stop reading stdin.
    DetachReader,
    /// Restore the terminal's cooked mode and let the process exit without stdin.
    DisableRawMode,
}

/// The raw-mode reference count, as the reference's terminal renderer keeps it.
///
/// Releasing the last reference detaches the reader at once but defers the terminal mode
/// change to [`RawModeRefCount::settle`] (the end of the current update), so a replacement
/// consumer arriving in the same update keeps raw mode without a disable and enable cycle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawModeRefCount {
    supported: bool,
    count: usize,
    pending_disable: bool,
}

impl RawModeRefCount {
    /// A count for a stdin that does (`supported`) or does not support raw mode.
    pub fn new(supported: bool) -> RawModeRefCount {
        RawModeRefCount {
            supported,
            count: 0,
            pending_disable: false,
        }
    }

    /// Whether stdin supports raw mode.
    pub fn is_supported(&self) -> bool {
        self.supported
    }

    /// How many references are held.
    pub fn count(&self) -> usize {
        self.count
    }

    /// Takes (`enabled`) or drops one reference. Fails when stdin does not support raw mode.
    pub fn set_raw_mode(&mut self, enabled: bool) -> Result<Vec<RawModeEffect>, String> {
        if !self.supported {
            return Err(
                "Raw mode is not supported on the stdin provided to Ink.\nRead about how to prevent this error on https://github.com/vadimdemedes/ink/#israwmodesupported"
                    .to_string(),
            );
        }
        let mut effects = Vec::new();
        if enabled {
            if self.count == 0 {
                // A same-update swap may have detached the reader while leaving raw mode on
                // until the deferred disable runs.
                let already_enabled = self.pending_disable;
                self.pending_disable = false;
                if !already_enabled {
                    effects.push(RawModeEffect::EnableRawMode);
                }
                effects.push(RawModeEffect::AttachReader);
            }
            self.count += 1;
            return Ok(effects);
        }
        if self.count == 0 {
            return Ok(effects);
        }
        self.count -= 1;
        if self.count == 0 {
            effects.push(RawModeEffect::DetachReader);
            self.pending_disable = true;
        }
        Ok(effects)
    }

    /// Ends the current update: runs a deferred raw-mode disable if no consumer came back.
    pub fn settle(&mut self) -> Vec<RawModeEffect> {
        if !self.pending_disable {
            return Vec::new();
        }
        self.pending_disable = false;
        self.count = 0;
        vec![RawModeEffect::DisableRawMode]
    }
}

/// One raw-mode reference held for the lifetime of the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StdinRawModeLease {
    held: bool,
}

impl StdinRawModeLease {
    /// Takes the lease. Does nothing, and changes nothing, when raw mode is unsupported.
    pub fn acquire(counter: &mut RawModeRefCount) -> (StdinRawModeLease, Vec<RawModeEffect>) {
        if !counter.is_supported() {
            return (StdinRawModeLease { held: false }, Vec::new());
        }
        let effects = counter.set_raw_mode(true).unwrap_or_default();
        (StdinRawModeLease { held: true }, effects)
    }

    /// Whether the lease holds a reference.
    pub fn is_held(&self) -> bool {
        self.held
    }

    /// Gives the reference back (the app is shutting down).
    pub fn release(mut self, counter: &mut RawModeRefCount) -> Vec<RawModeEffect> {
        if !std::mem::take(&mut self.held) {
            return Vec::new();
        }
        counter.set_raw_mode(false).unwrap_or_default()
    }
}

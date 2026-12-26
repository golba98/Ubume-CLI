//! Effects and computed values that depend on state: the port's `useEffect` and `useMemo`.

/// Remembers what an effect last ran for.
///
/// ```
/// # use ubume_cli::runtime::effects::Effect;
/// let mut saved = Effect::new();
/// let mut runs = 0;
/// for draft in ["a", "a", "b"] {
///     if saved.due(draft) {
///         runs += 1;
///     }
/// }
/// assert_eq!(runs, 2);
/// ```
///
/// What the reference returns from an effect to undo it runs before the next run: do that
/// first when `due` says yes. Compare a value the reference replaces with a new object by the
/// [`version`](super::state::State::version) of its state.
#[derive(Debug, Clone)]
pub struct Effect<D> {
    last: Option<D>,
}

impl<D> Default for Effect<D> {
    fn default() -> Self {
        Self { last: None }
    }
}

impl<D: PartialEq> Effect<D> {
    /// An effect that has not run: it is due the first time it is asked about.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether the effect has to run for `dependencies`: they differ from the last time, or
    /// there was none.
    pub fn due(&mut self, dependencies: D) -> bool {
        if self.last.as_ref() == Some(&dependencies) {
            return false;
        }
        self.last = Some(dependencies);
        true
    }
}

/// A value computed again only when what it depends on changed.
#[derive(Debug, Clone)]
pub struct Memo<D, T> {
    held: Option<(D, T)>,
}

impl<D, T> Default for Memo<D, T> {
    fn default() -> Self {
        Self { held: None }
    }
}

impl<D: PartialEq, T> Memo<D, T> {
    /// A memo that has computed nothing yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// The value for `dependencies`, from `compute` when they changed.
    pub fn get(&mut self, dependencies: D, compute: impl FnOnce() -> T) -> &T {
        let held = match self.held.take() {
            Some(held) if held.0 == dependencies => held,
            _ => (dependencies, compute()),
        };
        &self.held.insert(held).1
    }
}

#[cfg(test)]
mod tests {
    use super::Memo;

    #[test]
    fn a_memo_computes_once_per_change() {
        let mut memo = Memo::new();
        let mut computed = 0;
        for width in [80, 80, 100, 80] {
            let label = memo.get(width, || {
                computed += 1;
                format!("{width} columns")
            });
            assert_eq!(*label, format!("{width} columns"));
        }
        assert_eq!(computed, 3);
    }
}

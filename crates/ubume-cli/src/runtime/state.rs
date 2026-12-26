//! A piece of application state that changes the way the reference's `useState` does.
//!
//! The application handles events in batches: every key of one terminal read, one timer, one
//! message from a worker. In the reference, all handlers of a batch see the state as it was
//! last drawn, whatever earlier handlers of the same batch have set; the changes show together
//! in the one redraw that follows. Code ported from it depends on that (two Down keys in one
//! read move a highlight once when the handler computes `index + 1`), so a [`State`] keeps the
//! drawn value and the one to be drawn next apart:
//!
//! - [`get`](State::get) is the variable the reference's component reads: the drawn value.
//! - [`set`](State::set), [`replace`](State::replace) and [`update`](State::update) are its
//!   setter. [`update`](State::update) is the form that takes a function, and sees the changes
//!   made so far.
//! - [`commit`](State::commit) is the redraw. It says whether the value changed, and
//!   [`version`](State::version) then differs, which is what an effect that depends on the
//!   value compares.
//!
//! What the reference keeps in a `useRef` is seen at once by everyone: that is a plain field,
//! not a `State`.

/// One value with its drawn and its upcoming form. See the module documentation.
#[derive(Debug, Clone, Default)]
pub struct State<T> {
    drawn: T,
    next: Option<Next<T>>,
    version: u64,
}

#[derive(Debug, Clone)]
struct Next<T> {
    value: T,
    /// Whether the value differs from the drawn one.
    changed: bool,
}

impl<T> State<T> {
    /// A state whose first drawn value is `value`.
    pub fn new(value: T) -> State<T> {
        State {
            drawn: value,
            next: None,
            version: 0,
        }
    }

    /// The value as last drawn: what handlers and views read.
    pub fn get(&self) -> &T {
        &self.drawn
    }

    /// The value with every change made so far. The reference has this only inside an updater
    /// function, or in a ref it keeps beside the state.
    pub fn latest(&self) -> &T {
        self.next.as_ref().map_or(&self.drawn, |next| &next.value)
    }

    /// Sets a value that is a new object each time in the reference: it counts as a change
    /// even when its contents are the same.
    pub fn replace(&mut self, value: T) {
        self.next = Some(Next {
            value,
            changed: true,
        });
    }

    /// Makes the upcoming value the drawn one. Returns whether it changed.
    pub fn commit(&mut self) -> bool {
        match self.next.take() {
            Some(next) if next.changed => {
                self.drawn = next.value;
                self.version += 1;
                true
            }
            _ => false,
        }
    }

    /// A number that differs after every commit that changed the value.
    pub fn version(&self) -> u64 {
        self.version
    }
}

impl<T: PartialEq> State<T> {
    /// Sets a value that the reference compares by its contents: a number, a string, a
    /// boolean or nothing. Setting the drawn value again undoes earlier changes of the batch.
    pub fn set(&mut self, value: T) {
        let changed = value != self.drawn;
        self.next = Some(Next { value, changed });
    }

    /// Sets the value `change` computes from the latest one, as a setter given a function
    /// does. The result is compared as by [`set`](State::set).
    pub fn update(&mut self, change: impl FnOnce(&T) -> T) {
        let value = change(self.latest());
        self.set(value);
    }
}

/// Declares a struct whose `state` fields are [`State`] cells and whose `refs` fields are plain,
/// with a `commit` that commits every cell. A cell left out of a hand-written commit would
/// silently never change on screen.
///
/// The struct named after `from` holds the first value of every field, for `new`.
#[macro_export]
macro_rules! stateful {
    (
        $(#[$meta:meta])*
        $vis:vis struct $name:ident from $initial:ident {
            state { $($(#[$state_meta:meta])* $state:ident: $state_type:ty,)* }
            refs { $($(#[$ref_meta:meta])* $reference:ident: $ref_type:ty,)* }
        }
    ) => {
        $(#[$meta])*
        $vis struct $name {
            $($(#[$state_meta])* pub $state: $crate::runtime::state::State<$state_type>,)*
            $($(#[$ref_meta])* pub $reference: $ref_type,)*
        }

        #[doc = concat!("The first values of [`", stringify!($name), "`].")]
        $vis struct $initial {
            $(pub $state: $state_type,)*
            $(pub $reference: $ref_type,)*
        }

        impl $name {
            $vis fn new(initial: $initial) -> $name {
                $name {
                    $($state: $crate::runtime::state::State::new(initial.$state),)*
                    $($reference: initial.$reference,)*
                }
            }

            /// Makes every upcoming value the drawn one. Returns whether any changed.
            $vis fn commit(&mut self) -> bool {
                let mut changed = false;
                $(changed |= self.$state.commit();)*
                changed
            }
        }
    };
}

#[cfg(test)]
mod tests {
    use super::State;

    stateful! {
        /// What a list shows.
        struct List from ListStart {
            state {
                /// The highlighted row.
                index: usize,
                filter: String,
            }
            refs {
                generation: u64,
            }
        }
    }

    #[test]
    fn a_stateful_struct_commits_all_its_cells_and_not_its_refs() {
        let mut list = List::new(ListStart {
            index: 2,
            filter: String::new(),
            generation: 7,
        });
        list.index.set(3);
        list.filter.set("a".to_string());
        list.generation += 1;
        assert_eq!((*list.index.get(), list.generation), (2, 8));
        assert!(list.commit());
        assert_eq!((*list.index.get(), list.filter.get().as_str()), (3, "a"));
        assert!(!list.commit());
    }

    #[test]
    fn handlers_of_one_batch_see_the_drawn_value() {
        let mut index = State::new(0);
        index.set(index.get() + 1);
        index.set(index.get() + 1);
        assert_eq!((*index.get(), *index.latest()), (0, 1));
        assert!(index.commit());
        assert_eq!((*index.get(), index.version()), (1, 1));
        index.update(|latest| latest + 1);
        index.update(|latest| latest + 1);
        assert!(index.commit());
        assert_eq!(*index.get(), 3);
        assert!(!index.commit());
    }

    #[test]
    fn going_back_to_the_drawn_value_is_no_change_but_a_new_object_is() {
        let mut text = State::new("a".to_string());
        text.set("b".to_string());
        text.set("a".to_string());
        assert!(!text.commit());
        assert_eq!(text.version(), 0);
        text.replace("a".to_string());
        assert!(text.commit());
        assert_eq!(text.version(), 1);
    }
}

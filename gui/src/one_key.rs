//! `thread_local!` for Android. The standard one takes a pthread key for every variable there, the
//! system has 128 of them for the whole process, and the GUI alone has more than a hundred
//! variables: "out of TLS keys" ends the app. Here all variables of the GUI share one key.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;

mod store {
    use super::*;

    std::thread_local! {
        /// The values of this thread, by the address of their static.
        pub(super) static VALUES: RefCell<HashMap<usize, Box<dyn Any>>> = RefCell::new(HashMap::new());
    }
}

pub(crate) struct Local<T: 'static> {
    init: fn() -> T,
}

impl<T: 'static> Local<T> {
    pub(crate) const fn new(init: fn() -> T) -> Self {
        Self { init }
    }

    pub(crate) fn with<R>(&'static self, f: impl FnOnce(&T) -> R) -> R {
        let key = self as *const Self as usize;
        store::VALUES.with(|values| {
            let find = || {
                let values = values.borrow();
                values
                    .get(&key)
                    .map(|v| v.downcast_ref::<T>().unwrap() as *const T)
            };
            let value = find().unwrap_or_else(|| {
                // Not borrowed here: the first value may come from another variable.
                let first = Box::new((self.init)());
                values.borrow_mut().entry(key).or_insert(first);
                find().unwrap()
            });
            // SAFETY: a value is never taken out before the thread ends, and its box does not move
            // when the map grows.
            f(unsafe { &*value })
        })
    }
}

impl<T: Copy + 'static> Local<Cell<T>> {
    pub(crate) fn get(&'static self) -> T {
        self.with(Cell::get)
    }
}

impl<T: 'static> Local<Cell<T>> {
    pub(crate) fn set(&'static self, value: T) {
        self.with(|c| c.set(value));
    }
}

macro_rules! thread_local {
    () => {};
    ($(#[$a:meta])* $v:vis static $n:ident: $t:ty = const $first:block $(; $($rest:tt)*)?) => {
        $(#[$a])* $v static $n: crate::one_key::Local<$t> = crate::one_key::Local::new(|| $first);
        $(thread_local! { $($rest)* })?
    };
    ($(#[$a:meta])* $v:vis static $n:ident: $t:ty = $first:expr $(; $($rest:tt)*)?) => {
        $(#[$a])* $v static $n: crate::one_key::Local<$t> = crate::one_key::Local::new(|| $first);
        $(thread_local! { $($rest)* })?
    };
}

//! Boa host: a frozen host realm plus one realm per bundle (`realms`), module loader, View lifecycle, timers, storage, net. Owned by h05.
//! Entry point: [`runtime::Runtime`].

pub mod executor;
pub mod fs;
pub mod host;
pub mod limits;
pub mod loader;
pub mod net;
pub mod realms;
pub mod runtime;
pub mod storage;
pub mod timers;

pub use runtime::{CopyId, Runtime};

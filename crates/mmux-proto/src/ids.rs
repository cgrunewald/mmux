//! ULID newtype identifiers (§4: "IDs are ULIDs, unique on each daemon").
//! On the wire they are 26-char Crockford base32 strings.

use std::{fmt, str::FromStr};

use serde::{Deserialize, Serialize};
use ulid::Ulid;

macro_rules! ulid_ids {
    ($($(#[$m:meta])* $name:ident),* $(,)?) => {$(
        $(#[$m])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub Ulid);

        impl $name {
            /// Fresh id (current time + randomness).
            pub fn new() -> Self { Self(Ulid::new()) }
            pub const fn from_u128(v: u128) -> Self { Self(Ulid(v)) }
            pub const fn ulid(&self) -> Ulid { self.0 }
        }
        impl Default for $name {
            /// The nil id (all zero). Only meaningful as a placeholder.
            fn default() -> Self { Self(Ulid(0)) }
        }
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { fmt::Display::fmt(&self.0, f) }
        }
        impl FromStr for $name {
            type Err = ulid::DecodeError;
            fn from_str(s: &str) -> Result<Self, Self::Err> { Ulid::from_string(s).map(Self) }
        }
    )*};
}

ulid_ids!(
    /// A daemon/machine. The app addresses objects as `(host_id, id)`.
    HostId,
    RepoId,
    WorktreeId,
    SessionId,
    PaneId,
    /// A connected client (one per app instance).
    ClientId,
    /// An opened inspector resource (`resource.open` result).
    ResourceId,
);

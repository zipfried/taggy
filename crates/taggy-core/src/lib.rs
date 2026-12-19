//! Taggy core domain engine (UI-agnostic).

pub mod error;
pub mod hlc;
pub mod id;
pub mod path;

pub use error::{Result, TaggyError};
pub use hlc::{Hlc, HlcClock};
pub use id::{DeviceId, EntryId, OpId, TagId};

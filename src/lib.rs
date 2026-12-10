//! Reads a law firm's existing calendar (ICS, CSV or JSON) and turns it into busy blocks for
//! every MoreInLaw instance the firm is connected to. Opt-in two-way sync also writes
//! MoreInLaw's own bookings into a calendar the firm authorises.
//!
//! No database code lives here: the caller supplies storage. See `REQUIREMENTS.md` for the
//! full model.

pub mod diff;
pub mod error;
pub mod event;
pub mod limits;
pub mod mapping;
pub mod origin;
pub mod recurrence;
pub mod source;
pub mod store;

pub use diff::{Changes, diff};
pub use error::{Error, Result};
pub use event::{Detail, EventStatus, ExternalEvent};
pub use limits::Limits;
pub use mapping::{DetailLevel, SourceConfig, SourceKind, SourceUrl};
pub use origin::OriginMarker;
pub use source::ReadSource;
pub use source::ics::IcsSource;
pub use store::{MemoryStore, Store, SyncState};

#[cfg(feature = "fetch")]
pub mod fetch;

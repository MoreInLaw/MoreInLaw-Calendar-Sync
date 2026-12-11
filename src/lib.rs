//! Reads a law firm's existing calendar (ICS today; CSV and JSON planned) and turns it into busy
//! blocks for every MoreInLaw instance the firm is connected to. Two-way sync is planned.
//!
//! No database code lives here: the caller supplies storage by implementing [`Store`], then
//! calls [`sync_source`] for each connected source on its own schedule.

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
#[cfg(feature = "fetch")]
pub mod sync;
#[cfg(feature = "fetch")]
pub use sync::{SyncOutcome, sync_source, sync_source_at};

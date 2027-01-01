//! Independent services composed by the host. Each opens its own documents
//! under the supplied profile. Background requests return owned futures so
//! the caller can schedule them without holding a service borrow.

mod catalog;
mod collection;
mod history;
mod preferences;
mod sharing;
mod transfers;

pub use catalog::{
    CatalogRef, CatalogRow, CatalogService, EpisodeRatingsRequest, FoundStream, RatingsRequest,
    StreamResults,
};
pub use collection::LibraryService;
pub use history::WatchService;
pub use preferences::{PreferencesService, SubtitleKey};
pub use sharing::{Serving, SharingService};
pub use transfers::{EngineStart, EngineStatus, P2pService};

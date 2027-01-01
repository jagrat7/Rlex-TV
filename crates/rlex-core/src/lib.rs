//! Rlex's headless backend: settings, library scanning and matching, sources,
//! ratings, watch state, sharing, serving and P2P streaming.

#![forbid(unsafe_code)]

pub mod addons;
pub mod cast;
pub mod episode_ratings;
pub mod library;
pub mod media_verify;
pub mod p2p;
pub mod playback;
pub mod ratings;
pub mod runtime;
pub mod server;
pub mod services;
pub mod sharing;
pub mod store;
pub mod subtitles;
pub mod tracks;
pub mod tvmaze;
pub mod watch;

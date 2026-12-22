//! Shared pieces of Spork Transit: configuration, storage, feed parsing, map
//! matching, and arrival prediction. Has no network or HTTP code.

pub mod config;
pub mod db;
pub mod geo;
pub mod predict;
pub mod realtime;
pub mod schedule;
pub mod static_gtfs;
pub mod time;

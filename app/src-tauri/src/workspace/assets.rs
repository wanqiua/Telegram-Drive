//! Stable workspace asset facade; each cache/request resource has one owner.
mod admission;
mod cache;
mod coordination;
mod download;
#[cfg(desktop)]
mod heic;
mod identity;
#[cfg(feature = "native-e2e")]
mod native_fixture;
mod resolve;
mod source;
mod thumbnail;

#[cfg(feature = "native-e2e")]
pub(crate) use admission::asset_at;
pub(crate) use admission::asset_at_inner;
pub use admission::{configure_limits, limits};
pub(crate) use cache::{cached_preview_at, delete_cached_at, set_pinned_at};
#[cfg(desktop)]
pub(crate) use heic::{display_rendition_at, track_decoder_partial};
#[cfg(feature = "native-e2e")]
pub(crate) use native_fixture::{
    cleanup_race_report, configure_cleanup_race, core_busy, decode_peak, metadata_finished,
    metadata_started, seed_thumbnail_fixture, test_heic_pin_gate, DecodeObservation,
};
pub(crate) use source::disposable_name;
#[cfg(feature = "native-e2e")]
pub(crate) use source::{AssetInfo, AssetSource};
#[cfg(feature = "native-e2e")]
pub(crate) use thumbnail::VideoFixtureClock;
#[cfg(feature = "native-e2e")]
pub(crate) use thumbnail::{render_thumbnail, ThumbnailInput};
pub use {coordination::*, download::*, identity::*, resolve::*};

const THUMB_OUTPUT_LIMIT: u64 = 1024 * 1024;
const THUMB_SOURCE_LIMIT: u64 = 16 * 1024 * 1024;

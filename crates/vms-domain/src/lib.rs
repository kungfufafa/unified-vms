//! Canonical domain model for Unified VMS (PRD §4.3).
//!
//! A [`Device`] (NVR/DVR/IPC) is never a camera: it exposes one or more [`Channel`]s,
//! and channels are grouped by [`Site`]/[`Area`] and [`CameraGroup`] independently of
//! the physical topology. Stream addresses and credential handles are configuration
//! data, never part of display labels.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

mod alarm;
mod capability;
mod error;
mod ids;
mod layout;
mod live;
mod model;
mod permission;
mod ptz;
mod talk;
mod time;
mod vendor_account;

pub use alarm::*;
pub use capability::*;
pub use error::*;
pub use ids::*;
pub use layout::*;
pub use live::*;
pub use model::*;
pub use permission::*;
pub use ptz::*;
pub use talk::*;
pub use time::*;
pub use vendor_account::*;

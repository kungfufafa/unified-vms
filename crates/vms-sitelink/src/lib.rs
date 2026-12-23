//! Site Link reverse tunnel (docs/SITE_LINK.md, unit 1): a hub that makes an agent
//! behind NAT reachable from the center, keyed by site.
//!
//! Every connection opens with one newline-terminated line, and refusals are
//! `ERR <reason>`:
//!
//! - An agent sends `PAIR <code>` to redeem a one-time [`Code`]. The hub answers
//!   `OK <token>` and holds this connection as the site's session. When it closes,
//!   the site goes Offline.
//! - An agent sends `JOIN <token>` to park an idle connection in the site's pool.
//! - The center sends `SITE <site-id>`. The hub takes a parked connection, writes
//!   `GO` on it, answers the center `OK`, and from then on only copies bytes.

mod agent;
mod center;
mod code;
mod hub;
mod wire;

pub use agent::Agent;
pub use center::dial_site;
pub use code::{Code, InvalidCode};
pub use hub::{Hub, LinkState};
pub use wire::{LinkError, Refusal};

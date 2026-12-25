//! Site Link reverse tunnel (docs/SITE_LINK.md, unit 1): a hub that makes an agent
//! behind NAT reachable from the center, keyed by site.
//!
//! A hub bound with a [`HubIdentity`] speaks only TLS on both listeners. Agents and the
//! center pin its certificate's fingerprint, a [`CertPin`], and send the lines below only
//! once the handshake shows the hub holds that certificate. A hub bound without one speaks
//! plaintext, for tests.
//!
//! Every connection opens with one newline-terminated line, and refusals are
//! `ERR <reason>`:
//!
//! - An agent sends `PAIR <code>` to redeem a one-time [`Code`]. The hub answers
//!   `OK <token>` and holds this connection as the site's session. When it closes,
//!   the site goes Offline.
//! - An agent sends `JOIN <token>` to park an idle connection in the site's pool.
//!
//! The center's requests are `<VERB> <owner-token> <args>`, with the [`OwnerToken`] the
//! hub was bound with. The hub checks the token before it reads anything else and
//! answers `ERR unauthorized` to a missing or wrong one.
//!
//! - `MINT <owner-token> <site-id> <ttl-seconds>` issues a one-time code for the site.
//!   The hub answers `OK <code>`.
//! - `STATUS <owner-token> <site-id>` reads the site's link state. The hub answers
//!   `OK pending`, `OK online` or `OK offline`, and offline for a site it never issued
//!   a code for.
//! - `SITE <owner-token> <site-id>` asks for a byte stream to the site's agent. The hub
//!   takes a parked connection and writes `GO` on it. The agent answers `ACK` on that
//!   connection, which proves it is still there. Only then does the hub answer the
//!   center `OK`, and from then on it only copies bytes. A parked connection that does
//!   not answer is dropped and the next one is tried.

mod agent;
mod center;
mod code;
mod forward;
mod hub;
mod invite;
mod proxy;
mod throttle;
mod tls;
mod wire;

pub use agent::Agent;
pub use center::{dial_site, request_code, site_status};
pub use code::{Code, InvalidCode, InvalidOwnerToken, OwnerToken};
pub use forward::{SiteForward, forward_site};
pub use hub::{Hub, LinkState};
pub use invite::{InvalidInvite, Invite};
pub use proxy::proxy_to;
pub use tls::{CertPin, HubIdentity, IdentityPem, InvalidCertPin, InvalidIdentity, Wire};
pub use wire::{LinkError, Refusal};

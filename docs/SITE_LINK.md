# Site Link (Sambung Lokasi)

## Goal

Connect a remote site's cameras to the central Unified VMS over the internet, with
no network setup by the person at the site. At the shop, a person runs a small
helper, enters a short pairing code (or scans a QR), and the site's recorder appears
at the center. No IP addresses, ports, subnets, or VPN. The one-time setup that needs
some skill (making the hub reachable) is done once by the owner, never per site.

## Why this shape

The center already reaches a gateway over HTTP at an origin URL. `apps/desktop/src/gateway.rs`
holds an `origin` of `scheme://authority` and sends requests to `{origin}{path}`; the
test `remote_desktop_uses_gateway_catalog_permissions_and_video` already drives the
desktop against a remote gateway. A gateway already finds local devices and serves
their video. The only thing missing for many sites is that a shop gateway behind NAT
has no origin the center can reach.

So we add exactly one capability: a reachable **hub** that a shop gateway dials OUT to,
which gives that gateway an origin at the hub keyed by site. Everything else is reused.
This replaces vendor P2P (Easy4IP) with the owner's own hub. No vendor keys: P2P needs
a Dahua-issued service identity; Site Link needs only a hub the owner runs.

## Topology

- **Shop agent** = the existing gateway plus an outbound dialer. It reaches the local
  Dahua recorder and dials the hub. The person at the shop only enters a code.
- **Hub** = a small reachable relay the owner runs once (a cheap VPS or an always-on
  office box). It accepts agent reverse-connections, pairs each to a site by code, and
  proxies center to agent per site. The hub never parses HTTP; it splices bytes.
- **Center** = the desktop or web, unchanged. For a remote site it runs a small loopback
  forwarder (`forward_site` -> `SiteForward`): the site's gateway origin becomes
  `http://127.0.0.1:<port>`, and every connection to that port is tunnelled to the hub by
  site (`dial_site` + `splice`). A loopback origin means the HTTP client is untouched and
  the HTTPS-for-non-loopback rule never trips. Transport TLS later wraps the
  forwarder-to-hub hop only, never the loopback hop.

## Data shapes

`Site` already exists (`crates/vms-domain/src/model.rs`, `SiteId`). Devices belong to
a site. Add link state around it:

- `SiteLink { site: SiteId, state: LinkState, agent_version: String, last_seen: Instant }`
- `LinkState = Pending | Online | Offline` (a state machine, not loose booleans).
- `Pairing { code: Code, site: SiteId, expires_at: Instant, used: bool }` — one-time,
  short-lived.
- `Code` — a short human-typable token (unambiguous alphabet, no 0/O/1/I), a branded
  primitive parsed at the boundary.

Illegal states kept out: a `Pairing` is consumed exactly once; an agent connection is
bound to exactly one site; an unpaired connection carries no site and can reach no API.

## Transport decision (the reverse channel, agent to hub)

| Option | How | Verdict |
|---|---|---|
| A. Multiplexer (yamux / HTTP2) over one TCP | one connection, many streams | Most efficient, most new code or a heavy dependency. Revisit at scale. |
| B. Reverse connection pool | agent keeps a few outbound TCPs; the hub splices one per center request | **Chosen for v1.** Smallest change; `tiny_http` serves each spliced stream unchanged; HTTP/1.1 semantics the center already speaks. |
| C. Wrap WireGuard / Tailscale | an overlay network | Not "ours", a third-party account per site. Rejected for the built-in experience. |

Chosen: **B**. The hub is a reverse TCP proxy keyed by site, with code pairing. Both
ends get a raw duplex stream. The agent serves HTTP (`tiny_http`) over its side; the
center speaks HTTP over its side; the hub moves bytes and knows nothing of HTTP.

## Security (built in from unit 1, hardened in unit 5)

- The pairing code proves the site once. The hub then issues a long-lived site token
  the agent keeps in its secret store. A leaked code expires fast and is single-use.
- The agent-to-hub channel is TLS. The hub authenticates the agent by its site token.
- The center authenticates every request to the hub with one owner token, the secret
  the owner configures on the hub (`Hub::bind`). The data plane (`SITE`, a site's byte
  stream) and the control plane (`MINT` a pairing code, read a site's `STATUS`) are the
  same principal, the owner, so they share it. A missing or wrong token is refused
  `unauthorized` before the hub reads the rest of the request. The hub compares it in
  time that does not depend on the guess.
- No device credential ever reaches the hub. Device passwords stay at the agent, as
  they do in the gateway today.
- The shop gateway trusts the tunnel, so the center needs no sign-in per site. The agent's
  `proxy_to` targets the gateway's Site Link listener (`--site-link-listen` or
  `VMS_SITELINK_LISTEN`), which binds only a loopback address. A request there without a
  sign-in is served as the read-only owner: live video, recordings and snapshots of every
  camera, but no management, export, PTZ or audit log. The session never expires. The
  gateway's normal listener still requires a sign-in.

## Sequenced units (each ends in a check)

1. **Reverse-tunnel core** (`crates/vms-sitelink`): hub, agent, and pairing as a
   library. A center-style HTTP client reaches an agent-side handler through the hub
   after a code pairing, all on loopback, proven by `cargo test`. No device, no
   desktop, no cloud. This is the slice: the newest, riskiest part first.
2. Serve the real gateway API over the tunnel: the agent copies each spliced stream
   to the gateway's local address (`proxy_to`), so the gateway runs unchanged.
3. Center "Add site": generate code and QR, show status, point the remote-site origin
   at the hub, cameras auto-appear. The hub's side is a control plane on its center
   listener: `request_code` and `site_status`, authenticated by the owner token like
   `dial_site` and `forward_site`.
4. Agent packaging (Windows, macOS, Linux) and the shop installer with the code baked
   in; a hub deployment guide. The `sitelink-hub` and `sitelink-agent` binaries
   (`apps/sitelink`) and a loopback guide ([SITE_LINK_DEPLOY.md](SITE_LINK_DEPLOY.md)) are
   the first step.
5. Reconnect, liveness, many sites, auth hardening, agent auto-update.

## Slice boundary — unit 1 acceptance

- New crate `vms-sitelink` exposing `Hub`, `Agent`, `Pairing`.
- `Hub::bind(loopback_addr)`; `Agent::connect(hub_addr, code, handler)` where `handler`
  is given a raw duplex stream to serve; the center obtains a stream to a site through
  the `Hub` and speaks HTTP over it.
- Tests assert observable behaviour, not internals:
  - a paired request reaches the agent handler and its response returns to the center;
  - a wrong code is refused;
  - an expired code is refused;
  - a request for an unknown or unpaired site returns a clean "offline", not a hang;
  - a dropped agent connection surfaces as offline, and a reconnect restores service.
- `cargo test -p vms-sitelink` green. No network beyond loopback. No heavy new
  dependency: hand-rolled framing over `std::net`, plus crates already in the
  workspace.

## Non-goals (for the slice)

- Hub hosting and deployment. The slice runs hub and agent on loopback.
- Desktop and web UI. Added in unit 3.
- NAT hole-punching or peer-to-peer. The agent always dials the hub; the hub is the
  one reachable point.

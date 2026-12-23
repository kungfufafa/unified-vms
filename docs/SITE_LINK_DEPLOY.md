# Run the Site Link hub and agent

Site Link connects a shop's gateway to the center through a hub that the owner runs
([design](SITE_LINK.md)). This guide runs the hub, the shop gateway, and the shop agent as
three processes on one machine, on loopback.

Both hub listeners speak only TLS. The hub presents a self-signed certificate, and the agent
and the center trust it by its fingerprint, so an attacker on the network path cannot read
the owner token, the pairing codes, or the video. The hub ends TLS on each listener and
copies the bytes between them, so the hub itself sees them. It is the owner's own server.

## Build

Build both Site Link binaries. They need no GStreamer.

```sh
cargo build -p unified-vms-sitelink
```

The binaries are `target/debug/sitelink-hub` and `target/debug/sitelink-agent`. The gateway
links GStreamer, so build it with the
[gateway build prerequisites](../README.md#build-from-source) in place:

```sh
cargo build -p unified-vms-gateway
```

## Start the hub

The hub needs an owner token: 16 to 64 visible ASCII characters with no spaces. The center
presents the token on every request. Pass it in the `SITELINK_OWNER_TOKEN` environment variable
or in a file named by `--owner-token-file`. The hub never takes the token as a command-line
argument, because other local users can read the process list. The hub never logs the token.

```sh
openssl rand -hex 24 > owner-token.txt
target/debug/sitelink-hub --owner-token-file owner-token.txt
```

When both listeners are bound, the hub prints their real addresses and its certificate's
fingerprint on stdout:

```text
agent_addr=127.0.0.1:7700
center_addr=127.0.0.1:7701
fingerprint=3f1c…9a0e
```

The fingerprint is the SHA-256 of the hub certificate, in hex. Enter it as **Hub fingerprint**
in the desktop app's **Shop console**. Each agent gets it inside the invite a shop scans, or
with `--hub-fingerprint`.
It is not a secret. The Shop console refuses a hub that is not on loopback without its
fingerprint, so the owner token never crosses the network in the clear.

On its first start, the hub makes a self-signed certificate and saves it as `hub-cert.pem` and
`hub-key.pem` in its data folder. Later starts reuse them, so the fingerprint stays the same.
On Unix only the hub's user can read the key file. The hub never prints or logs the key. If
one of the two files goes missing, the hub stops rather than make a new certificate that no
agent pins. To use a certificate of your own, pass `--tls-cert` and `--tls-key` together.

| Flag | Environment variable | Default | Who connects |
| --- | --- | --- | --- |
| `--agent-listen ADDR` | `SITELINK_AGENT_LISTEN` | `127.0.0.1:7700` | Shop agents |
| `--center-listen ADDR` | `SITELINK_CENTER_LISTEN` | `127.0.0.1:7701` | The center |
| `--owner-token-file PATH` | `SITELINK_OWNER_TOKEN` (the token itself) | none, required | |
| `--data-dir PATH` | `SITELINK_DATA_DIR` | `sitelink-hub` in the app data folder | |
| `--tls-cert PEM` and `--tls-key PEM` | | the saved self-signed certificate | |

A flag overrides its environment variable. Port `0` picks a free port. Ctrl+C, SIGINT, or
SIGTERM stops the hub.

## Start the shop gateway

Start the gateway with a Site Link listener. The agent sends every tunnelled connection to
that listener.

```sh
target/debug/unified-vms-gateway --site-link-listen 127.0.0.1:8081
```

The gateway accepts only a loopback address for `--site-link-listen`. It serves requests on
that listener as the read-only owner, without a sign-in. Its normal `--listen` address still
requires a sign-in.

## Get a pairing code

A pairing code is 8 characters. It pairs one agent with one site, once, before it expires.
Get a code in one of two ways:

- In the desktop app, save the hub's center address, its fingerprint and the owner token in
  **Shop console**. Then open **Add shop** and select **Get code**.
- Run a demo script from [Try it on one machine](#try-it-on-one-machine). The script asks the
  hub's center listener for a code.

Also enter the hub's agent address that shops reach, such as `203.0.113.7:7700`, as **Shop
connection address** in **Shop console**. **Add shop** then shows a QR code of an invite: one
string that carries the hub's agent address, its fingerprint and the code.

```text
sitelink://v1/203.0.113.7:7700/3f1c…9a0e/K7Q2M9XD
```

An invite holds nothing secret. The fingerprint and the address are public, and the code works
once. Without a shop connection address, the QR code carries the code alone.

## Start the agent

The easy way is the invite. Run the agent at the shop with it:

```sh
target/debug/sitelink-agent --invite 'sitelink://v1/203.0.113.7:7700/3f1c…9a0e/K7Q2M9XD' \
    --gateway 127.0.0.1:8081
```

The agent dials the invite's address over TLS and trusts only the certificate its fingerprint
names. An invite always uses TLS. The agent refuses an invite given together with `--hub`,
`--hub-fingerprint`, `--code`, `--code-file` or `--insecure-plaintext`, or with their
environment variables.

You can also give the hub's agent address, its fingerprint, and the code separately:

```sh
echo K7Q2M9XD > code.txt
target/debug/sitelink-agent --hub 127.0.0.1:7700 --hub-fingerprint 3f1c…9a0e \
    --code-file code.txt --gateway 127.0.0.1:8081
```

| Flag | Environment variable | Default |
| --- | --- | --- |
| `--invite INVITE` or `--invite-file PATH` | `SITELINK_INVITE` | none |
| `--hub ADDR` | `SITELINK_HUB` | none, required without an invite |
| `--hub-fingerprint HEX` | `SITELINK_HUB_FINGERPRINT` | none, required without an invite |
| `--code-file PATH` or `--code CODE` | `SITELINK_CODE` | none, required without an invite |
| `--gateway ADDR` | `SITELINK_GATEWAY` | `127.0.0.1:8081` |

`--hub` takes the hub's agent address, not its center address. The agent trusts only the hub
certificate that `--hub-fingerprint` names. A hub that presents any other certificate gets
nothing, not even the code. Prefer `--code-file` or `SITELINK_CODE`. `--code` also works, but
it puts the code in the process list. `--invite` does too, so on a shared computer prefer
`--invite-file` or `SITELINK_INVITE`. When the agent pairs, it logs
`paired with the hub, serving the gateway`. When it cannot pair, it prints the reason and exits
with status 1.

The agent copies to the gateway in plaintext. The gateway's Site Link listener is on the
shop's loopback, so those bytes never cross the network. An agent given a `--gateway` that is
not on loopback still serves it, and logs a warning to keep that hop on a trusted local
network.

`--insecure-plaintext`, in place of `--hub-fingerprint`, talks to a plaintext hub without TLS.
It is for development against a hub built into a test, and the agent refuses it for a `--hub`
that is not on loopback (`127.0.0.0/8` or `::1`). The `sitelink-hub` binary has no plaintext
mode.

## Known limitations

- **The agent does not reconnect.** If the agent's session to the hub drops, the agent stops
  serving, and its process keeps running. A hub restart or a long network loss drops the
  session. The used code does not work again. Get a new code and restart the agent with it.
- **The hub keeps sites and codes in memory only.** A hub restart forgets every site and every
  unused code. Each shop then needs a new code.

## Try it on one machine

The demo scripts build the binaries and start the hub, a gateway, and an agent on loopback.
Each script makes a random owner token, reads the hub's fingerprint, and mints a code over TLS.
It sends `GET /api/health` through the tunnel and prints the gateway's answer. The hub and the
gateway use temporary data folders, and the gateway keeps its secrets in memory. Press Ctrl+C
to stop all three processes. The bash script needs `openssl`.

```powershell
.\scripts\sitelink-demo.ps1
```

```sh
bash scripts/sitelink-demo.sh
```

The scripts are a local demo, not an installer. `cargo test -p unified-vms-sitelink` runs the
same path in CI with the real hub and agent binaries and a stand-in gateway.

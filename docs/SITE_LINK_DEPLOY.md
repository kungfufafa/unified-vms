# Run the Site Link hub and agent

Site Link connects a shop's gateway to the center through a hub that the owner runs
([design](SITE_LINK.md)). This guide runs the hub, the shop gateway, and the shop agent as
three processes on one machine, on loopback.

> **Warning: do not bind the hub to a public interface yet.** The hub, the agent, and the
> center talk in plaintext. The owner token, the pairing codes, and the video cross the
> network unencrypted. Keep every listener on `127.0.0.1` until end-to-end TLS lands. TLS is
> the next unit.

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

When both listeners are bound, the hub prints their real addresses on stdout:

```text
agent_addr=127.0.0.1:7700
center_addr=127.0.0.1:7701
```

| Flag | Environment variable | Default | Who connects |
| --- | --- | --- | --- |
| `--agent-listen ADDR` | `SITELINK_AGENT_LISTEN` | `127.0.0.1:7700` | Shop agents |
| `--center-listen ADDR` | `SITELINK_CENTER_LISTEN` | `127.0.0.1:7701` | The center |
| `--owner-token-file PATH` | `SITELINK_OWNER_TOKEN` (the token itself) | none, required | |

A flag overrides its environment variable. Port `0` picks a free port. Ctrl+C, SIGINT, or
SIGTERM stops the hub.

After TLS lands, expose the hub with `--agent-listen 0.0.0.0:7700 --center-listen 0.0.0.0:7701`.
Until then, do not.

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

- In the desktop app, save the hub's center address and the owner token in **Shop console**.
  Then open **Add shop** and select **Get code**.
- Run a demo script from [Try it on one machine](#try-it-on-one-machine). The script asks the
  hub's center listener for a code.

## Start the agent

Run the agent at the shop with the hub's agent address and the code:

```sh
echo K7Q2M9XD > code.txt
target/debug/sitelink-agent --hub 127.0.0.1:7700 --code-file code.txt --gateway 127.0.0.1:8081
```

| Flag | Environment variable | Default |
| --- | --- | --- |
| `--hub ADDR` | `SITELINK_HUB` | none, required |
| `--code-file PATH` or `--code CODE` | `SITELINK_CODE` | none, required |
| `--gateway ADDR` | `SITELINK_GATEWAY` | `127.0.0.1:8081` |

`--hub` takes the hub's agent address, not its center address. Prefer `--code-file` or
`SITELINK_CODE`. `--code` also works, but it puts the code in the process list. When the agent
pairs, it logs `paired with the hub, serving the gateway`. When it cannot pair, it prints the
reason and exits with status 1.

## Known limitations

- **The agent does not reconnect.** If the agent's session to the hub drops, the agent stops
  serving, and its process keeps running. A hub restart or a long network loss drops the
  session. The used code does not work again. Get a new code and restart the agent with it.
- **The hub keeps sites and codes in memory only.** A hub restart forgets every site and every
  unused code. Each shop then needs a new code.
- **The transport is plaintext.** See the warning at the top of this guide.

## Try it on one machine

The demo scripts build the binaries and start the hub, a gateway, and an agent on loopback.
Each script makes a random owner token and mints a code. It sends `GET /api/health` through the
tunnel and prints the gateway's answer. The gateway uses a temporary data folder and in-memory
secrets. Press Ctrl+C to stop all three processes.

```powershell
.\scripts\sitelink-demo.ps1
```

```sh
bash scripts/sitelink-demo.sh
```

The scripts are a local demo, not an installer. `cargo test -p unified-vms-sitelink` runs the
same path in CI with the real hub and agent binaries and a stand-in gateway.

# Remote access to the Unified VMS gateway

Run the gateway on a machine that can reach the cameras. Choose one way to give clients an HTTPS
address without setting up a separate reverse proxy:

| Option | Who can connect | Requirements |
| --- | --- | --- |
| [Tailscale Serve](#tailscale-serve) | Authorized devices in your tailnet (recommended for private access) | Tailscale on the gateway and client devices, with tailnet HTTPS enabled |
| [Cloudflare Tunnel](#cloudflare-tunnel) | Browser users you authorize with Cloudflare Access | A domain on Cloudflare and a locally managed tunnel |
| [Built-in TLS](#built-in-tls) | Clients that can already reach the gateway host and port | A PEM certificate and private key, client trust, and existing network reachability |

Tunnels expose the gateway's web app and API, not the cameras' RTSP ports. Gateway users still
sign in with their Unified VMS accounts and are limited by their gateway permissions.

## First-time setup

Install the [gateway build prerequisites](../README.md#build-from-source). On the gateway host,
start it on loopback without any tunnel, TLS, or secure-cookie settings. The examples use a
separate `./gateway-data` catalog. If you already have a gateway, use its existing data
directory instead (omit `--data-dir` if you use the default):

```sh
cargo run --locked -p unified-vms-gateway -- --listen 127.0.0.1:8080 --data-dir ./gateway-data
```

Open <http://127.0.0.1:8080> **on the gateway host** and create the first administrator if needed.
Stop the gateway and keep using the same data directory. Bootstrap is disabled once TLS or
`--secure-cookies` is enabled. Do not expose this initial HTTP server through a tunnel or router.

For **Cloudflare Tunnel or Tailscale Serve**, restart with secure cookies and leave the origin
bound to loopback. Run the tunnel agent on the same host:

```sh
cargo run --locked -p unified-vms-gateway -- \
  --listen 127.0.0.1:8080 --data-dir ./gateway-data --secure-cookies
```

## Tailscale Serve

1. [Install and sign in to Tailscale](https://tailscale.com/kb/1017/install) on the gateway and
   client devices. Enable [HTTPS and MagicDNS](https://tailscale.com/kb/1153/enabling-https) for
   your tailnet. Limit access to the node's HTTPS port with your tailnet's grants or ACLs.
2. Check `tailscale serve status` and `tailscale funnel status` for any existing configuration
   on port 443 before running the [helper](../deploy/remote-access/tailscale-gateway.sh):

   ```sh
   bash deploy/remote-access/tailscale-gateway.sh
   ```

   This uses [Serve](https://tailscale.com/kb/1312/serve) in background mode to serve the gateway
   at the root of the node's HTTPS URL. If your OS requires administrator privileges for Serve,
   run it as an administrator or use your configured Tailscale operator.
3. Open the HTTPS address printed by Tailscale from an authorized tailnet device. To remove
   this listener, run `tailscale serve --https=443 off`.

The helper also accepts `funnel` as an explicit alternative to Serve. This requires
[Funnel permission](https://tailscale.com/kb/1223/funnel) and makes the gateway reachable
by **anyone on the internet**, with no Tailscale sign-in required. Use private Serve unless
you intend to publish the gateway; don't run both modes on the same port. To remove the
public listener, run `tailscale funnel --https=443 off`.

## Cloudflare Tunnel

Install [cloudflared](https://developers.cloudflare.com/cloudflare-one/networks/connectors/cloudflare-tunnel/downloads/)
on the gateway host. Create a [Cloudflare Access self-hosted application](https://developers.cloudflare.com/cloudflare-one/access-controls/applications/http-apps/self-hosted-public-app/)
for your chosen hostname and allow only the intended browser users **before** routing the
hostname through the tunnel. The hostname otherwise publishes the gateway on the internet.

```sh
cloudflared tunnel login
cloudflared tunnel create unified-vms
cp deploy/remote-access/cloudflared.yml "$HOME/.cloudflared/unified-vms.yml"
```

Edit the copy of the [template](../deploy/remote-access/cloudflared.yml): set `tunnel` to the
UUID printed when you created the tunnel, `credentials-file` to the absolute path of its
credentials JSON, and `hostname` to your Access application's hostname. Keep the credentials
private and leave `httpHostHeader` unset so the original browser Host reaches the gateway.
Replace `vms.example.com` in the following commands with the same hostname:

```sh
cloudflared tunnel --config "$HOME/.cloudflared/unified-vms.yml" ingress validate
cloudflared tunnel --config "$HOME/.cloudflared/unified-vms.yml" ingress rule https://vms.example.com/api/health
cloudflared tunnel route dns unified-vms vms.example.com
cloudflared tunnel --config "$HOME/.cloudflared/unified-vms.yml" run unified-vms
```

Open the HTTPS hostname, sign into Cloudflare Access, then sign into the gateway. For continuous
access, [run cloudflared as a service](https://developers.cloudflare.com/cloudflare-one/networks/connectors/cloudflare-tunnel/do-more-with-tunnels/local-management/as-a-service/)
using the same configuration. Stop the connector and remove the hostname's DNS route when
retiring this setup. The connected desktop client cannot complete the browser's Access sign-in;
use private Tailscale Serve or built-in TLS for the desktop client instead.

## Built-in TLS

No tunnel is needed if the clients can already reach the gateway host over a private LAN or VPN.
Use a certificate trusted by those clients, with a Subject Alternative Name that matches the DNS
name or IP in their URL. Put the server certificate followed by any intermediates in the PEM
certificate file. The key must be an unencrypted PKCS#8 or RSA PEM private key readable only by
the gateway process and its administrators.

Start the gateway with both TLS flags. Replace the example IP with the gateway's actual private
interface address and allow TCP 8443 only from the intended clients in the host firewall:

```sh
cargo run --locked -p unified-vms-gateway -- \
  --listen 192.168.1.50:8443 --data-dir ./gateway-data \
  --tls-cert /path/to/fullchain.pem --tls-key /path/to/key.pem
```

This listener serves only HTTPS and automatically enables secure session cookies. Open
`https://192.168.1.50:8443` if that IP is in your certificate, or use the matching DNS name.
TLS does not open firewall ports, traverse NAT, or manage certificate renewals. Restart the
gateway after replacing its certificate or key. Prefer a private bind/firewall over exposing
the gateway directly to the public internet.

For a loopback smoke test, use the [certificate helper](../deploy/remote-access/make-test-cert.sh)
with Bash and OpenSSL 1.1.1 or newer. Give it a new directory so it cannot overwrite existing
keys. This self-signed certificate is for testing, not normal browser or desktop use:

```sh
bash deploy/remote-access/make-test-cert.sh ./gateway-test-tls IP:127.0.0.1,DNS:localhost
cargo run --locked -p unified-vms-gateway -- \
  --listen 127.0.0.1:8443 --data-dir ./gateway-test-data --ephemeral-secrets \
  --tls-cert ./gateway-test-tls/cert.pem --tls-key ./gateway-test-tls/key.pem
```

From another terminal, `curl --fail --cacert ./gateway-test-tls/cert.pem https://127.0.0.1:8443/api/health`
should return JSON with `"status":"ok"`. The test does not create an administrator; stop the test
gateway and remove the isolated data and certificate directories when finished.

## Verify remote access

- Open `https://YOUR-GATEWAY/api/health` from the intended client network. Expect JSON with
  `"status":"ok"` and `"needs_bootstrap":false` for a configured gateway. An Access-protected
  hostname requires browser sign-in before this check.
- Sign into the web app and open a camera's live view and recording playback. These use
  long-lived HTTP MJPEG responses (not WebSockets). If health works but video stalls, check for
  buffering, caching, or response time limits in the access path. Bypass CDN caching for the
  gateway hostname if you have rules that cache dynamic responses.
- If a browser write returns a cross-origin error, check that the proxy preserves the public
  `Host` (including any nondefault port) and that the browser uses the same HTTPS origin for
  the app and API.
- For the connected desktop app, set `UVMS_GATEWAY_URL` to the trusted HTTPS origin (no path)
  before launching it. For browser push notifications, follow the
  [browser setup notes](../README.md#browser-and-phone-access-optional).

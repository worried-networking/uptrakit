---
title: Zero-Configuration Service Discovery
weight: 250
description: Uptrakit supports automatic controller discovery on the local network using mDNS/DNS-SD, allowing agents and services to find the controller without an explicit URL flag.
---

# Zero-Configuration Service Discovery

Uptrakit supports automatic controller discovery on the local network using mDNS/DNS-SD. When enabled, the
controller advertises itself as `_uptrakit._tcp.local.`, and services (agent, SSH agent, MQTT) find it
automatically without requiring an explicit `--url` flag. This simplifies initial setup on trusted LANs
where the controller and services run on the same network segment.

## Quick Start

1. **Enable zeroconf on the controller.** Either pass the `--zeroconf` flag at startup:

   ```sh
   uptrakit-controller --zeroconf
   ```

   Or enable it via the web UI: **Global Settings > Zero-Configuration Discovery > Enable**.

   The controller logs its CA fingerprint at startup:

   ```text
   INFO mDNS advertising enabled. CA fingerprint: SHA256:a1b2c3d4e5f6...
   INFO Verify this fingerprint on connecting services to prevent MITM.
   ```

2. **Start services without `--url`.** Services automatically browse for the controller:

   ```sh
   uptrakit-agent
   ```

   The service logs the discovered controller and its CA fingerprint:

   ```text
   INFO browsing for controller via mDNS (_uptrakit._tcp.local.)...
   WARN Discovered controller via mDNS at https://192.168.1.100:8443
   WARN CA fingerprint: SHA256:a1b2c3d4e5f6...
   WARN Verify this matches the controller's fingerprint to prevent MITM.
   WARN Use --tofu-fingerprint to enforce verification automatically.
   ```

3. **Verify the CA fingerprint.** Compare the fingerprint shown in the controller logs with the fingerprint
   shown in the service logs. They must match. If they do not match, an attacker may be impersonating the
   controller on the network. Stop the service and investigate.

## Strict Fingerprint Verification

For automated deployments or stricter security, pass the expected CA fingerprint to the service:

```sh
uptrakit-agent --tofu-fingerprint a1b2c3d4e5f6...
```

The service will abort immediately if the discovered CA fingerprint does not match the provided value. This
prevents any possibility of connecting to a spoofed controller.

You can also combine `--tofu-fingerprint` with `--url` to skip mDNS entirely while still using fingerprint
pinning:

```sh
uptrakit-agent --url https://controller.example.com:8443 --tofu-fingerprint a1b2c3d4e5f6...
```

## Reverse Proxy Setup

When the controller is behind a reverse proxy, the mDNS-resolved IP address and port may not be the correct
endpoint for services to connect to. Use the URL and PKI address overrides to advertise the correct values:

```sh
uptrakit-controller --zeroconf \
  --zeroconf-url https://proxy.example.com:443 \
  --zeroconf-pki-addr http://pki.internal:8080
```

These overrides can also be configured via the web UI (**Global Settings > Zero-Configuration Discovery**) or
the REST API:

```sh
curl -X PUT https://controller:8443/api/v1/global-settings/zeroconf \
  -H "Authorization: Bearer <token>" \
  -H "Content-Type: application/json" \
  -d '{"url": "https://proxy.example.com:443", "pki_addr": "http://pki.internal:8080"}'
```

When a URL override is configured, services use that URL instead of constructing one from the mDNS-resolved
address. The CA fingerprint is still advertised and verified as normal.

Changes to zeroconf settings require a controller restart to take effect.

## CLI Login Discovery

`uptrakit auth login` also uses zeroconf discovery, but only as a one-off browse
at login time. This is the CLI, not the agent/SSH-agent/MQTT services above, and
it does not persist a `discovery.json` cache. The CLI first looks for a server
to offer at the `Server URL` prompt, and browses only when it has none:

- `--server` given: discovery is skipped.
- A profile is selected with `--profile <name>` and exists: the prompt offers
  that profile's server.
- No `--profile`, and a default profile exists: the prompt offers the default
  profile's server.
- No default profile, but the store holds exactly one entry (a profile or a
  pin-only CA entry): the prompt offers that entry's server.
- The store is empty, or holds more than one entry and none is the default: the
  CLI browses. An all-pin-only store is treated like a bare login, so one
  pin-only entry is offered and several entries trigger discovery.
- `--profile <name>` for a name that does not exist yet, in a store that already
  holds a full profile: no discovery. The CLI asks for the `Server URL:` by
  hand, so a new profile name does not inherit another Controller's server.

When the CLI does browse:

- The CLI browses for `_uptrakit._tcp.local.` for up to 10 seconds. A responding controller typically surfaces
  in the results about 2 seconds after its reply arrives, giving other advertisers on the network a short grace
  window to answer too.
- **One controller found** -- the CLI prints the discovered URL and its advertised CA fingerprint, then asks
  `Use this controller? [y/N]`.
- **Multiple controllers found** -- the CLI lists them by number and prompts you to pick one.
- **Nothing found, declined, or an invalid selection** -- the CLI falls back to a manual `Server URL:` prompt.
- Discovery requires an interactive terminal. Non-interactive logins (scripts, CI) must pass `--server <url>`
  explicitly, and `--tofu=<fingerprint>` as well if you also want fingerprint pinning without a prompt.

**Trust asymmetry.** Accepting a discovered controller and typing the same URL in by hand are not equivalent:

- **Accept a discovered controller** -- the CLI automatically runs the
  interactive TOFU (trust-on-first-use) ceremony. It fetches the controller's CA
  and cross-checks it against the mDNS-advertised fingerprint. Nothing is saved
  at that point. The accepted CA pin is stored with the profile only after the
  login succeeds. If the login fails or you abort, no profile or pin is stored.
  If the Controller had already granted the token, that token stays live there.
  The CLI prints how to revoke it when a later step fails. It does not when you
  abort, or when the connection drops while the CLI waits for the token. In that
  case, look for a leftover token with `uptrakit auth token list` after the next
  login.
- **Decline and type the URL manually** (even the exact same URL) -- no TOFU
  ceremony runs unless you pass `--tofu` on the `login` command. The connection
  uses the CA pin already stored for that server, if any, otherwise system trust
  roots. Without `--tofu` or `--insecure`, the CLI prints a hint about `--tofu`
  on this path. The hint mentions only system trust roots, also when a stored
  pin applies.

See [CLI Usage Guide](cli-usage.md#authentication) for the full flag reference and
[Zero-Configuration Discovery Security: CLI Trust Flow](../security/zeroconf-discovery.md#cli-trust-flow) for the
trust model.

## Cache Behaviour

After the first successful discovery, the resolved URL and CA fingerprint are saved to `discovery.json` in the
service's state directory. On subsequent restarts, the service reuses the cached result without performing a new
mDNS browse. This provides two benefits:

- **Faster startup** -- no 10-second mDNS browse timeout on every restart.
- **Resilience** -- once the correct controller is cached, subsequent restarts are immune to mDNS spoofing.

To force a fresh discovery (for example, after moving the controller to a new address), clear the cache:

```sh
uptrakit-agent --clear-discovery-cache
```

This removes `discovery.json` and triggers a new mDNS browse on startup.

## When NOT to Use Zero-Configuration Discovery

Zero-configuration discovery relies on mDNS, which is LAN-scoped and unauthenticated. It is designed for
trusted network environments such as home labs and private infrastructure. Do not use it when:

- **The network is untrusted.** On shared or public networks, an attacker on the same LAN can spoof mDNS
  responses and impersonate the controller.
- **Services connect over WAN.** mDNS does not traverse routers. For WAN deployments, use `--url` with the
  controller's public address.
- **High-security environments.** Use explicit `--url` combined with `--ca-cert` (providing the CA certificate
  directly) to eliminate any trust-on-first-use window.

For these scenarios, always specify the controller URL explicitly:

```sh
uptrakit-agent --url https://controller.example.com:8443 --ca-cert /path/to/ca.pem
```

## Troubleshooting

**No controller found via mDNS discovery:**

- Verify that zeroconf is enabled on the controller (`--zeroconf` flag or web UI toggle).
- Ensure UDP port 5353 is open on both the controller and service hosts. mDNS uses multicast UDP on port 5353.
- Confirm both hosts are on the same network segment. mDNS does not traverse routers unless multicast routing
  is explicitly configured.
- On Linux, verify that the firewall allows multicast traffic:

  ```sh
  sudo iptables -L -n | grep 5353
  ```

**Service connects to the wrong controller:**

- Clear the discovery cache and re-discover:

  ```sh
  uptrakit-agent --clear-discovery-cache
  ```

- Use `--tofu-fingerprint` to pin the expected CA fingerprint and reject any mismatch.

**Zeroconf was working but stopped after a controller move:**

- The service is using the cached `discovery.json` with the old address. Clear the cache:

  ```sh
  uptrakit-agent --clear-discovery-cache
  ```

**CA fingerprint mismatch between controller and service logs:**

- This indicates a potential man-in-the-middle attack. Stop the service immediately and investigate. Do not
  proceed until the fingerprints match. See
  [Zero-Configuration Discovery Security](../security/zeroconf-discovery.md) for details.

## Related Documentation

- [Zero-Configuration Discovery (Development)](https://github.com/worried-networking/uptrakit/tree/main/docs/development/) -- architecture and internals
- [Zero-Configuration Discovery Security](../security/zeroconf-discovery.md) -- threat model and mitigations
- [TOFU and TLS Hardening](../security/tofu-tls.md) -- fingerprint pinning and TLS verification

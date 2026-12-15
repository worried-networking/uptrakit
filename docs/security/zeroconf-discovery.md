---
title: Zero-Configuration Discovery Security
weight: 180
description: Threat model and security mitigations for Uptrakit's mDNS/DNS-SD zero-configuration discovery feature.
---

# Zero-Configuration Discovery Security

This document describes the threat model and security mitigations for Uptrakit's mDNS/DNS-SD zero-configuration
discovery feature. For setup instructions, see
[Zero-Configuration Discovery (End-User)](../end-user/zeroconf-discovery.md). For implementation details, see
[Zero-Configuration Discovery (Development)](https://github.com/worried-networking/uptrakit/tree/main/docs/development/).

## Threat Model

mDNS (RFC 6762) operates over multicast UDP on the local network segment. It is inherently unauthenticated --
any device on the same LAN can respond to mDNS queries. DNS-SD (RFC 6763) builds service discovery on top of
mDNS but does not add authentication.

This means that an attacker with access to the same network segment can:

1. **Spoof mDNS responses.** The attacker advertises a fake `_uptrakit._tcp.local.` service pointing to their
   own host.
2. **Present their own CA.** The attacker runs a rogue controller that serves its own CA certificate during the
   TOFU bootstrap.
3. **Intercept service enrollment.** The service enrolls with the attacker's controller instead of the
   legitimate one, giving the attacker control over the service.

This is a classic man-in-the-middle (MITM) scenario that applies to all mDNS-based discovery protocols.
Uptrakit mitigates this through CA fingerprint verification and cache persistence.

## Mitigations

### 1. CA Fingerprint Verification

The controller includes its CA certificate fingerprint (`ca_fp`) in the mDNS TXT record. When a service
discovers a controller, it logs the fingerprint prominently:

```text
WARN CA fingerprint: SHA256:a1b2c3d4e5f6...
WARN Verify this matches the controller's fingerprint to prevent MITM.
```

The controller also logs its fingerprint at startup:

```text
INFO mDNS advertising enabled. CA fingerprint: SHA256:a1b2c3d4e5f6...
```

The user compares these two values out-of-band (visually, over a trusted channel). If they match, the
discovered controller is authentic. If they do not match, a MITM attack may be in progress.

When the discovered `ca_fp` is present, the service implicitly enables TOFU mode with the discovered
fingerprint as the expected value. This means `bootstrap_ca()` verifies the downloaded CA certificate against
the fingerprint before accepting it. An attacker who spoofs the mDNS response but cannot produce a CA
certificate matching the legitimate controller's fingerprint will be rejected automatically.

However, if the attacker also controls the `ca_fp` value in the spoofed TXT record (which they do, since mDNS
is unauthenticated), they can set it to match their own CA. This is why out-of-band verification or
`--tofu-fingerprint` is essential.

### 2. Strict Fingerprint Pinning (`--tofu-fingerprint`)

For environments where out-of-band verification is impractical or insufficient, the `--tofu-fingerprint` flag
provides strict verification:

```sh
uptrakit-agent --tofu-fingerprint a1b2c3d4e5f6...
```

The service compares the CA certificate downloaded during TOFU bootstrap against this pinned fingerprint.
If the fingerprint does not match, the service aborts immediately. This defeats MITM attacks regardless of
mDNS spoofing, because the attacker cannot produce a CA certificate that matches the legitimate controller's
fingerprint.

The `--tofu-fingerprint` value takes precedence over any fingerprint discovered via mDNS.

### 3. Cache Persistence

After the first successful discovery, the resolved URL and CA fingerprint are saved to `discovery.json` in
the service's state directory. On subsequent restarts, the service loads the cached result directly -- it does
not perform a new mDNS browse.

This means that even if an attacker begins spoofing mDNS responses after the initial discovery, existing
services are unaffected. The attack window is limited to the first connection of a new service.

### 4. Secure File Permissions

The `discovery.json` cache file is written with `0o600` permissions (owner read/write only) via
`uptrakit_directories::write_secure_file_str()`. This prevents other users on the same host from reading or
tampering with the cached discovery result.

## CLI Trust Flow

`uptrakit auth login` uses a different trust flow than the agent/SSH-agent/MQTT services described above: the
CLI performs a one-off browse with no persisted discovery cache, and treats the mDNS-advertised CA fingerprint
(`ca_fp`) as a consistency cross-check rather than a MITM defense.

- **The trust gate.** The only thing that establishes trust is the interactive fingerprint confirmation --
  accepting `Trust this CA? [y/N]` after comparing the printed fingerprint out-of-band -- or an explicit
  `--tofu=<fingerprint>` supplied on the command line. Nothing else pins the CA.
- **The advertised fingerprint is a consistency cross-check, not MITM protection.** An attacker who controls
  both the mDNS responder and the controller endpoint can set `ca_fp` in the spoofed TXT record to match their
  own CA, passing the cross-check trivially. What the cross-check does catch is split control (a legitimate
  advertisement whose CA has since diverged from the URL it points at) and stale or misconfigured
  advertisements.
- **The cross-check hard-fails only when no explicit fingerprint was supplied.** Passing `--tofu=<fp>` makes
  that fingerprint authoritative -- a mismatch against the mDNS-advertised value is logged as a warning, never a
  hard failure. A stale or forged TXT record therefore cannot be used to deny a login that is otherwise
  correctly pinned.
- **Non-TTY logins with no server configured fail closed before browsing.** The
  rule applies when stdin is not a terminal, `--server` is not given, and no
  stored profile offers a server for the prompt. The CLI then refuses to start
  an mDNS browse at all, including when `--insecure` is also passed. An
  unattended script can never silently accept whatever responds on the LAN.
- **The stored-CA rotation gate is not bypassed by discovery.** The CLI collects
  the CA pins of the stored entries (full profiles and pin-only entries) whose
  server equals the discovered, normalized URL. The candidate pin is the pin of
  the profile being logged in under when it has one, otherwise the pin the
  matching entries agree on. If a candidate pin exists and the server now
  presents a different CA, `auth login` still hard-fails with the standard
  rotation error. A discovery-driven login carries no special permission to
  overwrite stored trust. Before the login result is written, the CLI recomputes
  the candidate pin under the store lock. If a concurrent `auth ca trust` or
  `auth ca forget` changed it, nothing is stored.
- **A discovered URL passes the same structural gate as a typed one.** The
  zeroconf parser adopts the TXT `url` property verbatim, and any responder on
  the LAN controls it. The CLI therefore does not use it as received. `login()`
  runs it through `capture_server_url(&url, ServerUrlSource::Discovery)`. That
  function requires an `http` or `https` scheme and a host, and rejects
  userinfo, a query string, and a fragment. Then it normalizes the URL (trailing
  slash removed, default port dropped). A discovered URL that fails the gate
  fails the login and names discovery as the source. Profile names, server
  matching, and CA pin lookups also use the normalized form. A Controller
  advertised as `https://host:443` and the same Controller typed as
  `https://host` are therefore one server.

### Interrupted logins and discovery re-entry

A login writes nothing to the CLI store until it succeeds. The CLI persists the
profile, the token, and the CA pin that the confirmation ceremony accepted
together, in one locked write. That write happens after the Controller has
granted the token and the CLI has read the account email. The operator can
approve the CA prompt but close the terminal before authorizing in the browser,
or a step before the write can fail. The store is then exactly as it was: there
is no half-pinned state for the next discovery to collide with.

The write covers two files, credentials first. A crash or a write error between
the two files can leave the new token stored without the matching profile
update. For a new profile, that token is an orphaned credential. Such a failure
never adds a pin or a profile. On the next run the CLI discovers again. A
different responder is judged against the pins that were stored before, not
against anything the interrupted run established.

A stored pin for that server can differ from the CA the responder presents. The
rotation gate above then bails with the standard "Controller CA has changed"
error rather than silently re-pinning. To recover, do one of these:

- To accept the new CA for every stored entry of that server, run
  `uptrakit auth ca trust --server <url> --tofu=<fingerprint>`. The error
  message names this command with the URL and the fingerprint filled in.
- To clear the stored pins for that server and start over from an unpinned
  state, run `uptrakit auth ca forget --server <url>`.

## Recommendations for High-Security Environments

For environments where mDNS-based discovery is not appropriate, Uptrakit supports fully explicit configuration
that eliminates any trust-on-first-use window:

### Option 1: Explicit URL with CA certificate (no TOFU, no mDNS)

```sh
uptrakit-agent --url https://controller.example.com:8443 --ca-cert /path/to/ca.pem
```

The service uses the provided CA certificate directly for TLS verification. No mDNS browsing or TOFU
bootstrap occurs.

### Option 2: Explicit URL with fingerprint pinning (TOFU with pinning, no mDNS)

```sh
uptrakit-agent --url https://controller.example.com:8443 --tofu-fingerprint a1b2c3d4e5f6...
```

The service downloads the CA certificate via TOFU but verifies it against the pinned fingerprint before
accepting it. No mDNS browsing occurs.

### Option 3: Disable zeroconf at compile time

When the `zeroconf` feature is disabled, the `--url` flag becomes mandatory and all mDNS code is compiled
out. This eliminates any possibility of accidental mDNS-based discovery.

## Summary

| Scenario                          | mDNS |  TOFU  | Attack surface                                             |
| --------------------------------- | :--: | :----: | ---------------------------------------------------------- |
| `--url` + `--ca-cert`             |  No  |   No   | None (fully pinned)                                        |
| `--url` + `--tofu-fingerprint`    |  No  | Pinned | First connection only; fingerprint verified                |
| `--url` (no cert, no fingerprint) |  No  |  Yes   | First connection; user must verify CA manually             |
| No `--url` (mDNS discovery)       | Yes  | Pinned | First connection; fingerprint from mDNS TXT record         |
| No `--url` + `--tofu-fingerprint` | Yes  | Pinned | First connection; user-provided fingerprint overrides mDNS |

Zero-configuration discovery is designed for trusted LAN environments (home lab, private infrastructure) where
the convenience of automatic discovery outweighs the risk of mDNS spoofing. For untrusted networks, WAN
deployments, or regulated environments, use explicit `--url` with `--ca-cert` or `--tofu-fingerprint`.

## Related Documentation

- [Zero-Configuration Discovery (End-User)](../end-user/zeroconf-discovery.md) -- setup instructions
- [Zero-Configuration Discovery (Development)](https://github.com/worried-networking/uptrakit/tree/main/docs/development/) -- architecture and internals
- [TOFU and TLS Hardening](tofu-tls.md) -- `TofuVerifier` and fingerprint pinning details
- [Secrets and Encryption](secrets-and-encryption.md) -- general encryption and credential handling
- [Security Architecture](security-architecture.md) -- overall security design

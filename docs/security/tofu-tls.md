---
title: TOFU and TLS Hardening
weight: 60
description: Four explicit TOFU modes, trust composition options, ServerName binding, and operator override semantics for Uptrakit Agents and Services.
---

# TOFU and TLS Hardening

## Overview

Uptrakit Agents and Services verify the Controller's TLS certificate via one of four explicit modes selected at boot.
The historical bare `--tofu` flag is removed; mode is determined by which CLI flag is present.

## Modes

| Flag                          | Mode              | Server-cert check                                                     | `ServerName`                                 |
| ----------------------------- | ----------------- | --------------------------------------------------------------------- | -------------------------------------------- |
| (none)                        | `system`          | Trust composition store; chain + expiry + key-usage required          | Enforced                                     |
| `--tofu-fingerprint=<sha256>` | `pin-fingerprint` | Any chain accepted iff CA bundle SHA-256 matches                      | Enforced; opt-out via `--tofu-skip-hostname` |
| `--tofu-spki=<sha256>`        | `pin-spki`        | Any chain accepted iff any cert's `SubjectPublicKeyInfo` hash matches | Enforced; opt-out via `--tofu-skip-hostname` |
| `--tofu-insecure`             | `insecure-tofu`   | Accept any chain; `WARN` every connection                             | Off (forced)                                 |

Each `pin-*` / insecure flag conflicts with `--ca-cert` and `--pki-addr`.
`--tofu-skip-hostname` requires a `pin-*` or `--tofu-insecure` flag.

## Trust composition

| Flag                   | Effect                                                          |
| ---------------------- | --------------------------------------------------------------- |
| (none, default)        | Controller-CA bundle only (today's behavior).                   |
| `--trust-public-roots` | Add compiled-in `webpki-roots`.                                 |
| `--trust-native-roots` | Add OS root store via `rustls-native-certs` at process startup. |

Native roots are loaded once at startup. To pick up OS-level changes (admin pushes new corporate root), restart the Agent.

## Persistence semantics

- **`pin-fingerprint`**: on first successful connection where the fetched CA bundle's SHA-256 matches
  `--tofu-fingerprint`, the bundle is persisted to `service.json` as if `--ca-cert` had been used.
  Subsequent reconnects use the `system` verifier with the bundle in the root store. The flag is no longer
  required after persistence; if supplied on a later run, the on-disk bundle is validated against it and a
  mismatch fails startup.
- **`pin-spki`**: same persistence flow. The matched SPKI hash is stored alongside the bundle so future
  renewals validating via the same flag confirm key continuity.
- **`insecure-tofu`**: stateless TOFU by default — every reconnect re-fetches the bundle, no persistence,
  `WARN` log every connection. To persist, supply `--tofu-fingerprint-acknowledge=<sha256>` matching the
  fingerprint observed on the previous run. Mismatch → exit non-zero with both fingerprints logged at `ERROR`.

## ServerName binding

Server-cert SAN must include the dialed hostname. Disable with `--tofu-skip-hostname` (only valid alongside
a `pin-*` mode; implied by `--tofu-insecure`). Use case: development with IP addresses or hostnames not in
the cert SAN.

## Examples

LE-fronted Controller:

```sh
uptrakit-agent --trust-public-roots
```

Self-signed Controller, fingerprint-pin first contact:

```sh
uptrakit-agent \
  --tofu-fingerprint=aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66:77:88:99:aa:bb:cc:dd:ee:ff:00:11:22:33:44:55:66:77:88:99
```

SPKI-pin (survives cert renewals):

```sh
uptrakit-agent \
  --tofu-spki=11:22:33:44:55:66:77:88:99:00:aa:bb:cc:dd:ee:ff:11:22:33:44:55:66:77:88:99:00:aa:bb:cc:dd:ee:ff
```

Development against a Controller serving IP-only:

```sh
uptrakit-agent --tofu-insecure # implies --tofu-skip-hostname; WARN logged
```

Corporate internal CA Agent:

```sh
uptrakit-agent --trust-native-roots
```

## CLI CA Trust

The `uptrakit` CLI uses a separate Trust-On-First-Use mechanism for connecting to Controllers
with internally-generated (self-managed) CAs. This is distinct from TOFU mode, which is
scoped to Services (Agents, MQTT, etc.).

### Where the pin is stored

The CA pin is stored **per auth profile**. Each entry in the CLI's `config.json`
has its own optional `ca_pem` (a PEM certificate, absent for system roots). A
full profile is an entry with an email and a token. A **pin-only entry** has a
server and a pin, but no email and no token. When a pin applies, the connection
trusts only that pin and no system roots. When none applies, it uses system
roots. See [Auth profiles](../end-user/cli-usage.md#auth-profiles) for the
profile model.

When several entries name the same Controller, the CLI treats the pin as a
property of the Controller:

- A command that runs as a profile uses that profile's own pin when it has one.
- Otherwise the CLI looks at the pins of all entries for that server. If they
  all agree, that pin applies. If two entries for one server hold different
  pins, the command fails and names the entries. To recover, run `auth ca trust`
  for the server to give them all the same pin, or `auth remove` one of them.
- `auth ca trust` and `auth ca forget` always act on every entry for the server,
  so they cannot create such a disagreement.

### Commands

| Command                                               | Purpose                                                                                                                                                     |
| ----------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `uptrakit auth login --tofu`                          | Bootstrap CA trust during login; confirms the fingerprint interactively                                                                                     |
| `uptrakit auth login --tofu=<fp>`                     | Non-interactive bootstrap with fingerprint verification                                                                                                     |
| `uptrakit auth ca trust`                              | Rotate CA trust for a server that already has an entry: re-pins every entry for that server (interactive confirmation)                                      |
| `uptrakit auth ca trust --tofu=<fp>`                  | Non-interactive rotation                                                                                                                                    |
| `uptrakit auth ca trust --server <url> --tofu[=<fp>]` | First contact without logging in: when no entry matches the server, creates a pin-only entry that holds the pin (named after the host)                      |
| `uptrakit auth ca status`                             | Show the stored CA fingerprint of each entry for the target server (or of every entry when there is no selector and no default profile)                     |
| `uptrakit auth ca forget`                             | Remove stored trust for a server: clears the pin of full profiles, deletes pin-only entries; fails when no entry for the server holds trust; needs a target |

The three `auth ca` commands send no token. They pick the Controller from
`--server <url>`, or from `--profile <name>` (the server of that entry), or from
the default profile. `--server` together with a `--profile` that names an entry
on a different server is an error. `UPTRAKIT_PROFILE` naming a profile that does
not exist is ignored with a notice when `--server` is given as a flag. Without
`--tofu`, `auth ca trust` fails when no entry matches the server. First contact
with an unknown server must be requested deliberately with `--tofu`. When an
entry matches, the command pins that entry after confirmation, also if the entry
had no pin before.

`auth ca trust` and `auth ca forget` print their notices and their success line
to stderr and leave stdout empty.

### First-contact entry points

Trust on first use happens through three deliberate entry points. A bare
`auth ca trust` (without `--tofu`) also sets the first pin of a stored profile
that has none, after the same confirmation.

1. `uptrakit auth login --tofu` or `--tofu=<fp>`: the CLI fetches the Controller
   CA, verifies or confirms the fingerprint, and stores the pin in the profile
   that the login writes.
2. `uptrakit auth ca trust --server <url> --tofu` or `--tofu=<fp>`: creates a
   pin-only entry when no entry matches `<url>`. The next successful
   `auth login` to that Controller absorbs the entry: the profile takes over the
   pin, and the same write deletes the entry. Logging in under the pin-only
   entry's own name (`--profile <name>`) upgrades that entry in place.
3. `uptrakit auth login` with a Controller that you accepted from zeroconf
   discovery. The CLI runs the same interactive ceremony as `--tofu` even though
   you passed no flag, unless `--insecure` is set. See [Zero-Configuration
   Discovery Security](zeroconf-discovery.md#cli-trust-flow).

A bare `--tofu` (no fingerprint) asks for confirmation on a terminal and fails
without one:

```text
--tofu requires interactive confirmation when no fingerprint is provided
```

Unattended hosts pass `--tofu=<fp>`. The CA is fetched and confirmed before
anything is written. If you decline, the fingerprint does not match, or the
fetch fails, nothing is stored.

`auth ca trust` remains the **rotation** tool. It is server-scoped: one command
re-pins every entry for the Controller whose CA rotated, whatever their profile
names. If a stored pin cannot be parsed, the rotation check cannot compare
against it. `auth ca trust` then prints a warning and replaces the pin, after
the usual fingerprint check or confirmation.

### Fingerprint format

SHA-256 of the CA certificate's DER bytes, encoded as 64-character lowercase hex.
This matches the fingerprint shown in Dashboard → Global Settings. Accepts a `sha256:` prefix.
Example: `e3676c6137dada24f41974e2fb62546dadc2c6d6b831e4bb2635393218c64ce4`

### CA rotation recovery

```sh
# Interactive (fingerprint visible in Dashboard > Global Settings)
uptrakit auth ca trust

# Non-interactive (CI)
uptrakit auth ca trust --tofu=<fingerprint>

# The same, against a Controller other than the default profile's
uptrakit auth ca trust --server https://uptrakit.example.com --tofu=<fingerprint>

# Migration to public CA (Let's Encrypt)
uptrakit auth ca forget
```

`auth ca trust` without `--server` or `--profile` acts on the default profile's
server. `auth ca forget` also needs a target (`--server`, `--profile`, or a
default profile). When none of that server's entries holds a pin or is a
pin-only entry, it fails with:

```text
no stored profile for server '<url>' holds CA trust; there is nothing to forget
```

`auth login --tofu` deliberately fails when a stored pin for the server differs
from the fetched CA, even when an explicit fingerprint is supplied. Use
`auth ca trust` for rotation.

### Upgrading from a single CA pin

Earlier versions kept one CA pin for the whole CLI. The per-profile store does
not migrate it. The old `ca_pem` and `server` values in `config.json` are
dropped, and so is the stored token. After the upgrade, a command that you give
`--server` and `--token` fails TLS verification against a private-CA Controller.
Any other command that sends a token reports `Not logged in`. Re-establish trust
on purpose:

```sh
# Interactive: log in again and confirm the fingerprint
uptrakit auth login --server https://uptrakit.example.com --tofu

# Raw-token (CI) host that never logs in: create a pin-only entry, then use --server and --token
uptrakit auth ca trust --server https://uptrakit.example.com --tofu=<fingerprint>
```

Controllers behind a public CA need neither command.

### `--insecure` interaction

`--insecure` overrides all stored CA trust. When `--insecure` is active, `ca_fingerprint`
is `None` in `auth status` output.

## Removed: bare `--tofu`

The historical bare `--tofu` flag is removed in this release. Operators using it must
choose explicitly: pin via fingerprint or SPKI, or accept any chain via `--tofu-insecure`.
Following the graceful-reload precedent, no compatibility shim is shipped.

| Old                               | New                                                         |
| --------------------------------- | ----------------------------------------------------------- |
| `--tofu` (alone)                  | `--tofu-insecure` (preferred) or `--tofu-fingerprint=<hex>` |
| `--tofu --tofu-fingerprint=<hex>` | `--tofu-fingerprint=<hex>`                                  |

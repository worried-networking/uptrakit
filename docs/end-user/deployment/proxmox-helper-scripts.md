---
title: Proxmox VE Helper-Scripts
weight: 70
description: Install the uptrakit controller as an LXC container on Proxmox VE using a single command, with automatic updates via the PVEHS framework.
---

# Proxmox VE Helper-Scripts

Install uptrakit as an LXC container on your Proxmox VE host using the
[Proxmox VE Helper-Scripts](https://github.com/community-scripts/ProxmoxVE) framework.
This is the recommended install method for Proxmox-based home labs and self-hosted
infrastructure.

The helper-script engine is fetched from
[`community-scripts/core`](https://github.com/community-scripts/core) on every
run. The uptrakit scripts themselves come from the uptrakit repository.

## What Gets Created

- Unprivileged Debian 13 LXC container
- 1 vCPU, 1 GB RAM, 4 GB disk
- `uptrakit-controller-standalone` binary (all services embedded — no Docker required)
- SQLite database (zero external dependencies)
- Dedicated `uptrakit` system user
- Systemd service with automatic restart

## Prerequisites

- Proxmox VE 8.x or 9.x (verified on 9.3)
- Internet access from the Proxmox host (for CT template download and binary fetch)
- Outbound access to these hosts:
  - `raw.githubusercontent.com` for the engine and these scripts
  - `api.github.com` and `github.com` for the uptrakit release
  - `community-scripts.org` and `db.community-scripts.org` for the engine's
    status lookups

## Installation

Run from the **Proxmox VE host shell** (not inside a CT):

```bash
bash -c "$(curl -fsSL https://raw.githubusercontent.com/worried-networking/uptrakit/main/scripts/pvehs/ct/uptrakit.sh)"
```

The script creates the LXC container, installs uptrakit, starts the service, and prints
a completion banner with the CT IP address and registration token.

A few notes on the run:

- A few `curl: (22) The requested URL returned error: 404` lines appear before
  the banner. They are expected. The engine looks for an optional banner file
  that exists only for upstream's own scripts.
- Settings can be given as `var_*` environment variables, as with any helper
  script. Example: `var_vlan=10`. The install script supports Debian 13 only, so
  do not set `var_os` or `var_version` when installing.
- Install telemetry follows the host's upstream diagnostics choice in
  `/usr/local/community-scripts/diagnostics`. With `DIAGNOSTICS=no` nothing is
  sent.

## Post-Installation

### 1. Save the master key

The installer generates an encryption key stored in `/opt/uptrakit/master.key` inside the CT.
This key protects all secrets stored by uptrakit. **Back it up** — data encrypted by this
key is unrecoverable if the CT is destroyed and rebuilt.

```bash
# Inside the CT
cat /opt/uptrakit/master.key
```

Copy the contents of `/opt/uptrakit/master.key` to a password manager or offline backup.

### 2. Log in

Open `https://<CT_IP>:8443` in a browser. Accept the self-signed certificate warning
(the controller issues its own CA on first start). Use the one-time registration token
shown in the install banner to create your admin account.

### 3. Enroll agents

After logging in, enroll agents via the web UI. No pre-generated enrollment token is
required — the controller approves enrollment requests through the UI.

See [SSH Agent Bootstrap](../ssh-agent-bootstrap.md) for enrolling Linux hosts.

## Host Provisioning

A fresh install automatically provisions the CT's local host: the installer calls
`bootstrap-host`, which writes the sudoers drop-in for the `uptrakit` user and installs
any plugin helper scripts (e.g. `/usr/local/bin/uptrakit-phs-version`), deriving the
grant list from the registered plugins rather than a blanket `NOPASSWD: ALL`. See
[Sudoers Management](../../security/sudoers-management.md) for how the drop-in is
generated and validated.

Existing installations self-heal on the next `update` run — the update script re-runs
`bootstrap-host`, so new plugin sudo grants and helper scripts appear without a
reinstall. The command is idempotent: re-running it is always safe.

Bootstrap failure is non-fatal to install or update; the script prints a retry command
and continues. To retry manually as root:

```bash
/usr/local/bin/uptrakit-controller-standalone agent bootstrap-host --user uptrakit
```

On a standalone `uptrakit-agent` host, the equivalent command is:

```bash
uptrakit-agent bootstrap-host --user uptrakit
```

## Updating

### Via PVEHS (recommended)

If you have the PVEHS update script installed on your Proxmox host, uptrakit updates
alongside your other PVEHS-managed containers.

### Manual update

Run `update` in the container's shell, or run this on the Proxmox host:

```bash
pct exec <ctid> -- update
```

The service restarts automatically after the binary is replaced. Existing configuration,
database, and master key are preserved.

- The first update of a container whose `/usr/bin/update` is still the old
  one-line form rewrites that file to the engine's current form. No action is needed.
- Each update also runs `apt -y autoremove` and `apt -y clean` in the container.
- The update needs an IPv4 address in the container.
- Before it runs, the engine asks `db.community-scripts.org` whether the script
  is still supported, and `community-scripts.org` whether there are breaking
  changes. The requests carry the script name `uptrakit` and come from your
  address. If the sites cannot be reached, the update continues.

If a PHS discovery run on another controller tracks this CT (via the `worried-networking/uptrakit`
source under `scripts/pvehs/`) and its release feed silently stops showing new versions, the
release tagging convention likely changed — clear or correct that item's per-host `tag_prefix`
override to recover.

### If an engine change breaks install or update

The engine follows upstream `main`. To use a known-good engine, prefix the
uptrakit ct script command with the engine location at a commit.

To install, run this on the Proxmox host:

```bash
COMMUNITY_SCRIPTS_CORE_URL=https://raw.githubusercontent.com/community-scripts/core/<commit> bash -c "$(curl -fsSL https://raw.githubusercontent.com/worried-networking/uptrakit/main/scripts/pvehs/ct/uptrakit.sh)"
```

To update, run the same line in the container's shell instead of `update`.
The `update` command sets its own engine location and would override the pin.

The engine writes the value it runs with into `/usr/bin/update`. So the pin
stays in two cases:

- A pin given at install.
- A pin given on the first update of a container whose `/usr/bin/update` is
  still the old one-line form.

The pin is one-off only for a direct pinned run in a container that already has
the generated entrypoint. A direct run still asks `db.community-scripts.org`
about the script status and `community-scripts.org` about breaking changes.

To go back to the engine on `main`, run this in the container:

```bash
sed -i 's|^export COMMUNITY_SCRIPTS_CORE_URL=.*|export COMMUNITY_SCRIPTS_CORE_URL="https://raw.githubusercontent.com/community-scripts/core/main"|' /usr/bin/update
```

The upstream switches `var_ignore_disable=1` and `var_force_breaking_update=1`
exist for the case that the upstream site reports the name `uptrakit` as
disabled or as a breaking update.

## Related Documentation

- [Secrets and encryption](../../security/secrets-and-encryption.md) — master key management and rotation
- [Docker deployment](docker.md) — alternative deployment for non-Proxmox environments
- [Reverse proxy deployment](reverse-proxy.md) — putting uptrakit behind Nginx, Traefik, or Caddy

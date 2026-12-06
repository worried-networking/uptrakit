# 0048 — Software Discovery never overwrites host software item plugin config

Date: 2026-12-06

## Status

Accepted

## Context

`host_software_item_plugins.config` is the layer-3 per-host override. It is
unencrypted JSON. Two producers write it.

- Software Discovery synthesizes overrides from its targets. Examples are the
  PHS tag-prefix inference, the Homebrew `package_type`, the RouterOS
  `channel` and the Docker `platform`.
- Operators edit it by hand.

Software Discovery runs every 6 hours and on events. Without a rule, each pass
could overwrite manual tuning.

[ADR-0037](0037-discovery-never-overwrites-detected-versions-of-active-items.md)
already set one such contract. Software Discovery keeps a non-NULL
`installed_version` on an active `host_software_item` link. Link-level
reactivation still writes. Role-row config needs the same kind of contract.

Rows created before override synthesis existed hold a NULL config.

## Decision

Software Discovery never overwrites a non-NULL `config`.

On a link the host already tracks, Software Discovery never re-inserts a role
row. An assignment the Operator deleted stays deleted while another role row
of that target survives. When every role row of a target is gone, the
unchanged base insert path re-creates them.

A NULL `config` is filled by one atomic conditional UPDATE. There is no
select-then-write and no transaction. Its WHERE clause is:

```text
host_software_item_id AND role AND ordinal = 0 AND plugin_type AND config IS NULL
```

When the fill matches no row, a follow-up read finds the reason.

- A different `plugin_type`, or a per-key value mismatch, is a conflict. A
  conflict writes a warn log and raises a `discovery_override_conflict`
  notification.
- A proposed key that is missing from the stored object is a silent per-key
  opt-out.
- A deleted row means no write and no notification.

A successful fill emits the `host_software_item_plugin.config_fill` audit
event.

There is no backfill migration. Existing NULL rows are filled on the next
Software Discovery pass.

## Consequences

Manual overrides and manual role-assignment deletions survive every Software
Discovery pass, periodic or event-driven.

Removing a key from a stored override opts that key out of Software Discovery
proposals for good. This holds only while the stored override stays a non-NULL
object. If the Operator clears the override, it is NULL again and the next
pass fills it. The edit form saves an empty set of fields as NULL. To opt out
of a single-key override, store `{}`. Use the JSON view of the edit form, or
`PUT /api/v1/software-items/{id}/hosts/{host_id}`.

Conflict notifications fire again on every Software Discovery pass, periodic
or event-driven, while the disagreement lasts. Each role row raises one per
conflicting key. A `plugin_type` mismatch counts as one conflict. This is
accepted. The notifications are fire-and-forget and keep no dedup state.

A value set by an earlier Software Discovery pass also wins. Take a stale
value, for example a RouterOS `channel` after the host changed channel. It
raises a conflict on every pass until an Operator clears or updates it.

Fill and conflict detection run only when Software Discovery proposes a
non-empty override object.

The fill matches on `(host_software_item_id, role, ordinal, plugin_type)`, not
on `plugin_config_id`. A role the Operator re-pointed to another profile of
the same plugin type still receives a fill while its `config` is NULL. See the
fill WHERE clause in section 4 of
`docs/superpowers/specs/2026-08-19-tag-series-version-handling-design.md`.

The fill path and the insert path share one sensitive-key sanitizer. So
notification and audit payloads stay non-sensitive.

This extends the ADR-0037 preservation family from link versions to role-row
configs.

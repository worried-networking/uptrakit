# Dependency Policy

- Avoid heavy dependencies unless you can justify the need.
- Prefer well-maintained crates with a clear maintenance record.
- Give extra scrutiny to dependencies that touch command execution, untrusted input parsing, cryptography, or networking.
- Run `cargo deny check` to validate licenses, ensure no vulnerabilities from RustSec, and confirm there are no transitive policy violations.

## Single source of truth: `[workspace.dependencies]`

All dependencies — both external third-party crates and internal workspace crates — must be declared
in `[workspace.dependencies]` in the root `Cargo.toml`. Individual crate `Cargo.toml` files must
reference them via `workspace = true`. A crate may add extra features on top of the workspace
definition (e.g. `tokio = { workspace = true, features = ["fs"] }`), but must never redeclare a
version number or path locally.

```toml
# Root Cargo.toml
[workspace.dependencies]
serde = { version = "1", features = ["derive"] }
uptrakit-wire = { path = "crates/shared/wire" }

# crates/foo/Cargo.toml
[dependencies]
serde = { workspace = true }
uptrakit-wire = { workspace = true }
# adding extra features on top of the workspace definition is allowed:
tokio = { workspace = true, features = ["fs"] }
```

The only permitted exceptions are build scripts (`build.rs`): even then, the build-script
dependency itself must still be declared in `[workspace.dependencies]` and referenced via
`workspace = true` in `[build-dependencies]`.

**Never** add a bare version string (`dep = "1.2"`) or a local path (`dep = { path = "..." }`)
inside any crate's own `Cargo.toml`.

## Feature specification strategy

The workspace root pins each crate's version and sets a baseline of features (or `default-features
= false`). Individual crates declare only the _additional_ features they need. This applies
uniformly to all workspace dependencies, not just tokio.

For example, tokio:

```toml
# Root Cargo.toml — version only, no features
tokio = { version = "1" }

# crates/foo/Cargo.toml — the features this specific crate needs
tokio = { workspace = true, features = ["macros", "rt-multi-thread", "sync"] }
```

Rules:

1. Add only the specific features your crate actually uses.
2. If a dep is used only in tests, put it in `[dev-dependencies]` with the necessary features.
3. Binary crates that need `#[tokio::main]` require `macros` and `rt-multi-thread`.
4. Optional heavy deps must use `workspace = true, optional = true` and be gated with `dep:crate`
   in the feature definition.

### Self dev-dependencies (required interim mitigation)

A crate MUST declare a dev-dependency on itself (via `workspace = true`, enabling its own features) when both hold:

1. it carries `#[cfg(not(feature = "X"))]` fallback code whose shape depends on a shared dependency's feature state, and
2. any of its dev-dependencies can transitively force that foreign feature on.

Without it, dev-dep feature unification compiles the dependency's real signatures against the crate's fallback stubs,
and every bare `cargo test|clippy -p <crate>` fails (the 2026-07-20 proxmox incident). Worked example:
`crates/plugins/infrastructure/proxmox/Cargo.toml` `[dev-dependencies]` — see its inline comment.

Caveats:

- `cargo test --no-default-features -p <crate>` no longer means what it says: dev-dep features are additive and
  unsuppressable, so the crate's test targets always run in the enabled feature world. Feature-subset verification for
  such a crate is compile-only (lib `cargo check -p`, consumer binary builds).
- This rule is an **interim mitigation with an expiry**: retire it (and the proxmox self-dev-dep) when the infra-core
  feature-switched aliases become additive — the compliant long-term answer to feature desync is additive features, not
  more self-dev-deps.
- This rule covers only the type-switching/fallback shape. Feature-gated _test code_ with no fallback involved (the
  E0599 shape) is covered by the CI bare-crate clippy sweep over `crates/plugins/**` instead.
- Thin-binary constraint, stated precisely: `uptrakit-agent` is the binary that must stay free of `sea-orm-migration`
  (it has no registry/migration dependency at all). `uptrakit-agent-ssh` already carries `sea-orm-migration`
  unconditionally via `agent-ssh-runtime` — do not read this rule as implying otherwise.

## Feature-gated optional dependencies

Heavy dependencies that are only needed for specific functionality are gated behind Cargo
features so builds that do not need them avoid the compile-time and binary-size cost:

| Feature               | Crate                                     | Dependency gated                                                   | Default                                       |
| --------------------- | ----------------------------------------- | ------------------------------------------------------------------ | --------------------------------------------- |
| `oidc`                | `uptrakit-web-api`                        | `openidconnect` (+ transitive `oauth2`, RSA/EC crypto)             | enabled                                       |
| `oidc`                | `uptrakit-controller-runtime`             | Propagates `uptrakit-web-api/oidc`                                 | enabled (via `lean`)                          |
| `embedded-frontend`   | `uptrakit-controller-runtime`             | `rust-embed` + embedded SvelteKit build                            | enabled (via the controller's `lean` feature) |
| `swagger-ui`          | `uptrakit-web-api`                        | `utoipa-swagger-ui`                                                | disabled                                      |
| `notifications-email` | `uptrakit-plugin-infrastructure-registry` | `mail-send` (SMTP client) via `uptrakit-notification-plugin-email` | disabled                                      |
| `mock`                | `uptrakit-openapi-client`                 | `httpmock` (HTTP mocking)                                          | disabled                                      |
| `daemon`              | `uptrakit-plugin-releases-docker`         | `bollard` (Docker daemon API)                                      | enabled                                       |

When adding a new optional dependency, gate it with `dep:crate_name` in the feature definition
and use `#[cfg(feature = "...")]` on all code paths that reference it (imports, struct fields,
route registrations, OpenAPI schemas, rate-limit entries, and test helpers).

## Re-export strategy

Where a shared crate already depends on a heavy crate, prefer re-exporting specific types rather
than adding direct dependencies in downstream crates:

- `uptrakit-openapi-client` re-exports `reqwest::Error` as `ReqwestError` so the CLI avoids a
  direct reqwest dependency.
- `uptrakit-plugin-infrastructure-core` re-exports `tokio::sync::mpsc` so plugin crates can use channels
  without depending on tokio directly (tokio only in dev-deps for `#[tokio::test]`).

## Dependency updates (Dependabot)

`.github/dependabot.yml` configures Dependabot version updates for three
entries: `cargo` (the root workspace), `npm` (`frontend/`) and
`github-actions` (`.github/workflows/`). The file has a comment for each
group, each hold and each cooldown block. The design, the measurements behind
it and the decision log are in [the Dependabot two-lanes spec][two-lanes].

[two-lanes]: ../superpowers/specs/2026-12-13-dependabot-two-lanes-design.md

### Terms

The terms of this section are Dependabot terms. A "bump" is a version change
of a dependency that Dependabot proposes. It is not the domain term
**Update** of [`CONTEXT.md`](../../CONTEXT.md). "Release", "update",
"security update" and "version" here have their Dependabot meaning, not the
meaning of `CONTEXT.md`. Here an "action" is a GitHub Action, a "tag" is a git
tag, and the "hosted service" is the Dependabot service of GitHub. They are
not the domain terms **Action**, **Release** and **Service**.

- **Compatible bump**: a bump that fits the current version requirement. For
  Cargo, a release with the same major number, or for a 0.x crate the same
  minor number. For npm and GitHub Actions, a minor or patch release of a
  package or action at 1.0 or later.
- **Breaking bump**: a bump to a new compatibility line. For Cargo, a new
  major number, or a new minor number of a 0.x crate. For npm and GitHub
  Actions, a new major number, or a new minor number of a 0.x package or
  action.
- **Lane 1**: the groups that accept compatible bumps only
  (`update-types: ["minor", "patch"]`).
- **Lane 2**: the family groups (`update-types: ["major"]`, names end with
  `-breaking` or `-major`) and the standalone PRs that carry one breaking
  bump.
- **Family**: direct dependencies that must move to a new compatibility line
  together. A family needs a lockfile edge or a `Cargo.toml` comment as
  evidence.
- **Standalone PR**: a PR for one dependency that no group takes. It carries
  a breaking bump of a dependency with no family, or any bump of a 0.x npm
  package or of `release-plz/action`.
- **Hold**: an `ignore` rule that stops the bumps of one dependency at the
  named update levels, with a written reason and an end condition.

### Schedule, cooldown and limits

- Each entry runs monthly, on the first day of the month, at 06:00 UTC.
- Each entry sets `cooldown.default-days: 14`. Dependabot proposes the newest
  release that is older than 14 days. So a release reaches a PR 14 to 45 days
  after its publish date.
- No `semver-*-days` key is set. The cooldown level compares plain numbers,
  so a longer minor window would also delay the compatible minor releases of
  1.x crates. Also, the `github-actions` ecosystem reads `default-days` only.
- The cooldown does not delay a security update. The GitHub page "Optimizing
  the creation of pull requests for Dependabot version updates" states:
  "This default cooldown does not apply to security updates". Link:
  <https://docs.github.com/en/code-security/dependabot/dependabot-version-updates/optimizing-pr-creation-version-updates#setting-up-a-cooldown-period-for-dependency-updates>.
  A security update starts from a Dependabot alert, gets no group, and
  arrives alone. The `open-pull-requests-limit` values of this file do not
  count it. Security PRs have a separate, fixed limit of 10.
- Limit: for Cargo the cooldown gates the bumped crate only. A transitive
  crate that the bump moves can be newer than 14 days.
- PR limits: `cargo` 20, `npm` 15, `github-actions` 10. A reached limit stops
  new PRs. Undecided lane 2 PRs count toward the limit. When they fill it,
  lane 1 PRs stop.

### Groups

- Cargo lane 1: `cargo-crypto-tls`, `cargo-async-net`, `cargo-data`, and
  `cargo-rest` last with the pattern `*`. Cargo lane 2: one
  `cargo-<family>-breaking` group for each family.
- npm lane 1: `frontend-framework`, `frontend-lint`, `frontend-test`, and
  `frontend-rest` last with the pattern `*`. npm lane 2: one
  `frontend-<family>-major` group for each family.
- GitHub Actions: one lane 1 group, `actions`, with the pattern `*`. A major
  release of an action is a PR of its own.
- A group names its members by full name. Only the last lane 1 group of an
  entry uses `*`, and a group that names a dependency wins over `*`. A new
  direct dependency goes to the `*` group until a change of the config
  assigns it.
- A new 0.x npm package or 0.x action needs an `exclude-patterns` entry in
  the `*` group. Add the entry in the change that adds the dependency. npm
  and GitHub Actions compare plain numbers, so 0.11 to 0.12 counts as
  "minor". Without the entry, the breaking bump joins a lane 1 group. The 0.x
  dependencies today: `@hey-api/openapi-ts`, `@tailwindcss/forms`,
  `@xterm/addon-fit`, `@xterm/addon-web-links` and `release-plz/action`.
- Limit: Dependabot classifies a dependency by its newest release that is out
  of cooldown and not ignored. When that release is a breaking one, lane 1
  stops offering the compatible releases of that dependency. So an open
  breaking bump must be merged or held. It must not stay undecided.
- Limit: the GitHub options reference, section `groups`, says "If a
  dependency matches more than one rule, it's included in the first group
  that it matches." The Dependabot source does not stop at the first match.
  It adds a dependency to each group that matches it. Groups with
  `update-types` that do not overlap do not compete
  (`updater/lib/dependabot/dependency_group_engine.rb`, dependabot-core
  commit `f74bba03`). So a family member is in its lane 1 group and in its
  lane 2 group. The hosted service can follow the docs instead. Then a
  breaking bump of a family member arrives as a PR of its own, not in its
  `-breaking` or `-major` group PR. Such a PR shows that the service uses the
  first match. In both cases, a PR never mixes compatible and breaking bumps.

### Holds

- A hold is an `ignore` rule with `update-types`, never a `versions` range.
  Its comment gives the reason and the condition that ends the hold. For a
  0.x crate, `version-update:semver-major` also covers a new minor number.
- A declined lane 2 bump becomes a hold in the same change, with its reason.
- A PR in either lane can bump a dependency that a hold names as its
  blocker. Then bump the held dependency on that PR branch, and remove the
  hold in the same PR.
- At each monthly run, check the end condition of each hold.
  `futures-intrusive` (through `sqlx`) and `dashmap` (through `russh-sftp`)
  are not direct dependencies, and no PR names them. Only this check shows
  when they accept the newer `parking_lot` line. The same applies to `notify`
  (through `notify-debouncer-full`) and the `walkdir` hold.
- Limit: a hold does not block a security update. In the Dependabot source,
  a security update applies only the `versions` list of an ignore rule. The
  code is `ignored_versions` in
  `common/lib/dependabot/config/ignore_condition.rb`:
  `return versions if security_updates_only` (dependabot-core commit
  `f74bba03`). The GitHub docs say that `ignore` rules apply to security
  updates too. The docs do not state this exception for each form. When a
  Dependabot alert names a held dependency and no security PR arrives,
  remove the hold.
- Limit: a hold makes the newest compatible release the newest one again. So
  lane 1 keeps offering the patches of a held dependency.

### How to handle each PR type

- **Lane 1 group PR.** Merge when green. `backend-deny` can stop with "cargo
  deny produced no output for origin/main". That is a known fault of
  `scripts/check_deny.sh`, not a new violation. Run `cargo deny check bans`
  on the branch. A duplicate that `main` does not have is new. For a new
  duplicate, apply the lock pins that the comment block "Cargo.lock pins" of
  `deny.toml` lists, or add a skip entry with a reason. When the
  generated-files step of `backend-test` fails, run `./scripts/regen-api.sh`
  on the branch. When `format:check` fails after a `prettier` bump, format
  on the branch.
- **Lane 2 PR.** Do the migration on the branch and merge, or decline it and
  add a hold in the same change. Do not leave it undecided.
- **Standalone PR of a 0.x dependency.** Handle a new minor number with the
  steps for a lane 2 PR, and a patch with the steps for a lane 1 PR. After a
  bump of `@hey-api/openapi-ts`, run `./scripts/regen-api.sh` on the branch
  when the check of the generated files fails.
- **Security update.** It arrives alone and at once. Handle it before the
  other PRs.
- **GitHub Actions PR.** Read the release notes of each action in the group.
  A PR can raise a `tool:` version that the pinned `taiki-e/install-action`
  release does not know. Then move the `taiki-e/install-action` pin by hand
  in the same PR. Without the move, `zola` fails, and a crate tool falls back
  to `cargo-binstall`. A bump of `release-plz/action` arrives alone.
  `ci/verify_release_plz_workflow.sh` checks that the two jobs keep one pin.
  A major release of an action is a lane 2 PR. Read its release notes, then
  follow the lane 2 steps.

### Order of merges

- Make a fix that does not depend on the bump (a lock pin) on `main`. Then
  comment `@dependabot rebase` on the PR.
- A `deny.toml` skip entry always depends on the bump. So
  put it on the PR branch, in the same commit as the duplicate that it names.
  On `main` before the bump, cargo-deny reports `unmatched-skip` or
  `unnecessary-skip`, and `scripts/check_deny.sh` treats a warning as an
  error.
- Merge the PRs with no added commit first. Dependabot stops its automatic
  rebase on a PR that has a commit of another author. After a conflict on
  such a PR, regenerate `Cargo.lock` with
  `cargo update -p <crate> --precise <version>`, not a text merge.

### One CI run for a Dependabot commit

The `push` triggers of `ci.yml` and `agent-core-batch-ci.yml` skip
`dependabot/**` branches. A Dependabot commit gets the `pull_request` run
only. That run does the diff-aware `cargo deny` check. This check fails only
for a violation that the base branch does not have. CI runs
`ci/test_workflow_push_triggers.sh`, which checks the order of the two
`branches` lists.

### Commit prefixes and the release pipeline

Cargo and npm PRs use the prefix `chore`, and GitHub Actions PRs use `ci`.
With `include: scope`, Dependabot adds the scope `deps`. It adds `deps-dev`
when each bumped dependency is a development dependency. `release-plz.toml`
sets no commit parser, so the built-in parsers apply. `chore`, `ci` and
`build` go under "Other", and none of them asks for more than a patch bump.
The files of the commit decide the effect:

- A Cargo PR that changes only root files (`Cargo.lock`, `Cargo.toml`,
  `deny.toml`) appears in no changelog.
- An npm PR changes `frontend/package.json` and `frontend/package-lock.json`.
  It appears under "Other" in the two controller changelogs. The next
  release PR bumps the frontend crate and the two controller packages.
- A GitHub Actions PR changes workflow files only. It appears in no
  changelog.

### Exceptions

- `dtolnay/rust-toolchain@stable` stays a branch ref. `stable` is a branch,
  and Dependabot proposes nothing for a branch ref. The compiler version
  comes from `rust-toolchain.toml`, not from this ref.
- The `rust-toolchain` ecosystem is not used. Its cooldown has no effect for
  a numeric channel such as `1.100.1`, because its release list has no
  dates. Also, a toolchain bump is a migration with lint fixes, not a merge.
  The pin in `rust-toolchain.toml` stays a manual migration.
- No manifest sets `rust-version`. With resolver "3", Cargo uses the active
  compiler version as the bound. The toolchain pin selects that compiler for
  local runs and for Dependabot. A direct bump that needs a newer compiler
  can still arrive, because Dependabot retries the bumped crate with
  `--precise`. CI then fails at compile, and the bump waits for the next
  toolchain migration.
- Dependabot cannot see the tool versions in `tool:` inputs of
  `taiki-e/install-action`. It also cannot see versions in shell commands of
  the workflows, for example `npx -y pagefind@1`. Bump them by hand.
- `taiki-e/install-action` moves on minor and major releases only. Its patch
  releases are ignored, because most of them only update the version lists
  of tools.
- Dependabot does not retire the `overrides` in `frontend/package.json`.
  Remove an override by hand when the package that it patches no longer
  needs it.

# Dependabot redesign: two lanes, monthly runs, 14-day cooldown

This spec redesigns `.github/dependabot.yml` for the three ecosystems `cargo`, `npm` and `github-actions`. It also
defines the supporting workflow changes and the policy text. All numbers come from measurements of 2026-12-12 and
2026-12-13.

In this document, "bump" means a version change of a dependency that Dependabot proposes. It is not the domain term
**Update** of `CONTEXT.md`. The words "update", "release" and "service" in Dependabot terms such as "security
update", "update type", "release of a crate" and "hosted service" have their Dependabot meaning, not the meaning of
`CONTEXT.md`. The same holds for "version" and "tag" (a package version and a git tag), "action" (a GitHub
Action) and "standalone" (section "Terms"). That section defines the terms of this spec.

## Problem and goal

### Problem

Dependabot opens many pull requests (PRs), and almost none of them can be merged.

- Dependabot opened 285 PRs from 2026-02-16 to 2026-12-12. The owner merged 10: 9 for GitHub Actions, 1 for Cargo,
  0 for npm.
- Since 2026-09-01 it opened 79 PRs in 15 weeks (5.3 each week): 44 for Cargo, 35 for npm, 0 for GitHub Actions.
  Dependabot closed 61 of them itself. No person commented on any of them.
- On 2026-12-13, 21 of the 22 open PRs have a red check.
- A PR that Dependabot closed was open for a median of 6 days. The 10 merged PRs were open for 0 to 45 days. On
  2026-12-13, 15 of the 22 open PRs had a merge conflict, and the median open PR was 60 days old.

The measurements show four causes.

1. **Two CI runs for each Dependabot commit.** `ci.yml` and `agent-core-batch-ci.yml` run for the `push` event and for
   the `pull_request` event. The push run does the full `cargo deny` check. That check was red on `main` in 3 of the
   4 failed `main` runs since 2026-12-03. So a Dependabot PR is red for a cause that the PR did not add. The
   `pull_request` run is red too: in 31 of the 49 such runs of Cargo PRs since 2026-09-01, `backend-deny` stopped
   with "cargo deny produced no output for origin/main" (V31).
2. **One group mixes compatible bumps and breaking bumps.** The open `crypto-provider` group PR holds 2 patch bumps and
   4 breaking 0.x bumps. It does not compile, and it adds duplicate crate versions that `cargo deny` bans. The open
   npm `dev-dependencies` group PR holds a Svelte patch bump and TypeScript 7. Its `npm ci` step stops with a peer
   dependency error.
3. **Dependabot proposes bumps that the repository holds on purpose.** Four open PRs propose crates that comments in
   the root `Cargo.toml` hold (`parking_lot` 0.13, `nix` 0.32, `tower-http` 0.7, `tokio-tungstenite` 0.30).
4. **GitHub Actions are pinned to tags that move.** 93 of the 109 `uses:` lines name a major tag. A major tag such
   as `v7` moves: `v7` and `v7.0.1` of `actions/checkout` are the same
   commit, and `v7.0.0` is a different commit. So a minor or patch release of an action reaches the workflows at the
   next run, with no PR and no waiting time.

The config of today has these properties:

- Each of the three entries runs weekly. No entry has a `cooldown` block.
- Cargo has 11 groups, one for each topic, and each group accepts all update levels. The groups cover 70 of
  the 103 direct crates. 33 direct crates are in no group. 5 patterns match no direct crate.
- npm has 2 groups, one for each dependency type. GitHub Actions has no group.
- The commit prefix is `chore` with a scope. The Cargo PR limit is 20.

### Goal

Dependency bumps arrive as a small number of well-grouped PRs that one maintainer can merge with low risk.

- Each non-security bump waits for a cooldown of 14 days. Security updates do not wait.
- A PR holds either compatible bumps or breaking bumps, never the two together.
- Each direct dependency belongs to a named group or to a written standalone rule.
- A crate or package that the repository holds does not come back as a PR.
- The policy doc tells the maintainer what to do with each PR type.

### Terms

- **Compatible bump**: a bump that fits the current version requirement. For Cargo, a release in the same
  compatibility line: the same major number, or for a 0.x crate the same minor number. For npm and GitHub Actions, a
  minor or patch release of a package or action at 1.0 or later.
- **Breaking bump**: a bump to a new compatibility line. For Cargo, a new major number, or a new minor number of a
  0.x crate. For npm and GitHub Actions, a new major number, or a new minor number of a 0.x package or action.
- **Lane 1**: the groups that accept compatible bumps only.
- **Lane 2**: the family groups and the standalone PRs that carry one breaking bump.
- **Standalone PR**: a PR for one dependency that no group takes. It carries a breaking bump of a dependency with no
  family, or any bump of a 0.x npm package or of `release-plz/action` (sections 3.4 and 3.6).
- **Standalone rule**: a written rule that sends a bump to a standalone PR. Section 3.1 gives it for a breaking bump
  of a dependency with no family. Sections 3.4 and 3.6 give it for each bump of a 0.x npm package or action, which
  `exclude-patterns` keeps out of every group.
- **Hold**: an `ignore` rule in `dependabot.yml` that stops the bumps of one dependency at the named update levels,
  with a written reason and an end condition. Most holds stop breaking bumps only; the `typescript` hold also stops
  minor bumps. The patch rule for `taiki-e/install-action` (section 3.6) is not a hold.
- **Family**: direct dependencies that must move to a new compatibility line together.

## Chosen approach

### 1. Two lanes

Lane 1 has a small number of groups for each ecosystem. Each lane 1 group sets `update-types: ["minor", "patch"]`.
A lane 1 PR is expected to be green and to need no code change. For Cargo it changes `Cargo.lock` only, because each
of the 103 requirements is a caret requirement.

Lane 2 has one group for each family. Each lane 2 group sets `update-types: ["major"]`. A breaking bump of a
dependency with no family arrives as a PR of its own. A lane 2 PR is the start of a migration: the maintainer fixes
code and `deny.toml` on that branch, or declines the bump.

The update type in a group follows the rule of the ecosystem. The Dependabot source (commit `f74bba03`,
`updater/lib/dependabot/updater/semver_grouping_rules.rb`) uses a Cargo rule for Cargo: a bump from 0.4 to 0.5 is
"major", and a bump from 0.4.2 to 0.4.3 is "patch". For npm and GitHub Actions it compares the plain numbers. So the
lane split is correct for the 62 direct crates that are 0.x. It is not correct for a 0.x npm package, and section 3
gives those packages a standalone rule.

A lane 1 group and a lane 2 group can name the same dependency. Their update types do not overlap, and the source
treats such groups as complementary (`updater/lib/dependabot/dependency_group_engine.rb:195-205`). No rule of this
design depends on the order of the groups in the file.

Limit that the policy doc must state: in each of the three ecosystems, Dependabot classifies a dependency by its
newest release that is out of cooldown and not ignored. When that release is a breaking one, lane 1 stops offering
the compatible releases of that dependency. So an open breaking bump must be merged or held. It must not stay undecided.

### 2. Settings of each entry

| Setting | cargo (`/`) | npm (`/frontend`) | github-actions (`/`) |
| --- | --- | --- | --- |
| `schedule.interval` | `monthly` | `monthly` | `monthly` |
| `schedule.time` | `"06:00"` (UTC) | `"06:00"` (UTC) | `"06:00"` (UTC) |
| `cooldown.default-days` | 14 | 14 | 14 |
| `semver-*-days` keys | not set | not set | not set (the ecosystem ignores them) |
| `open-pull-requests-limit` | 20 | 15 | 10 |
| `commit-message.prefix` | `chore` | `chore` | `ci` |
| `commit-message.include` | `scope` | `scope` | `scope` |
| `labels` | not set (defaults) | not set (defaults) | not set (defaults) |
| `rebase-strategy`, `versioning-strategy`, `allow`, `target-branch`, `directories` | not set (defaults) | not set | not set |

Reasons:

- **Monthly interval.** The interval and the number of groups set the PR count, because a group gives at most one PR
  in a run. Monthly runs give the lowest count (section 8). The owner chose this on 2026-12-12.
- **One cooldown value.** Dependabot takes the newest release that is older than the cooldown. So a longer cooldown
  moves each bump to a later date, and it does not remove PRs. In a replay of 26 weeks of crates.io publish dates,
  the values 14, 21 and 30 days for patch, minor and major changed the count of breaking PRs by about 11 percent with
  weekly runs (35 to 31 family PRs) and by nothing with monthly runs (26 and 26). For npm no replay ran: the 41
  packages had 4 new major lines in 13 weeks, so a longer major window moves few PRs. GitHub Actions reads
  `default-days` only (V7). The cooldown level also follows the plain number change, not the Cargo rule. A longer
  `semver-minor-days` value thus delays the compatible minor releases of 1.x crates together with the breaking 0.x
  bumps. For these two reasons the semver day keys are not used. No `include` or `exclude` list is used:
  no dependency has data that supports a different window.
- **Time.** No `timezone` key is set, so the time is UTC (an open assumption until the docs check of V16). The weekly
  `cargo deny` workflow uses UTC too.
- **PR limits.** In the replay with monthly runs, one run opened at most 10 breaking Cargo PRs. Cargo also has 4
  lane 1 groups, and a lane 2 PR can stay open during a migration. The limit of 20 is the value of today. The limit
  of 15 for npm covers 4 lane 1 groups, 4 standalone packages, 4 family PRs and 3 other major PRs. The limit of 10
  for GitHub Actions covers the lane 1 PR, the `release-plz/action` PR and 8 major PRs. Undecided lane 2 PRs count
  toward the limit; when they fill it, lane 1 PRs stop, which the rule of section 1 prevents. A reached limit stops new PRs, so a
  limit that is too high costs nothing and a limit that is too low hides bumps.
- **Commit prefix.** `chore` is the prefix of today, and it is the type of the hand-written dependency commits of
  this repository: 69 of them use `chore(deps)`, and the newest is from 2026-12-07. 12 older ones use `build(deps)`,
  and the newest of those is from 2026-08-17. `ci` is the type of the hand-written workflow commits, and a GitHub
  Actions PR touches workflow files only. With
  `include: scope`, Dependabot adds the scope `deps`, or `deps-dev` when each bumped dependency is a development
  dependency. So `prefix-development` is not set: the scope already marks a PR of development dependencies. The
  commit-msg hook and commitlint accept the three forms. Effect on the release pipeline:
  `release-plz.toml` sets no commit parser, so the built-in parsers of release-plz apply. They put `chore`, `ci` and
  `build` under "Other" and `fix` under "Fixed", and none of the four types asks for more than a patch bump. So
  `fix(deps)` would only move an entry from "Other" to "Fixed". The files of the commit decide the effect:
  - A Cargo PR that changes only root files (`Cargo.lock`, `Cargo.toml`, `deny.toml`) appears in no changelog.
  - An npm PR changes `frontend/package.json` and `frontend/package-lock.json`. It appears under "Other" in the two
    controller changelogs, and the next release PR bumps the frontend crate and the two controller packages.
  - A GitHub Actions PR changes workflow files only. It appears in no changelog.
- **Transitive crates and packages.** The default `allow` rule covers direct dependencies only (an open assumption
  until the docs check of V16). A transitive crate moves when a direct bump or a security update moves it. A new
  duplicate that it brings shows in the `backend-deny` job of that PR, and section 7 gives the fix. Limit: for Cargo
  the cooldown gates the bumped crate only, so a transitive crate that the bump moves can be newer than 14 days
  (V32).
- **Labels.** The default labels (`dependencies` and one label for the ecosystem) stay. The PR title names the group.
  A lane 2 group name ends with `-breaking` (Cargo) or `-major` (npm), and a lane 1 group name has no such suffix.
- **Rebase strategy.** The automatic rebase stays. The PRs of one run touch the same lockfile, so each merge makes the
  next PR conflict. A rebase costs one CI run after the change of section 4. Dependabot stops its rebase on a PR
  that has a commit of another author, so section 7 gives an order of merges.
- **Versioning strategy.** The default stays. For Cargo it changes `Cargo.toml` only when the new version is outside
  the requirement, so a lane 1 PR changes the lockfile only.
- **One root entry for Cargo.** Each third-party requirement is in the root `[workspace.dependencies]` table. No
  registry dependency bypasses it. Dependabot opens Cargo PRs with the same root entry today.

`multi-ecosystem-groups`, `group-by` and the `cron` interval are not used. Each would mix unrelated risk or would
depend on a behavior of the hosted service that this work did not confirm.

### 3. Group design

This section went to the owner for approval as text. The decision log records the outcome.

#### 3.1 Rules for each group

- A lane 1 group sets `update-types: ["minor", "patch"]`. A lane 2 group sets `update-types: ["major"]`.
- A group names its members by full name. Only the last lane 1 group of an ecosystem uses the pattern `*`. The
  source gives `*` the lowest rank, so a group that names a dependency wins over it.
- A new direct dependency goes to the `*` group until a change of the config assigns it.
- A dependency whose bump fits no group gets a PR of its own. This is the standalone rule for a breaking bump of a
  dependency with no family: a migration of one dependency must not wait for an unrelated one.
- No group uses `dependency-type`. For `cargo` and `github-actions`, the source logs a warning that the key "will be
  ignored" (`updater/lib/dependabot/dependency_group_engine.rb:61-80`). But the group match still applies the key
  (`common/lib/dependabot/dependency_group.rb:125-132`). So the key would change the groups of those two ecosystems,
  and the log line is not true. For npm, the split between the 7 production and the 34 development dependencies does
  not match the risk: the frontend is a static bundle, and the test and build tools decide if a PR is green.

#### 3.2 Cargo, lane 1 (4 groups, 103 direct crates)

| Group | Members | Area |
| --- | --- | --- |
| `cargo-crypto-tls` (21) | `rustls`, `rustls-native-certs`, `tokio-rustls`, `webpki-roots`, `aws-lc-rs`, `rcgen`, `x509-cert`, `x509-ocsp`, `x509-parser`, `der`, `spki`, `const-oid`, `sha2`, `hmac`, `argon2`, `zeroize`, `subtle`, `rand`, `jsonwebtoken`, `openidconnect`, `totp-rs` | TLS, certificates, hashes, password and token crypto, sign-in |
| `cargo-async-net` (27) | `tokio`, `tokio-stream`, `tokio-util`, `tokio-tungstenite`, `futures`, `futures-util`, `async-nats`, `async-stream`, `async-trait`, `axum`, `axum-server`, `tower`, `tower-http`, `http`, `http-body-util`, `reqwest`, `rmcp`, `russh`, `russh-sftp`, `rumqttc`, `mdns-sd`, `mail-builder`, `mail-send`, `socket2`, `bollard`, `client-ip`, `listenfd` | Async runtime, HTTP server and clients, network protocols, mail, containers |
| `cargo-data` (22) | `sea-orm`, `sea-orm-migration`, `sqlx`, `serde`, `serde_json`, `serde_urlencoded`, `serde_yaml_ng`, `toml`, `uuid`, `time`, `semver`, `pep440_rs`, `base64`, `hex`, `percent-encoding`, `url`, `regex`, `ipnet`, `utoipa`, `utoipa-axum`, `utoipa-swagger-ui`, `schemars` | Database, serialization, data formats, OpenAPI schema |
| `cargo-rest` (33) | pattern `*`: each direct crate that no other lane 1 group names | Logging, CLI, macros, caches, test and build tools |

Reason for four groups and not one: in the replay, a monthly run has a median of 19 crates with a compatible bump.
One red crate blocks its whole PR. Four groups by area give about 5 crates in a PR, and a red area does not block
the three others.

#### 3.3 Cargo, lane 2 (9 family groups)

Each group has the name `cargo-<family>-breaking`. A family is in this list only when the lockfile or a comment in
`Cargo.toml` shows that its members move together.

| Family | Members | Evidence |
| --- | --- | --- |
| `rustcrypto-der` | `der`, `spki`, `const-oid`, `x509-cert` | `Cargo.toml` comment: the four move as one unit |
| `rustcrypto-digest` | `sha2`, `hmac` | Each depends on one `digest` line, and `totp-rs` depends on the two; the last migration moved them in one commit |
| `rustls` | `rustls`, `tokio-rustls` | `tokio-rustls` 0.26 depends on `rustls` 0.23 |
| `axum` | `axum`, `tokio-tungstenite` | `Cargo.toml` comment: `axum` requires one `tokio-tungstenite` line |
| `sea-orm` | `sea-orm`, `sea-orm-migration` | `sea-orm-migration` depends on `sea-orm`, and the two have one version |
| `utoipa` | `utoipa`, `utoipa-axum`, `utoipa-swagger-ui` | The two others depend on `utoipa`; in the replay their last breaking lines left cooldown in the same run |
| `tracing` | `tracing`, `tracing-subscriber`, `tracing-journald`, `tracing-test` | Each depends on the one `tracing-core` line of the lockfile |
| `mail` | `mail-builder`, `mail-send` | `mail-send` depends on `mail-builder` |
| `containers` | `bollard`, `testcontainers` | `Cargo.toml` comment: `testcontainers` requires one `bollard` line |

Each other direct crate gets a PR of its own for a breaking bump. `syn`, `quote` and `proc-macro2` are not a family:
`syn` moved to a new major line while the two others stayed. `russh` and `russh-sftp` are not a family: the lockfile
has no edge between them.

An ignore rule keeps a held member out of its family PR. When a PR in either lane bumps a dependency that a hold's
reason names as the blocker, the maintainer bumps the held crate on that PR branch and removes the hold in the same
PR. This covers `axum` and `tokio-tungstenite`, `testcontainers` and `bollard`, `reqwest` and `tower-http`, `russh`
and `nix`, `moka`, `futures-intrusive` and `dashmap` and `parking_lot`, `x509-ocsp` and `openidconnect` and the
`rustcrypto-der` crates, and `typescript-eslint`, `@sveltejs/kit` and `svelte-check` and `typescript`. A family whose
members are all held gives no PR until then.

`reqwest` with `tower-http`, and `russh` with `nix`, get no family: the rule above covers them.

#### 3.4 npm, lane 1 (4 groups, 41 direct packages)

| Group | Members |
| --- | --- |
| `frontend-framework` (11) | `svelte`, `@sveltejs/kit`, `@sveltejs/adapter-static`, `@sveltejs/vite-plugin-svelte`, `vite`, `svelte-check`, `typescript`, `@types/node`, `@tailwindcss/vite`, `@skeletonlabs/skeleton`, `@skeletonlabs/skeleton-svelte` |
| `frontend-lint` (8) | `eslint`, `@eslint/js`, `typescript-eslint`, `eslint-plugin-svelte`, `eslint-config-prettier`, `globals`, `prettier`, `prettier-plugin-svelte` |
| `frontend-test` (8) | `vitest`, `@vitest/coverage-v8`, `@playwright/test`, `jsdom`, `@testing-library/dom`, `@testing-library/jest-dom`, `@testing-library/svelte`, `@testing-library/user-event` |
| `frontend-rest` (10) | pattern `*` with `exclude-patterns` for the four 0.x packages of the standalone rule. Members today: `@lucide/svelte`, `dompurify`, `markdown-it` and its four plugins, the two `@types/markdown-it-*` packages, `@xterm/xterm` |

Standalone rule for the four 0.x packages (`@hey-api/openapi-ts`, `@tailwindcss/forms`, `@xterm/addon-fit`,
`@xterm/addon-web-links`): each is in no group, and each bump of one of them is a PR of its own. The npm rule counts a
bump from 0.11 to 0.12 as "minor", so a lane 1 group would take a breaking bump. None of the four had a release in
the 13 weeks before 2026-12-12.

#### 3.5 npm, lane 2 (4 family groups)

Each group has the name `frontend-<family>-major`.

| Family | Members | Evidence |
| --- | --- | --- |
| `sveltekit` | `svelte`, `@sveltejs/kit`, `@sveltejs/adapter-static`, `@sveltejs/vite-plugin-svelte`, `vite` | The peer ranges of `@sveltejs/kit` and the two other `@sveltejs` packages name one major of each member |
| `tailwind` | `@tailwindcss/vite`, `@skeletonlabs/skeleton`, `@skeletonlabs/skeleton-svelte` | `@tailwindcss/vite` pins `tailwindcss` exactly; Skeleton requires `tailwindcss ^4`; the two Skeleton packages have one version |
| `eslint` | `eslint`, `@eslint/js` | `@eslint/js` requires the ESLint major of its own number |
| `test-stack` | `vitest`, `@vitest/coverage-v8`, `jsdom`, `@testing-library/dom`, `@testing-library/jest-dom` | `@vitest/coverage-v8` pins `vitest` exactly; `jest-dom` requires one major of `vitest` and of `dom`; the last migration moved `vitest`, `jsdom` and `jest-dom` in one commit |

Each other direct package gets a PR of its own for a major bump. The `markdown-it` packages are not a family: the
lockfile shows no peer range that ties their majors.

#### 3.6 GitHub Actions

- One lane 1 group, `actions`, with the pattern `*` and `exclude-patterns` for `release-plz/action`. It takes the
  minor and patch releases of each other action.
- A major release of an action is a PR of its own. With the tags of today, 15 Actions PRs arrived in 10 months. The
  owner merged 9 of them, 7 within 3 days.
- Standalone rule for `release-plz/action`: it is a 0.x action (`v0.5.149` today), and the plain number rule counts a
  bump from 0.5 to 0.6 as "minor". Each bump of it is a PR of its own. This is the rule of section 3.4 for a 0.x
  dependency.
- One `ignore` rule: `taiki-e/install-action` with `update-types: ["version-update:semver-patch"]`. The action then
  moves on a minor release, a major release, or a security update. Of its 53 patch releases since 2026-09-01, 49
  only update the version lists of tools, and each `tool:` input in the workflows pins its version. Accepted cost: a
  patch-level fix of the action itself arrives with the next minor release (4 minor releases in the same 15 weeks).

#### 3.7 Holds

A hold is an `ignore` rule with `update-types`, never a `versions` range. Each rule has a comment with the reason
and the condition that ends the hold. For a crate, the reason comes from the comment in the root `Cargo.toml`. For
`typescript`, it comes from the peer ranges in `frontend/package-lock.json`.

| Dependency | Rule | Reason | Ends when |
| --- | --- | --- | --- |
| `parking_lot` | `version-update:semver-major` | `moka`, `futures-intrusive` and `dashmap` require the 0.12 line; a bump adds three duplicates | Those crates accept 0.13 |
| `der`, `spki`, `const-oid`, `x509-cert` | `version-update:semver-major` | `x509-ocsp` 0.2.1 and `openidconnect` 4.1.0 (through `rsa` 0.9) require the old lines | Both accept the new lines |
| `bollard` | `version-update:semver-major` | `testcontainers` 0.28 requires `bollard` 0.21 | The used `testcontainers` release accepts a newer `bollard` |
| `tokio-tungstenite` | `version-update:semver-major` | `axum` 0.8.9 requires the 0.29 line | An `axum` release accepts 0.30 |
| `tower-http` | `version-update:semver-major` | `reqwest` 0.13.5 requires the 0.6 line | A `reqwest` release accepts 0.7 |
| `nix` | `version-update:semver-major` | `russh-cryptovec` 0.62 (from `russh` 0.65) requires the 0.31 line | The used `russh` release accepts 0.32 |
| `typescript` (npm) | `version-update:semver-major` and `version-update:semver-minor` | `typescript-eslint` 8.74.0 accepts TypeScript below 6.1.0 only. `@sveltejs/kit` 3.4.1 (`^6.0.0`) and `svelte-check` 4.7.9 (`^5.0.0` or `^6.0.0`) accept no TypeScript 7 | The minor part: `typescript-eslint` accepts the newer minor line. The major part: `typescript-eslint`, `@sveltejs/kit` and `svelte-check` accept the newer major line |

For a 0.x crate, the Cargo rule of Dependabot applies `version-update:semver-major` to a new minor number too.

`rand` and `notify-debouncer-full` get no hold. The comment for `rand` explains the choice of the 0.10 line and
names no newer line to avoid. `notify-debouncer-full` has no hold comment, and no newer line exists.

Two limits that the policy doc must state:

- An `ignore` rule with `update-types` does not block a security update
  (`common/lib/dependabot/config/ignore_condition.rb:40-42`). Only a rule with a `versions` list does, and this
  design uses none.
- A hold makes the newest compatible release the "newest" one again. So lane 1 keeps offering the patches of a held
  crate.

Policy rules:

- The maintainer merges a lane 2 PR after the migration, or declines it and adds a hold for that dependency in the
  same change, with the reason.
- At each monthly run, the maintainer checks the end condition of each hold. `futures-intrusive` (through `sqlx`)
  and `dashmap` (through `russh-sftp`) are not direct dependencies, and no PR names them. So only this check shows
  when they accept the newer `parking_lot` line.
- When a PR bumps the blocker of a hold, the rule of section 3.3 ends the hold in that PR.

### 4. Supporting changes

**Workflows, pin by commit SHA.** Each `uses:` line of an action that publishes version tags changes from a tag to
the full commit SHA of the most specific release tag, with a comment that ends with exactly that version:
`uses: actions/checkout@<40-character SHA> # v7.0.1`. Today 93 lines (17 actions) name a moving major tag such as
`v7`, and the 2 lines of `release-plz/action` name the exact tag `v0.5.149`. For an annotated tag, the SHA is the
commit that the tag points to, not the tag object. `release-plz/action` has annotated tags: `git ls-remote` prints
two lines for `v0.5.149`, and the line that ends with `^{}` holds the commit. The major tag of each of the 17
actions names the commit of its newest exact tag (V29), so the pins keep the code that runs today. This changes 95 of the 109 `uses:`
lines (18 actions) one time. Dependabot reads the version from the tag on the pinned commit, proposes each newer
release after the cooldown, and rewrites the SHA and the comment.

Exception: `dtolnay/rust-toolchain@stable` (14 lines) stays. `stable` is a branch, and the repository of the action
has one tag, `v1`. Dependabot proposes nothing for a branch ref. The pinned compiler comes from
`rust-toolchain.toml`, not from this ref.

**Workflows, the release-plz workflow check.** `ci/verify_release_plz_workflow.sh` accepts a `release-plz/action`
pin only as an exact version tag today, so it fails on a SHA pin. The owner chose the SHA pin for this action on
2026-12-13. The pattern `TAG_RE` of the check changes to a 40-character commit SHA:
`^release-plz/action@[0-9a-f]{40}$`. Each other rule of the check stays: exactly two `uses:` lines with equal pins,
no `with.version`, the commands, the env keys, the timeouts, and no `taiki-e/install-action` step in the
`release-pr` job. The pattern change and the two pin changes land in one commit, because each fails without the
other. Some texts describe the pin as a tag today: the header comment of the check ("exact-tag", "the same exact
tag", "The tag check needs the vX.Y.Z form", "a Dependabot tag bump"), its message label "tags equal", and the
comment above the first use in `release-plz.yml` ("Exact tag", "manual tag bump"). Each of these texts is reworded
for the SHA pin. After the change, `git grep -n -i -E 'exact.tag|tag bump|tags equal|tag check' --
ci/verify_release_plz_workflow.sh .github/workflows/release-plz.yml` finds no line. A Dependabot bump rewrites both lines in one PR, so the equal-pins
rule passes on a bump.

**Workflows, one CI run for a Dependabot commit.** The rule is an outcome: a commit on a `dependabot/**` branch
starts no `push` run of `ci.yml` and no `push` run of `agent-core-batch-ci.yml`. The implementation reads the two
`push` triggers first. A `push` trigger that is already limited to `main` gets no change, because it already gives
the outcome. Any other `push` trigger gets the `branches` list `['**', '!dependabot/**']`, with the negated pattern
after `'**'`. Today the `push` trigger of `ci.yml` has `branches: ['**']`, and the `push` trigger of
`agent-core-batch-ci.yml` has no filter, so each of the two gets the list. A `push` trigger with a `branches` list and
no `tags` list starts no run for a tag push, so `agent-core-batch-ci.yml` stops its tag-push runs. A trigger limited
to `main` gives the same result. `branches-ignore` cannot be used next to `branches`. The `pull_request` trigger
does not change. A Dependabot commit then gets the `pull_request` run only, and that run does the diff-aware
`cargo deny` check, which fails only for a violation that the base branch does not have. Limit: on a Cargo PR,
`backend-deny` can stop with "cargo deny produced no output for origin/main" (V31). That message is a fault of the
script, not a new violation, and its cause is not proven. Its fix is separate work (see Dependencies). The rule is an outcome
because open work limits the same two triggers to `main` (see Dependencies), and that work can land before or after this one.

**`AGENTS.md`.** The sentence "some specify `rust-version = "1.91"`" in the codebase layout section is not true: no
manifest sets `rust-version`. It is replaced by the outcome of section 6. The new sentence names
`rust-toolchain.toml` as the only compiler control, and it holds no version number and no count.

**No change** to the root `Cargo.toml`, the crate manifests, `frontend/package.json` and `rust-toolchain.toml`. The
caret requirements already give lockfile-only compatible bumps for Cargo.

### 5. Security updates

- Security updates get no group (`applies-to: security-updates` is not used). One red fix in a group would block
  the other fixes, which is the measured failure of mixed groups.
- A security update does not wait for the cooldown: in the source, a security job passes no cooldown.
- No hold blocks a security update, because each hold uses `update-types` (section 3.7).
- That the hosted service starts a security update from an alert and not from the schedule, and that the PR limit
  does not count security updates, is not in the source. The docs check of the implementation task confirms both.

### 6. Rust toolchain and minimum Rust version

**The `rust-toolchain` ecosystem is not adopted.** Reasons:

- Its cooldown has no effect for a numeric channel such as `1.100.1`. The release list of the ecosystem has no
  dates, and the source then allows the bump (V34). So the 14-day rule cannot hold for it.
- A pin bump is a migration, not a merge: the last bump (1.97.0 to 1.100.1) touched 35 files, with lint fixes and a
  fixture update.

The pin in `rust-toolchain.toml` stays a manual migration. Other source questions: the updater replaces the version
string, so `components` and the comment stay (a comment with the old version changes too, V34); a lint fix goes on the
bump branch; no `rust-version` moves with the pin.

**No manifest gets `rust-version`.** With resolver "3", Cargo uses the active compiler version as the bound when no
member sets `rust-version`. The pin selects that compiler for local runs and for Dependabot. So a lockfile update
already keeps transitive crates inside what the pinned compiler can build. A direct bump that needs a newer compiler
can still arrive, because Dependabot retries the bumped crate with `--precise`. CI then fails at compile, and the
bump waits for the next toolchain migration.

### 7. Policy section in `docs/development/dependency-policy.md`

A new section, "Dependency updates (Dependabot)", holds:

- The two lanes, the cooldown, the monthly run, and the terms of this spec, with the note that they are not the
  domain terms of `CONTEXT.md`.
- The group tables of section 3, or a pointer to the comments in `dependabot.yml` where a table would repeat them.
- How to handle each PR type:
  - **Lane 1 group PR.** Merge when green. When `backend-deny` stops with the no-output fault of section 4, run
    `cargo deny check bans` on the branch; a duplicate that `main` does not have is new. When there is a new duplicate, apply
    the lock pins that the comment block "Cargo.lock pins" of `deny.toml` lists, or add a skip entry with a reason.
    When the generated-files step of `backend-test` fails, run `./scripts/regen-api.sh` on the branch. When
    `format:check` fails after a `prettier` bump, format on the branch.
  - **Lane 2 PR.** Do the migration on the branch and merge, or decline it and add a hold in the same change. Do not
    leave it undecided (section 1).
  - **Standalone PR of a 0.x dependency** (the four npm packages of section 3.4 and `release-plz/action`). Handle a
    new minor number with the steps for a lane 2 PR, and a patch with the steps for a lane 1 PR. After a bump of `@hey-api/openapi-ts`, run
    `./scripts/regen-api.sh` on the branch when the check of the generated files fails.
  - **Order of merges.** Make a fix that does not depend on the bump (a lock pin) on `main`, then comment
    `@dependabot rebase`. A `deny.toml` skip entry always depends on the bump: put it on the PR branch, in the same
    commit as the duplicate that it names. On `main` before the bump, cargo-deny gives an `unmatched-skip` or
    `unnecessary-skip` warning, and `scripts/check_deny.sh` treats a warning as an error (V33). Merge the PRs with no added
    commit first. After a conflict on a PR with an added commit, regenerate `Cargo.lock` with
    `cargo update -p <crate> --precise <version>`, not a text merge.
  - **Security update.** It arrives alone and at once. Handle it before the other PRs.
  - **GitHub Actions PR.** Read the release notes of each action in the group. A PR that raises a `tool:` version
    must also move the `taiki-e/install-action` pin by hand when the pinned release does not know that version
    (`zola` fails in that case; a crate tool falls back to `cargo-binstall`). A bump of `release-plz/action` arrives
    alone, and `ci/verify_release_plz_workflow.sh` checks that the two jobs keep one pin. A major release of an
    action is a lane 2 PR: read its release notes, then follow the lane 2 steps.
- The hold rules of sections 3.3 and 3.7: a declined bump becomes a hold, a PR that bumps the blocker of a hold also
  ends that hold, and the maintainer checks each end condition at each monthly run. Also the two limits of
  section 3.7.
- A new 0.x npm package or 0.x action gets an `exclude-patterns` entry and the standalone rule in the change that
  adds it. Without the entry, its breaking bump joins a lane 1 group.
- One CI run for a Dependabot commit: the `push` triggers of `ci.yml` and `agent-core-batch-ci.yml` skip
  `dependabot/**` branches (section 4).
- The exceptions: `dtolnay/rust-toolchain@stable`, the manual toolchain pin, the tool versions in `tool:` inputs and
  shell commands that Dependabot cannot see, and the two npm `overrides` that Dependabot does not retire.
- The commit prefixes and their effect on the release pipeline (section 2).

### 8. Expected cadence and volume

A release reaches a PR 14 to 45 days after its publish date. The PRs of a month open on the first day of the month
(an open assumption until the docs check of V16).

| Ecosystem | Baseline since 2026-09-01 | Expected with this design |
| --- | --- | --- |
| cargo | 44 PRs in 15 weeks (12.7 each month) | Up to 4 lane 1 PRs and about 4.4 lane 2 PRs each month |
| npm | 35 PRs in 15 weeks (10.1 each month) | Up to 4 lane 1 PRs and about 1 lane 2 PR each month |
| github-actions | 0 PRs (15 major-release PRs in 10 months before) | Up to 1 lane 1 PR, up to 1 `release-plz/action` PR and about 1.5 lane 2 PRs each month |
| Total | 22.9 each month | About 16 to 17 each month |

Data behind the numbers:

- crates.io publish dates, 13 weeks to 2026-12-12: the 103 direct crates had 130 compatible releases and 28 new
  breaking release lines (21 of them 0.x lines). In each week, 2 to 16 crates had a compatible release.
- Replay of monthly runs over 26 weeks with a 14-day cooldown, with the holds applied and one PR for each family:
  each of the 6 runs had compatible bumps (median 19 crates in a run, so about 5 in a lane 1 PR), and the runs opened
  26 lane 2 PRs (at most 10 in one run).
- npm registry, same 13 weeks: the 41 direct packages had 195 releases on their current major line and 4 new major
  lines. The four belong to two families.
- Churn ranking, same 13 weeks, by count of releases. Cargo: `rmcp` 13, `russh` 9, `tokio` 8, and `mdns-sd`, `uuid`,
  `trybuild` and `serde_json` 6 each. npm: `@lucide/svelte` 45, `vite` 15, `@sveltejs/kit` 13, `@types/node` 13,
  `svelte` 11 and `typescript-eslint` 10. Each of them is in a lane 1 group, so its compatible releases of one month
  arrive in one PR.

The replay assumes that the maintainer merges each PR at once. PRs that stay open lower the count.

### 9. Migration and items for an owner decision

The implementation does not merge, close or recreate a Dependabot PR. These items need the owner:

1. **The 22 open Dependabot PRs.** Recommendation for each class:
   - 4 PRs propose held crates (numbers 337, 338, 339, 340): close them. The holds stop new ones.
   - 2 group PRs belong to groups that no longer exist (355, 360): close them.
   - 13 single-dependency PRs opened under the old config (68, 156, 285, 295, 296, 297, 301, 307, 309, 310, 312,
     313, 356): close them. For three of them (`rand`, `mail-builder`, `mdns-sd`) the requirement in `Cargo.toml` is already
     past the proposed version. A bump of the others that is still due comes back in a group at the first run.
   - 3 PRs bump npm packages that are not direct dependencies (155, 237, 304). They are probably security updates.
     Read the alerts before a decision. This work did not read the security settings or the alerts.
2. **After the config is on the default branch:** confirm that GitHub shows no config error for the three entries,
   and that the first Dependabot PR shows one run of each of the two CI workflows.
3. **Ecosystems outside this work.** `docker/` uses floating base image tags and has no Dependabot entry. `website/`
   has no manifest that Dependabot reads. The investigation found no strong reason to cover them.
4. **Not covered by any entry:** the 262 fixture manifests under `ci/testdata` and `xtask/tests`, which are outside
   the workspace.

## Decision log

Gated decisions (each answered by the owner on 2026-12-12, unless the row gives another date):

| Question | Answer | Rationale |
| --- | --- | --- |
| Which approach: compatible bumps only, two lanes, or one group for each family with all levels? | Two lanes | The measured failure is the mix of breaking and compatible bumps in one PR. Two lanes separate them and keep an automatic signal for breaking releases. The owner added: each held crate gets an ignore rule with its reason; the four 0.x npm packages get a rule outside lane 1; the lanes use update types that do not overlap; an `update-types` ignore rule never blocks a security update. |
| Must the workspace declare `rust-version`? | No | With resolver "3" the active compiler is the bound, and the toolchain pin selects it. Evidence that the owner asked for: `cargo update --dry-run` prints "Locking 68 packages to highest Rust 1.100.1 compatible versions". The owner also confirmed the rejection of the `rust-toolchain` ecosystem. |
| How must the workflows pin GitHub Actions: by SHA, by major tag, or by SHA for third-party actions only? | Each action by full commit SHA with a version comment | It is the only option where the cooldown holds for each release of an action. The owner added: pin the commit of the most specific tag; `default-days` only; the `@stable` exception goes into the policy doc; one patch ignore rule for `taiki-e/install-action`; the push-run removal uses a negated pattern. |
| Which cadence: weekly with 14 days, weekly with 14, 21 and 30 days, or monthly with 14 days? | Monthly with 14 days | The goal asks for a small number of PRs, the owner merged 10 of 285, and monthly runs give the lowest count. |
| How must the workflows pin `release-plz/action`: by commit SHA, or by exact version tag as the workflow check requires? | By commit SHA (answered on 2026-12-13) | After the pinning answer of 2026-12-12, the owner pinned this action to an exact tag and added a check that accepts only that form. The two decisions did not agree for this action. With the SHA pin, one rule covers each action that publishes version tags, and the release workflow holds the publish secrets. The pattern and the comments of the check change; each other rule of it stays. The owner also asked for a new rule in the check for the version comment of the two lines. The source of this work states no requirement for that rule, so it is a deferred item. |
| Two specs change the `push` trigger of `ci.yml` and `agent-core-batch-ci.yml` in different ways. Which rule must this spec follow: a fixed order, a relation with no order, or a stop? | A relation with no order (answered on 2026-12-13) | The open spec "CI / Workflow Reliability Hardening" limits the two `push` triggers to `main`. This spec gave the same triggers a list with a negated pattern. The two texts named different final states of the same lines. A trigger that is limited to `main` also gives one CI run for a Dependabot commit. So section 4 states the trigger rule as an outcome. The negated pattern of the pinning answer stays the form for a trigger that is not limited to `main`, and a trigger that is already limited to `main` gets no change. The owner's reason against a fixed order: the hardening work is idle, so a hard edge would hold this spec with no end date. |
| How to confirm the options against the official docs? | The Dependabot source at commit `f74bba03` is the authority for this spec | The session could not read the docs under the limits of the answer. The implementation task that writes the config checks each used option against the official docs. Behavior of the hosted service stays an open assumption until then. |
| Approval of section 3 as text | Approved on 2026-12-13, in the second round. Approved again on 2026-12-13, in the third round, after one defect fix in section 3.6 | The section is the one most likely to change under feedback. In the first round the owner changed four points: a PR that bumps the blocker of a hold also ends that hold, and `reqwest` and `russh` get no family; the maintainer checks each end condition at each monthly run, and the `typescript` end condition names three packages; the `frontend-rest` row names its members; the `dependency-type` key is applied by the source, not ignored. After the approval, one fact of section 3.6 was found wrong: the version of `release-plz/action` of today is `v0.5.149`, not `v0.5.99`. A fix in approved text goes back to the owner. |

Author decisions (each has a reason from data; none needed a gate):

- **No hold for `rand` and `notify-debouncer-full`.** The earlier list of 11 held crates was wrong for these two. The
  `Cargo.toml` comments give 9 holds. The cadence question used the list of 11; with 9 holds the replay gives the same
  monthly count (26 lane 2 PRs).
- **Generator crates and packages stay in lane 1 groups** (`utoipa`, `schemars`, `prettier`). A separate group would
  add a PR and save nothing: the fix is one regeneration on the branch, and the policy doc names it.
- **Family list from evidence only.** A lane 2 family needs a lockfile edge or a `Cargo.toml` comment. A family by
  topic would bring back mixed PRs.
- **`release-plz/action` gets the standalone rule of the 0.x npm packages.** It is the one 0.x action, and the owner
  set that rule for 0.x dependencies under the plain number rule.
- **`typescript` hold covers minor bumps too.** The peer range of `typescript-eslint` ends below 6.1.0.
- **One lane 1 group for GitHub Actions.** The source forbids one catch-all PR for an ecosystem. The Actions entry
  gives a lane 1 PR, a PR for each major release and a PR for `release-plz/action`, so it is not one PR. A split of
  lane 1 by area would add PRs for an ecosystem where the owner merged 9 of 15 PRs, 7 within 3 days.
- **Security updates get no groups; no `multi-ecosystem-groups`; defaults for labels, rebase and versioning.** See
  sections 2 and 5.
- **Commit prefix `chore` for Cargo and npm, `ci` for GitHub Actions.** The prefix follows the type of the
  hand-written commits of the same kind. The type has no effect on the release pipeline (section 2).
- **`website/` and `docker/` stay out.** No strong reason was found.
- **The open PRs are not touched.** The owner decides (section 9).

## Non-goals / out of scope

- Unrelated dependency bumps or refactors. This work changes no version requirement.
- The `rust-toolchain` ecosystem and a `rust-version` value (rejected, section 6).
- Dependabot entries for `docker/`, `website/` and the fixture manifests.
- A CI check for `dependabot.yml`. The file is validated one time in the implementation task.
- A new rule in the release-plz workflow check for the version comment of the pin (see Deferred).
- Any action on an existing Dependabot PR.
- Repository settings on GitHub (security updates, alerts, branch protection).
- Stale text in other docs (see Deferred).

## Documentation deliverables

- `.github/dependabot.yml`: a short comment for each group, each hold and each cooldown block.
- `docs/development/dependency-policy.md`: the new section of chapter 7 above. This file is the canonical home.
- `AGENTS.md`: the `rust-version` sentence of the codebase layout section. `bash ci/verify_agents_md_budget.sh` must
  pass. No other `AGENTS.md` text changes: the file links to the policy doc and does not copy it.
- `docs/security/filesystem-dependency-security.md` and `docs/hackme/11-supply-chain-dependency.md`: each says that
  Dependabot runs weekly with automatic PRs. Each gets the new cadence, the cooldown and the SHA pins. The first file
  is linked into the website, so `zola check` must pass.
- `website/README.md`, section "Bumping Zola": the rule to move the `taiki-e/install-action` pin when the pinned
  release does not know the new Zola version.
- `.github/workflows/release-plz.yml` and `ci/verify_release_plz_workflow.sh`: each comment and each message text
  that describes the pin as a tag is reworded for the SHA pin. Section 4 gives the `git grep` that must find no line
  after the change. `docs/development/quality-gates.md` and `AGENTS.md` call the check "action pins" and need no
  change.
- `.github/workflows/ci.yml` and `.github/workflows/agent-core-batch-ci.yml`: a comment above each changed `push`
  trigger names the `dependabot/**` exclusion, and for `agent-core-batch-ci.yml` the end of the tag-push runs.
- `docs/development/releases.md`: the step text "runs `actions/attest@v4`" names a tag ref. It names the action
  without a ref after the change.
- The rationale goes into the description of the implementation PR, with the data of this spec: the PR counts, the
  churn ranking, the verified families, the 0.x findings, a docs link for each option that is not obvious, and one
  line of reason for each supporting change.
- No ADR. The change is a build and CI policy, not an architecture decision of the product, and the source names
  the policy doc as its home.
- `markdownlint --config .markdownlint.json '**/*.md'` must pass for each changed Markdown file.

## Validation (assumption ledger)

Sources: the Dependabot source is a shallow clone of the public `dependabot-core` repository at commit `f74bba03`
(2026-12-12). Each probe ran on 2026-12-12, unless the row gives another date.

### Tested

- **V1. A major tag of an action moves.** `git ls-remote --tags https://github.com/actions/checkout 'v7*'` prints
  `3d3c42e5…` for `refs/tags/v7` and `refs/tags/v7.0.1`, and `9c091bb2…` for `refs/tags/v7.0.0`. The same command for
  `release-plz/action` and `'v0.5*'` prints a tag object line and a `^{}` commit line for each tag. For `v0.5.149`,
  the newest release on 2026-12-13, the tag object is `c9b2af55…` and the commit is `9e6a522c…`.
- **V2. The negated branch pattern is valid, and `branches-ignore` next to `branches` is not.** `actionlint` 1.7.12
  on a scratch workflow with `branches: ['**', '!dependabot/**']` and a SHA pin with a version comment: exit 0. On a
  scratch workflow with `branches` and `branches-ignore` for `push`: exit 1, "both "branches" and "branches-ignore"
  filters cannot be used for the same event".
- **V3. Without `rust-version`, the toolchain pin bounds lockfile updates.** `cargo update --dry-run` in the
  workspace (cargo 1.100.1) prints "Locking 68 packages to highest Rust 1.100.1 compatible versions". In a scratch
  package with `rust-version = "1.64"`, `cargo update -p clap --precise 4.6.10` locks 4.6.10 and only prints
  "requires Rust 1.85": `--precise` overrides the bound.
- **V4. No manifest sets `rust-version`.** `cargo metadata --no-deps --offline`: 79 workspace packages, 0 with
  `rust_version`.
- **V5. Group update types are Cargo-aware; cooldown levels are not.** Source:
  `semver_grouping_rules.rb:47-49,87-153` and `cargo/lib/dependabot/cargo/version.rb:180-190` (0.2.3 to 0.3.0 is
  "major"); `common/lib/dependabot/package/release_cooldown_options.rb:63-78` (plain number comparison).
- **V6. Groups with update types that do not overlap are complementary; `*` has the lowest rank; a bump that fits no
  group gets its own PR.** Source: `dependency_group_engine.rb:195-205`, `pattern_specificity_calculator.rb:19-37`,
  `semver_grouping_rules.rb:28-30`. `exclude-patterns` is read in `common/lib/dependabot/dependency_group.rb:59-67`.
  For `dependency-type` in a group, `dependency_group_engine.rb:61-80` only logs a warning for an ecosystem that does
  not support the key, and `dependency_group.rb:125-132` applies the key for each ecosystem.
- **V7. Cooldown takes the newest release older than the window; a security job passes no cooldown; GitHub Actions
  reads `default-days` only; with no cooldown block the open-source updater applies 3 days.** Source:
  `common/lib/dependabot/package/package_latest_version_finder.rb:171-196`,
  `updater/lib/dependabot/updater/operations/update_all_versions.rb:256`,
  `github_actions/lib/dependabot/github_actions/update_checker/latest_version_finder.rb:380-386`, `updater/lib/dependabot/job.rb:43`.
- **V8. An `update-types` ignore rule does not block a security update, and Cargo applies the major rule to a new
  0.x minor number.** Source: `ignore_condition.rb:40-42`, `cargo/lib/dependabot/cargo/version.rb:53-99`.
- **V9. A SHA pin gets its version from the most specific version tag on the commit; Dependabot rewrites the SHA and
  a comment that ends with the version; a branch ref gets no proposal.** Source:
  `common/lib/dependabot/git_commit_checker.rb:267-282,433-436`,
  `github_actions/lib/dependabot/github_actions/package/package_details_fetcher.rb:75-100`
  (`release_list_for_git_dependency`: no version for a branch ref), `update_checker.rb:265-288` (`updated_ref`) and
  `github_actions/lib/dependabot/github_actions/file_updater/workflow_updater/version_commenter.rb`
  (`updated_comment`, `new_comment`). One update rewrites each `uses:` line of
  the action in a workflow file: `github_actions/lib/dependabot/github_actions/file_updater/workflow_updater.rb:155-162`.
- **V10. `taiki-e/install-action` facts.** Shallow clone at commit `062d8285`. `CHANGELOG.md`, releases since
  2026-09-01: 53 patch and 4 minor; 49 of the 53 patch releases hold only "Update `<tool>@latest`" entries.
  `main.sh:1030-1052`: an unknown version of a tool whose manifest has no `rust_crate` value stops with an error
  (`zola`); with that value it falls back to `cargo-binstall` (`cargo-deny`). `grep` over the workflows on
  2026-12-13: 6 uses in 3 workflows, each `tool:` input pins a version (`adrs`, `cargo-deny` 2 times,
  `cargo-llvm-cov`, `cargo-machete`, `zola`), and no workflow sets the `fallback` input.
- **V11. Release rates and the replay.** Local crates.io sparse-index cache (field `pubtime`) for the 103 direct
  crates, and `npm view <package> time --json` for the 41 direct packages. Results: section 8. Limit of the method:
  the cache file of a crate changes only when cargo fetches a changed index entry; `cargo update --dry-run` asked
  for each lock package on the same day.
- **V12. The holds match the manifest.** The comment block above each of the 9 held crates in the root `Cargo.toml`
  was read. `Cargo.lock`: `futures-intrusive` has the dependents `sqlx-core` and `sqlx-sqlite`, and `dashmap` has the
  dependent `russh-sftp`. `frontend/package-lock.json`, peer ranges for `typescript`: `typescript-eslint` 8.74.0 has
  `>=4.8.4 <6.1.0`, `@sveltejs/kit` 3.4.1 has `^6.0.0`, and `svelte-check` 4.7.9 has `^5.0.0 || ^6.0.0`.
- **V13. Release pipeline effect of a commit.** `release-plz.toml` has no commit parser. History: a commit that
  touches only root Cargo files or only workflow files is in no changelog; a commit that touches only
  `frontend/package.json` and its lockfile is under "Other" in the two controller changelogs.
- **V14. Commit forms pass the hooks, and the prefixes match the history.** The commit-msg hook regex accepts
  `chore` and `ci` with any scope. The header length limit of commitlint is a warning. `git log` on 2026-12-13: 69
  hand-written `chore(deps)` commits (newest 2026-12-07), 12 hand-written `build(deps)` commits (newest 2026-08-17),
  and 10 `chore(deps)` commits by Dependabot.
- **V15. One root Cargo entry works.** Dependabot opened 164 Cargo PRs with `directory: "/"` since 2026-02-16.
- **V21. The release-plz workflow check accepts a SHA pin after one pattern change.** Probe of 2026-12-13 on a
  scratch copy of `ci/verify_release_plz_workflow.sh` and `release-plz.yml`, with `yq` v4.54.3. Both pins replaced
  with `release-plz/action@9e6a522c… # v0.5.149` (the full SHA) and the check unchanged: exit 1, three lines
  "expected match `^release-plz/action@v[0-9]+\.[0-9]+\.[0-9]+$`". The same workflow and the one changed line
  `TAG_RE='^release-plz/action@[0-9a-f]{40}$'`: exit 0, "verify_release_plz_workflow: OK". The changed check on the
  workflow of today, with its tag pins: exit 1.
- **V29. Each major tag names the commit of an exact tag.** Probe of 2026-12-13, for the 17 actions with a major
  tag: `git ls-remote --tags https://github.com/<repository> 'refs/tags/vN' 'refs/tags/vN^{}' 'refs/tags/vN.*'`,
  with the peeled `^{}` line for an annotated tag. Each major tag names the commit of its newest exact tag, for
  example `actions/checkout` `v7` and `v7.0.1` (`3d3c42e5`), `Swatinem/rust-cache` `v2` and `v2.9.3` (`d1527c8f`).
- **V31. The deny check stops with a script fault on most Dependabot Cargo PRs.** Probe of 2026-12-13:
  `gh run list --workflow ci.yml --event pull_request --created '>=2026-09-01'`, the 49 runs on
  `dependabot/cargo/*` branches, each read with `gh run view <id> --log-failed`. `backend-deny` stopped with "cargo
  deny produced no output for origin/main" in 31, reported "New violations introduced" in 7, and gave no deny line
  in 11. The `release-plz-*` PR runs pass `backend-deny`. The cause of the no-output stop is not proven.
- **V32. The Cargo cooldown does not gate transitive crates.** Source: dependabot-core
  `cargo/lib/dependabot/cargo/file_updater/lockfile_updater.rb:90-92` (`cargo update -p <dependency_spec>`) and
  `:507,529` (the bumped crate is pinned to `=version`). No step checks the release date of a crate that the update
  moves as a side effect.
- **V33. A skip entry on `main` before the bump turns the deny check red.** Probe of 2026-12-13 on a `git archive
  HEAD` copy at `cb441bd0d`, cargo-deny 0.20.2, `cargo deny --offline check bans`: today's `deny.toml` gives "bans
  ok"; with a skip `itertools@0.15.0` (not in the lockfile), `warning[unmatched-skip]`; with a skip
  `itertools@0.14.0` (the one locked version), `warning[unnecessary-skip]`. `scripts/check_deny.sh:19-27` (full
  mode, run on push to `main`) fails on a line that starts with `warning[`. `deny.toml` sets no other level for
  these lints.
- **V34. The `rust-toolchain` ecosystem has no cooldown in effect and replaces the version string.** Source:
  dependabot-core at `f74bba0`: `rust_toolchain/.../package/package_details_fetcher.rb:41` builds each release with a
  version and no date; `common/.../package/package_latest_version_finder.rb:199-208` returns
  `missing_release_date_blocks_update?` for a release with no date, and `:377-378` returns `false`, so the bump is
  allowed; `rust_toolchain/.../file_updater.rb:54` is `content.gsub(previous_version, version)` over the whole file.
- **V30. The PR measurements of the Problem section.** Probe of 2026-12-13:
  `gh pr list --author 'app/dependabot' --state all --limit 400 --json number,state,createdAt,closedAt,mergedAt,headRefName,mergeable`.
  Result: 285 PRs (253 closed, 22 open, 10 merged); 79 since 2026-09-01 (44 cargo, 35 npm); closed without a merge
  after a median of 6 days; merged after 0 to 45 days; 15 of the 22 open PRs `CONFLICTING`; median open age 60
  days. `gh run list --workflow ci.yml --branch main` and `gh run view`: 4 failed `main` runs since 2026-12-03, 3
  of them with `backend-deny` red. The same `gh pr list` with `--state open --json number,statusCheckRollup`: 21 of
  the 22 open PRs have a check with the conclusion `FAILURE`.
- **V24. A breaking newest release stops lane 1 for that dependency (limit of section 1).** Source:
  `semver_grouping_rules.rb:42-70` (`allow_grouping?` compares the current version with `checker.latest_version`
  for npm and GitHub Actions), `semver_grouping_rules.rb:87-102` (`cargo_allow_grouping?`, the same for Cargo)
  and `update_all_versions.rb:324-341` (a bump that no group accepts gets its own PR).
- **V25. A lane 1 Cargo PR changes `Cargo.lock` only.** Source: `cargo/lib/dependabot/cargo/update_checker.rb:148-158`
  (default strategy `BumpVersionsIfNecessary`) and `cargo/update_checker/requirements_updater.rb:65-82` (the
  requirement changes only when it does not allow the new version). Probe of 2026-12-13: a `tomllib` read of the
  root `[workspace.dependencies]` finds 103 registry requirements, each a bare version (a caret requirement). A
  `tomllib` read of the 79 other tracked `Cargo.toml` files (without `ci/testdata` and `xtask/tests`), all
  dependency tables and `target.*` tables included, finds 0 entries that are not `workspace = true`, `path` or
  `git`.
- **V26. The lane 2 families have lockfile evidence.** Probe of 2026-12-13, a `tomllib` read of `Cargo.lock` and a
  JSON read of `frontend/package-lock.json`. Edges found: `tokio-rustls` to `rustls`; `sea-orm-migration` to
  `sea-orm`; `utoipa-axum` and `utoipa-swagger-ui` to `utoipa`; `mail-send` to `mail-builder`; `tracing`,
  `tracing-subscriber`, `tracing-journald` and `tracing-test` to `tracing-core`; `sha2` and `hmac` to `digest`;
  `totp-rs` to `hmac`; `testcontainers` to `bollard`; `axum` to `tokio-tungstenite`. No edge from `russh-sftp` to
  `russh`. npm: `@sveltejs/kit` 3.4.1 names `svelte`, `vite` and `@sveltejs/vite-plugin-svelte`; `adapter-static`
  names `@sveltejs/kit`; `@vitest/coverage-v8` 5.1.2 pins `vitest` 5.1.2; `jest-dom` 8.0.0 has `vitest >=5 <6`
  and `@testing-library/dom >=10 <11`; `@eslint/js` 10.0.1 has `eslint ^10.0.0`; `@tailwindcss/vite` pins
  `tailwindcss` 4.3.5; `@skeletonlabs/skeleton` has `tailwindcss ^4.0.0`.
- **V27. Dependabot uses the toolchain pin and retries with `--precise`; `dtolnay/rust-toolchain` has one tag.**
  Source: `cargo/lib/dependabot/cargo/file_fetcher.rb:507-515` (fetches `rust-toolchain.toml`) and
  `cargo/file_updater/lockfile_updater.rb:95,108-110` (`force_precise_update`). Probe of 2026-12-13:
  `git ls-remote --tags https://github.com/dtolnay/rust-toolchain` prints only `refs/tags/v1`.
- **V28. The `taiki-e/install-action` patch rule acts on a SHA pin only when the pinned commit has a version tag.**
  Source: `github_actions/lib/dependabot/github_actions/file_parser.rb:119-127` (the version of a SHA pin comes
  from `version_for_pinned_sha`) and `common/lib/dependabot/config/ignore_condition.rb:56-58` (no version gives no
  ignored versions). Section 4 pins each action to the commit of a release tag, so the version exists (V9).

### Gated

- **V16. Official docs.** Gate of 2026-12-12, question "How must I confirm the Dependabot options against the
  official GitHub docs?". The owner accepted the source as the authority. The implementation task that writes the
  config checks each used key against the options reference: `groups` (`patterns`, `exclude-patterns`,
  `update-types`), `cooldown.default-days`, `schedule.interval`, `schedule.time`, `open-pull-requests-limit`,
  `commit-message` (`prefix`, `include`), `ignore` (`dependency-name`, `update-types`). It also checks these
  statements about the hosted service, which the source does not show: a monthly run starts on the first day of the
  month; the default time zone is UTC; a group PR counts as one toward the PR limit; security updates start from an
  alert and ignore the schedule and the PR limit; the default `allow` rule covers direct dependencies; the hosted
  service applies the `cooldown` block as the source does; a `push` trigger with a `branches` list and no `tags`
  list starts no run for a tag push. If a docs page contradicts a row, the task stops and
  reports the row. It does not choose a new design.
- **V17. Monthly cadence, SHA pins, no `rust-version`, two lanes.** Gates of 2026-12-12, questions "Which approach
  must the Dependabot redesign use: A, B or C?", "Must the workspace declare a minimum Rust version (`rust-version`)
  in the root Cargo.toml: A (yes, equal to the toolchain pin), B (no), or C (yes, lower than the pin)?", "How must
  the workflows pin GitHub Actions: A (each action by full commit SHA with a version comment), B (major tags, as
  today), or C (SHA only for actions that GitHub does not own)?" and "Which cadence must Dependabot use for cargo,
  npm and GitHub Actions: A (weekly runs, 14-day cooldown at each level), B (weekly runs, cooldown of 14 days for
  patch, 21 for minor, 30 for major), or C (monthly runs, 14-day cooldown at each level)?". The SHA pin for
  `release-plz/action`: gate of 2026-12-13, question "How must the workflows pin release-plz/action: A (by commit
  SHA, as each other action) or B (by exact version tag, as your new workflow check requires)?".
- **V23. The trigger rule of section 4 is an outcome, with no fixed order to the hardening work.** Gate of
  2026-12-13, question "Two specs change the push trigger of ci.yml and agent-core-batch-ci.yml in different ways:
  which rule must the Dependabot spec follow, Sequence, Relate or Abort?". The owner answered Relate. The state of
  the two triggers on 2026-12-13 was read from the two workflow files: `ci.yml` has `branches: ['**']` under `push`,
  and `agent-core-batch-ci.yml` has `push:` with no filter.

### Deferred probes

- **V18. The new `dependabot.yml` is schema-valid.** Artifact: the new file. Probe, in the task that writes it:
  `uvx check-jsonschema==0.40.0 --builtin-schema vendor.dependabot .github/dependabot.yml` exits 0 (the built-in
  schema is the SchemaStore `dependabot-2.0.json`). On failure, the task fails. It could not run earlier: the file
  does not exist, and the permission check of the spec session refused a validator run on a sample.
- **V19. The changed workflows are valid and each pin is correct.** Artifact: the changed workflow files. Probe, in
  the task that changes them: `actionlint` exits 0; `bash ci/verify_release_plz_workflow.sh` exits 0; for each
  pinned action, `git ls-remote --tags <repository>` shows the pinned SHA for the tag that the comment names (the
  peeled `^{}` line for an annotated tag). On failure, the task fails.
- **V20. GitHub accepts the config.** Artifact: the file on the default branch of the GitHub repository. Probe: the
  Dependabot status of the repository shows no config error for the three entries. No task can run it, because no
  task pushes. The owner runs it after landing (section 9, item 2). On failure, the owner reports it before any old
  PR is closed.
- **V22. A Dependabot commit starts no push run.** Artifact: the changed triggers on the default branch of the
  GitHub repository, and the first Dependabot PR after landing. Probe: the checks of that PR show one run of `ci`
  and one run of `agent-core-batch-ci`, each for the `pull_request` event. V2 proves only that the pattern is valid
  syntax. No task can run this probe, because no task pushes. The owner runs it with V20. On failure, the owner
  reports it, and the config stays.

<!-- markdownlint-disable-next-line MD036 -->
**Risk register**

- risk: contract=§3.1: a lane 1 group lists only minor and patch | mistake=no update-types key, or major in the list; a breaking bump joins
- risk: contract=§3.4 and §3.6: a 0.x npm package or action is in no group | mistake=the `*` group has no exclude-patterns entry for it
- risk: contract=§3.7: a hold is an ignore rule with update-types | mistake=a versions range, which also blocks security updates
- risk: contract=§3.7: a hold on a 0.x crate uses semver-major | mistake=semver-minor is used; the breaking 0.x bump still opens a PR
- risk: contract=§3.6: the install-action rule ignores semver-patch only | mistake=it has no update-types key; the action never moves
- risk: contract=§2: each of the three entries has cooldown default-days 14 | mistake=an entry has no cooldown block; 3 days apply
- risk: contract=§4: no push run for a dependabot/** commit, pull_request is unchanged | mistake=the `!` pattern stands before `**` and has no effect
- risk: contract=§4: a push trigger limited to main gets no change | mistake=the `**` list replaces it; feature branches get push runs again
- risk: contract=§4: an action pin is the commit of the release tag | mistake=the pin is the SHA of an annotated tag object, not the commit
- risk: contract=§4: the pin comment ends with the full version | mistake=the comment names the major tag; Dependabot cannot rewrite it
- risk: contract=§4: the release-plz check accepts a 40-character SHA pin | mistake=the pattern and the two pins land in different commits
- risk: contract=§3.7: the der hold names all four crates | mistake=a member has no ignore rule; its bump adds a duplicate that cargo deny bans
- risk: contract=§4: V19 compares the pin with the peeled tag commit | mistake=it compares tag objects; an annotated tag looks like a moved pin
- risk: contract=§4: `dtolnay/rust-toolchain@stable` stays a branch ref | mistake=it gets a SHA pin; the step freezes and no PR moves it
- risk: contract=§7: a deny.toml skip lands on the PR branch with its duplicate | mistake=the skip lands on main first; the main push run is red

## Dependencies

No new external dependency. The pinned action versions are the releases that the tags of today already select. The
V18 probe runs `check-jsonschema` 0.40.0 (the newest release, 2026-11-28) once through `uvx`; it is not a dependency
of the repository.

Cross-cycle predecessors. Each entry is open work that edits a file of this spec. Each one is a soft relation with
no order, unless the entry says otherwise.

- **CI / Workflow Reliability Hardening** (open spec; its plan has no approved review). It limits the `push` trigger
  of `ci.yml` and `agent-core-batch-ci.yml` to `main`, and it adds a job with new `uses:` lines. Its trigger change
  and the first form of the trigger rule of this spec named different final states of the same lines. The outcome
  rule of section 4 holds for each order: when the hardening change lands second, it replaces the list with `[main]`,
  and a Dependabot commit still gets no `push` run.
  - obligations: read the two `push` triggers again; keep a trigger limited to `main`; pin each new `uses:` line by SHA; run `actionlint`.
  - decided: Relate 2026-12-13
- **Release build dedup** (open spec). It moves the build jobs of `release-plz.yml` into a new workflow file, and it
  adds steps to `ci.yml`.
  - obligations: read the anchors again; pin each `uses:` line of that time by SHA, also in a new file; run `actionlint` on the combined tree.
- **Controller crate merge** (open spec). It edits the build matrix of `release-plz.yml`, `docker.yml` and the layout
  tree of `AGENTS.md`.
  - obligations: read the anchors again; keep its matrix and tree edits; change only the `uses:` lines and the `rust-version` sentence.
- **Self-test for the release-plz workflow check** (open task). It adds mutations of the check, and one of them
  mutates the pin pattern.
  - obligations: if the self-test exists at the edit, change its pin mutation with the pattern; run it and the check on the combined tree.
- **Make the base half of scripts/check_deny.sh work for pull requests that change Cargo.lock** (open bug). It fixes
  the script fault that the limit of section 4 names. This spec does not edit `scripts/check_deny.sh`.
  - obligations: none for this spec; until that fix lands, read a no-output stop of `backend-deny` as that fault.

## Deferred

- **Stale text in other docs.** `AGENTS.md`, `CONTRIBUTING.md` and
  `docs/development/README.md` name release-please, and the release tool is release-plz.
  `docs/development/releases.md` states bump rules that `release-plz.toml` does not hold.
  `docs/development/commit-messages.md` lists 9 of the 12 commit types that the hook accepts. One ADR says that some
  crates declare `rust-version = "1.91"`, and it points to the `AGENTS.md` sentence that this work replaces.
- **Clean-up of the open Dependabot PRs after the new config lands.** The owner closes or keeps each of the 22 PRs
  by the classes of section 9, and confirms that GitHub shows no config error.
- **A rule in the release-plz workflow check for the version comment of the pin.** In the answer of 2026-12-13 the
  owner asked that `ci/verify_release_plz_workflow.sh` also asserts a trailing comment of the form `vX.Y.Z` on both
  `release-plz/action` lines, equal on both lines, read with the `line_comment` operator of `yq`. The source of this
  work states no requirement for that rule, and the SHA pin works without it.

## Success criteria

- `.github/dependabot.yml` passes schema validation, and after landing GitHub reports no config error.
- Each of the 103 direct crates, the 41 direct npm packages and the 19 actions maps to a group of section 3, to a
  written standalone rule, or to the written `dtolnay/rust-toolchain@stable` exception of section 4.
- Each of the three entries has a cooldown of 14 days for each non-security bump. No setting delays a security
  update, and the policy doc cites the docs page that confirms it.
- No lane 1 group can take a breaking bump, and no lane 2 group can take a compatible bump.
- Each hold has its reason and its end condition in the file.
- Each action that publishes version tags is pinned by commit SHA with a version comment. `actionlint` passes, and
  `bash ci/verify_release_plz_workflow.sh` passes.
- A Dependabot commit starts one run of `ci.yml` and one run of `agent-core-batch-ci.yml`.
- `docs/development/dependency-policy.md` explains the lanes, the cooldown and each PR type, and it records the
  `rust-toolchain` decision, the MSRV decision and the commit prefixes with their release effect.
- `AGENTS.md` matches the manifests, and `bash ci/verify_agents_md_budget.sh` passes.
- `markdownlint --config .markdownlint.json '**/*.md'` passes, and `zola check` passes.
- Each design question of the source has an answer with a reason in this spec.

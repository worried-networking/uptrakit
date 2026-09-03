---
schema: sdd.review.spec-doc.v1
producer:
  step_ref: sdd-spec.write-spec
  iteration: 1
run:
  root_bead_id: uptrakit-u2q0p
spec: uptrakit-spec-2026-09-01-cli-auth-profiles
status: approved
---

# CLI Auth Profiles

## Problem and goal

The `uptrakit` CLI stores exactly one server URL and one API token (`crates/ui/cli/src/config.rs`: scalar
`Config { server, ca_pem }` in `config.json`, scalar `Credentials { token }` in `credentials.json`). An Operator who
works against more than one Controller, or with more than one identity, must log in again to switch. Each login
overwrites the previous credential.

Goal: the CLI holds N named auth profiles at the same time. Each profile binds a server URL, the login email, the
per-server CA pin, and the API token. One profile is the default. The Operator switches the default with
`uptrakit auth switch`, lists profiles with `uptrakit auth list`, deletes with `uptrakit auth remove`, and selects a
profile for one invocation with the new global `--profile` flag.

## Chosen approach

### Data model

Evolve the existing two-file store in place. The secret / non-secret split and the `write_secure_file_str` (0600)
write path stay unchanged. Old scalar fields are dropped without migration (owner decision): a legacy file
deserializes as an empty profile set and the Operator logs in again.

```rust
// config.json (config dir) — non-secret
#[non_exhaustive]
pub struct Config {
    #[serde(default)]
    pub profiles: BTreeMap<ProfileName, ProfileConfig>,
    #[serde(default)]
    pub default_profile: Option<ProfileName>,
}

#[non_exhaustive]
pub struct ProfileConfig {
    pub server: String,
    /// `None` marks a pin-only entry (created by `auth ca trust` before any login for that
    /// server, see Commands): no identity, never a refresh target, never the default.
    #[serde(default)]
    pub email: Option<String>,
    /// Per-server CA pin; `None` = system roots. Moves here from the old scalar `Config.ca_pem`.
    #[serde(default)]
    pub ca_pem: Option<String>,
}

// credentials.json (state dir, 0600) — secret
#[non_exhaustive]
pub struct Credentials {
    #[serde(default)]
    pub tokens: BTreeMap<ProfileName, ProfileCredential>,
}

/// Struct, not a bare string: the authn/authz proposal Milestone 4 plans to extend the stored
/// credential to `{access_token, refresh_token, expires_at}`. New fields land here additively.
/// (The wire type `OAuthTokenResponse` already carries optional `refresh_token`/`expires_in`
/// fields, but the device-grant handler leaves them `None` — it builds the body via
/// `OAuthTokenResponse::new` (`crates/ui/web-api/src/routes/oauth/token.rs:120`), whose
/// constructor hard-codes the three optionals to `None`
/// (`crates/shared/web-api-types/src/oauth/device.rs:181-189`); populating them is Milestone 4 scope
/// and needs a Controller-side change first — nothing exists today for `login()` to persist.)
#[non_exhaustive]
pub struct ProfileCredential {
    pub token: SecretString,
}
```

`ProfileName` is a newtype with `FromStr` and a typed `ParseProfileNameError`: non-empty, at most 128 chars, no
whitespace, no control characters, and no Unicode **format** characters (category `Cf`). The `Cf` clause is
load-bearing, not pedantry: `char::is_control()` covers only `Cc` (probed, see Validation item 25), so without
it a zero-width space, word joiner, BOM, or bidi override (U+200B/U+2060/U+FEFF/U+202E) is a valid name —
two profiles named `prod` and `pro<U+200B>d` (ZWSP inside) would then be distinct `BTreeMap` keys that render
identically in `auth list`, defeating the very collision hard error the naming rules exist to enforce, a
`/auth/me` email carrying one would derive a name the Operator can see but not type (`auth switch` fails
unknown-name against what looks like a listed name), and a bidi override could visually reorder `auth list`
output. The derivation sanitization maps `Cf` characters to `_` like every other disallowed character, so
derivation totality is unaffected. It serializes as a bare string (the plain newtype `Serialize` derive is
transparent) and revalidates on deserialize via `#[serde(try_from = "String")]` (the `MaskedEmail` precedent,
`crates/shared/types/src/masked_email.rs:32-34`), so it works as a JSON map key and a hand-edited file cannot
smuggle an invalid name past `FromStr`. Per the `#[non_exhaustive]` constructor rule (coding-standards), the new inner types
expose constructors (`ProfileConfig::new(server, email, ca_pem)`, `ProfileCredential::new(token)`);
`Config`/`Credentials` keep deriving `Default`. `BTreeMap` gives deterministic file output. Tokens move from
`String` to `SecretString` (fixes the standing secret-in-`String` rule violation; `SecretString` derives serde and
redacts `Debug`).

Store integrity rules (the keyed-map model makes every write a read-modify-write, unlike the scalar model):

- Every store write is a locked read-modify-write with the lock held only around local file I/O: acquire the
  lock, re-read both files, apply the command's delta, write, release. The delta is whatever the one command
  changes, applied to the re-read state: insert/replace/remove a profile key, set one field across the matching
  keys (the server-scoped CA operations), and/or repoint `default_profile` (`auth switch` repoints only; login
  inserts and repoints in the same locked write). Two
  concurrent invocations therefore cannot lose or tear a profile write (`write_secure_file` uses a fixed
  temp-file name, `crates/shared/directories/src/lib.rs:368`, so the rename alone does not protect racing
  writers). Mechanism: advisory locking on a dedicated `.profiles.lock` file in the config directory via the
  **non-blocking** `std::fs::File::try_lock()`/`try_lock_shared()` (std 1.89 `file_lock` stabilization, probed
  in Validation items 19 and 22; the pinned toolchain is 1.97.0) — no new dependency (see Validation item 10).
  Acquisition is bounded, never indefinite, and never parks an OS thread: the helper retries the non-blocking
  call in a short bounded loop with `tokio::time::sleep` between attempts, and a lock still contended after
  the bound fails the command with the typed lock-acquisition error naming `.profiles.lock`. Constraint (1)
  below keeps hold times to local file I/O, so the bound fires only on a wedged holder (a hung filesystem,
  a stopped process), where blocking forever with no message would be strictly worse. The **blocking**
  variants `lock()`/`lock_shared()` are rejected outright, not routed off-worker: they park the calling OS
  thread while the store I/O around them is async on a Tokio runtime (`save_config`/`save_credentials` are
  `async fn`, `config.rs:38`/`:58`; `write_secure_file` is async,
  `crates/shared/directories/src/lib.rs:335`) — a combination with a probed failure mode (see Validation
  item 21): a plain `#[tokio::test]` runs current-thread, where a worker blocked in `lock()` *is* the whole
  runtime and an intra-process contention test hangs forever, and even a multi-thread runtime loses its time
  driver while a worker blocks. Item 21's `spawn_blocking` routing was the interim contract for those
  blocking variants and is **superseded** by the bounded non-blocking acquisition: `try_lock` returns
  immediately, releasing (`unlock`/drop) does not block, and the retry sleep is an ordinary async await, so
  no store lock call needs `spawn_blocking` and the acquisition imposes no runtime-flavor constraint — the
  whole loop completes on a current-thread runtime (probed, see Validation item 24). (Running the whole
  locked read-modify-write as one `spawn_blocking` closure over synchronous file I/O stays rejected for the
  same reason as before: every write helper in `uptrakit-directories` is `async fn` — `create_secure_dir`,
  `write_secure_file`, the permission setters, `lib.rs:269`, `:335`, `:446` — and the secure-write invariant
  forbids a hand-rolled `fs::write` replacement, so the file I/O between the lock calls stays async on the
  runtime; see Validation item 22.) Intra-process contention tests therefore need no special runtime
  flavor: they declare `#[tokio::test(start_paused = true)]` like every other time-dependent test — the
  retry sleeps auto-advance, per the repo's testing rule — and `start_paused` **requires** the
  current-thread flavor (probed, see Validation item 24), so a multi-thread test mandate here would be not
  just unnecessary but incompatible with that rule. A wedged holder is simulated by a dedicated OS thread
  taking the lock outside the runtime and holding it across the test body — a load-bearing choice, not
  style: `start_paused` auto-advance is inhibited while a `spawn_blocking` task is outstanding (probed, see
  Validation item 25), so a `spawn_blocking` wedge would hold virtual time hostage and hang the test, while
  an outside-the-runtime OS thread leaves auto-advance free and the bound fires instantly in virtual time.
  The same probe confirms the inverse for the non-deadlock test: a holder doing real async file I/O keeps
  auto-advance inhibited exactly long enough that the retry loop waits it out rather than burning its bound
  in virtual time.
  The store's **write** helper creates the config and state directories before opening
  `.profiles.lock` — via the unconditional `create_secure_dir` route, whose always-fix-the-leaf chmod
  (`lib.rs:296-297`) doubles as permission healing on every write: today only `save_config` ensures the
  config dir (`config.rs:39-41`), so a first-run command would otherwise fail to open the lock file in a
  directory that does not exist yet. The read path's lighter preamble is specified in the
  torn-observation bullet below. Four explicit
  constraints, because today's `login()` loads `config` before the
  device-code poll and saves that snapshot minutes later (`auth.rs:486` → `:647-651`), which under a keyed map
  would silently delete profiles written by a concurrent login: (1) the lock is never held across network I/O
  or user interaction — a login acquires it only for the final write, after the grant; (2) any load taken
  before the ceremony (prompt seeding, candidate pins) is never the write basis — the write re-reads under the
  lock and applies its delta on top; (3) the lock is acquired exactly once per store mutation, inside the store
  helper, never wrapped around a caller that also takes it (`File::lock` blocks between two descriptors in the
  same process, so nesting self-deadlocks); (4) command preconditions are re-validated against the re-read state
  inside the lock — a delta whose precondition no longer holds fails the command with the same typed error the
  pre-lock check gives (example: `auth switch X` racing `auth remove X` — the switch re-reads, finds `X` gone,
  and fails with the unknown-name error instead of writing a dangling `default_profile`). The login write
  carries one such precondition on trust state: the run-resolved pin is a value collected before the ceremony,
  so under the exclusive lock the write re-checks that the matching profiles' pin set for the target server
  still equals the candidate set the run collected — a concurrent `auth ca trust`/`ca forget` changes it, and
  writing the stale run-resolved pin over one profile would manufacture exactly the disagreeing-pin state the
  server-scoped CA commands are designed never to produce. On mismatch the write aborts through the standard
  post-grant abort path (nothing persisted, orphan-token warning) with an error naming the concurrent rotation
  and the re-login remedy.
- A file that fails to deserialize (for example a hand-edited invalid profile name) fails the command with an error
  that names the file path and the offending key. Naming the key takes one deliberate step: a serde error raised
  by the map-key `try_from` surfaces only the parse reason and a line/column, never the key text (probed, see
  Validation item 17), and `serde_path_to_error` is not a workspace dependency. So the store's unlocked read
  primitive — the layer every load *and* the locked write's re-read go through (see the torn-observation
  bullet below; the shared-locking load helper only wraps it) — first
  parses the file into an untyped `serde_json::Value` and gates **shape before keys**: the top-level `Value`
  must be a JSON object, the `profiles`/`tokens` field (when present) must be an object, the
  `default_profile` field (when present) must be a JSON string or `null` — the `from_str` pre-pass below
  presupposes a string, and without this clause a wrong-typed value (`[]`, `{}`, a number) would surface the
  bare typed-deserialization error instead of the path-naming shape error — and every map-entry
  value — a profile value in `config.json` **and equally a token value in `credentials.json`** — must be an
  object; each violation is a typed error naming the file path and the shape reason (plus the entry key when
  an entry value is at fault — never the value itself, per the no-token-material rule below). The shape
  gate is load-bearing, not belt-and-braces: serde's derived struct `Deserialize` also accepts the
  **sequence** form (probed, see Validation item 25), so without it a top-level array — `[]`, or even a
  populated `[{...}, "name"]` — deserializes *cleanly* into the typed structs, and an empty array is
  indistinguishable from the legacy-file "empty profile set, log in again" outcome: a corrupt store would be
  reported as "no profiles" instead of failing closed. A one-element array as a profile value likewise
  populates `ProfileConfig` positionally. The typed deserialization therefore cannot be relied on to produce
  the shape error; the untyped gate must. After the shape gate the pre-pass runs every profile-map key through
  `ProfileName::from_str`, failing with a typed error that names the file path, the offending key, and the parse
  reason, before the typed deserialization; `#[serde(try_from = "String")]` stays as the smuggle-proof backstop.
  On `credentials.json` the pre-pass enumerates and validates the map keys only: the parsed `Value` holds token
  material in a plain, `Debug`-printing type — the opposite of `SecretString` — so it is dropped as soon as the
  keys are checked and never carried into an error, `rootcause` attachment, or log; the typed error for either
  file contains the path, the key, and the reason, never a value. The pre-pass also validates the
  `default_profile` value through `ProfileName::from_str` the same way — it holds a profile name but is not a
  map key, so the key sweep alone would miss it and a hand-edited malformed value would surface the bare serde
  error (probed, see Validation item 19). A structurally wrong file (a top-level array, a non-object profile
  or token value) fails at the shape gate; the typed error names the file path and the shape reason — a
  top-level or field-level violation has no key to name, an entry-value violation names its entry key.
  Fail closed; no skip-with-warning, the Operator fixes the file.
- Cross-file invariant: `config.json` is authoritative for profile existence. A profile with no matching
  credentials entry resolves as `NotLoggedIn` naming the profile, and `auth list` marks it `(no token)` — except
  a pin-only entry (`email: None`, see Commands), which is expected to have no credentials entry and renders as
  `(pin only)` instead. Pin-only resolution keys on `email: None` alone, config-side: a profile with
  `email: None` resolves as `NotLoggedIn` naming it even when a credentials entry exists under the same key —
  an implementation keyed on the credentials lookup instead would silently resolve and use a token for an
  entry `auth list` does not present as logged in. That same-key state is **not** hand-editing-only: it is
  exactly the pin-only-upgrade crash residue (the credentials-first write order below, applied to the upgrade
  carve-out in Profile naming), so it must be surfaced, not hidden — `auth list` renders it
  `(pin only, stray credential)` (structured state indicative: `pin_only_stray_credential`), never plain
  `(pin only)`, because the stray entry holds a live Controller-side token; `auth remove <name>` deletes both
  entries, and the retried upgrade login displaces the stray entry after printing the displaced-token notice
  (below) — the retry is that state's recovery path, exactly like the orphan-overwrite route. A
  credentials entry with no matching profile is never deleted automatically — the CLI cannot revoke the token
  Controller-side (see Deferred), which alone decides it; secondarily, on Linux the two files live in
  different directories with different backup/sync lifecycles (`config.json` under `XDG_CONFIG_HOME`,
  `credentials.json` under `XDG_STATE_HOME` — on macOS and Windows `AppDirs::resolve` maps the state dir to
  `data_local_dir`, on macOS the **same** `Application Support` directory as the config dir,
  `lib.rs:129-131`, so that split is Linux-only), and an older restored
  `config.json` must not silently destroy live credentials. `auth list` surfaces orphan credentials as
  `(orphaned credential)` rows; `auth remove <name>` deletes an orphan entry explicitly. One implicit
  replacement route exists and is deliberate, with two trigger shapes: a creation login targeting a key that
  already holds an orphaned credential, and an upgrade login (the pin-only carve-out, see Profile naming)
  targeting a pin-only entry whose key already holds a stray credentials entry — each typically its own
  crash residue (see the write order below), though not verifiably so: the store records nothing but the
  token for either displaced entry (`ProfileCredential` carries no `client_name` and no email; an orphan has
  no `config.json` entry at all, and a pin-only entry records no identity), so a login by a **different**
  identity over another identity's residue is equally reachable — and writes the new token over that entry. The
  retry **is** the recovery path, so the overwrite is allowed; silence is not — before writing, the CLI
  prints a **displaced-token notice**. This is its own message, not the post-grant orphan-token warning
  (Commands): that warning is parameterized on the created token's `client_name` and conditions its remedy
  on the just-authenticated identity, and neither is recoverable for the displaced entry. The notice
  therefore names only what the store knows — the displaced key — states that the token it held stays live
  Controller-side and can no longer be listed or revoked through this store, and gives the best-effort
  remedy: a displaced token from the Operator's own earlier interrupted login appears in
  `auth token list --profile <name>` after this login as an extra `cli-{host}-{date}-{6-hex}` row,
  distinguishable by its creation timestamp — not by a name the CLI can print; a displaced token belonging
  to a different identity is invisible to that listing and only that identity can revoke it (the token
  endpoints are per-user, see Commands). A `default_profile`
  naming a profile that does not exist (reachable only by hand-editing the file, given the locked precondition
  re-validation above) resolves as `NotLoggedIn` naming the missing profile — never a panic, never a silent
  fallback to another profile.
- Write order is directional — the credentials entry is always the one allowed to be the extra. Creation and
  refresh write `credentials.json` first, then `config.json`; deletion (`auth remove`) removes the `config.json`
  entry first, then the credentials entry. A crash between the two therefore never leaves a token-less profile
  (one that lists normally but fails every command with `NotLoggedIn`): for creation and deletion the residue is
  an orphan credential (kept and surfaced, per the rule above); for refresh both keys already exist, so the
  residue is a stale config entry next to a fresh token — a stale `default_profile`, and on a rotating
  `--tofu` re-login also a stale pin (the refreshed profile's new `ca_pem` rides the same config write, see
  the all-clients CA bullet in Login flow), so every later command against that server fails TLS until the
  login is retried; the retried `--tofu` login is the recovery path and completes both writes. The pin-only
  upgrade follows the creation
  order (credentials first, then the config entry gains the email) and has a third residue shape: a stray
  credentials entry under a key whose config entry is still `email: None` — not an orphan (a matching profile
  exists) and not a token-less profile; it renders `(pin only, stray credential)` per the cross-file rule
  above, and the retried upgrade login is its recovery path (displaced-token notice, then overwrite).
  `auth remove`'s trust-preserving
  degradation (see Commands) follows the deletion order: the `config.json` rewrite (survivor renamed) lands
  first, then the credentials deletion, so its crash residue is likewise a surfaced orphan credential under
  the old key. A pin-only entry is the deliberate exception
  to "never a token-less profile": it is a config-only entry by design, created whole in one single-file write
  (no credentials write, so no crash window), and lists as `(pin only)`.
- Reads are torn-observation-safe. The directional write order above covers durable state only: an unlocked
  reader loading the two files while a creation or deletion is mid-write could observe a new `config.json` next
  to an old `credentials.json` — a token-less profile and a spurious `NotLoggedIn` — and no single unlocked read
  order closes both windows, because the creation and deletion write orders are opposite (config-first reading
  closes the creation window, credentials-first the deletion window). So the store splits its read into two
  named layers: an **unlocked read primitive** (indicative: `read_store_unlocked()`) that performs the two-file
  read *and* the fail-closed pre-pass above, and a **load helper** that wraps that primitive in a **shared**
  lock on `.profiles.lock` (`File::lock_shared`, part of the same std `file_lock` stabilization): readers do
  not block each other, exclusive writers serialize against them, and a load observes only pre- or post-write
  states. The split is load-bearing, not stylistic: the locked write's re-read calls the unlocked primitive
  under its already-held exclusive lock — never the shared-locking load helper, which would deadlock, because
  `File::lock` blocks between two descriptors in one process in **both** directions (EX→SH exactly as EX→EX,
  probed, see Validation item 20) — so the write path keeps the full fail-closed pre-pass without a second
  acquisition. Restating constraint (3) to cover both lock kinds: within one invocation no store lock is ever
  acquired while another is held, in either direction. The shared lock obeys constraint (1) — held only around
  local file I/O — and is always released before any exclusive acquisition. Universal locked loads change the
  read path's filesystem footprint, and deliberately — but the read preamble is lighter than the write's,
  because the write helper's unconditional `create_secure_dir` route is a trap on the read path:
  `create_secure_dir` always re-chmods the leaf even when the directory pre-exists (`lib.rs:296-297`), so
  routing reads through it would re-chmod the config and state dirs on every invocation *and* hard-fail in
  exactly the read-only HOME the degradation below exists for — the chmod's error (`EROFS` on a read-only
  mount, `EPERM` on a foreign-owned directory) lands **before** the
  lock file is ever touched (probed, see Validation item 22), making a cannot-create-the-lock-file trigger
  unreachable there. So the read preamble ensures each directory only when it is **absent** (an existence
  check first; `create_secure_dir` runs only on the missing case, and a read never re-chmods a pre-existing
  directory), then opens `.profiles.lock` with create. Today a read of a missing store file creates nothing
  (`config.rs:31-33`); under this spec every invocation that loads the store — including a fully
  overridden `--server` + `--token` one, which still performs the case-2 pin lookup — runs that preamble.
  **Any** failure in it — directory creation or the lock-file open, the `EROFS`/`EPERM` of a **read-only**
  HOME (as in some minimal CI containers) or a foreign-owned one; an *absent* HOME is a different failure
  and fails today and under this spec alike, upstream of any store read: directory resolution itself errors
  before the overrides are even consulted (`NoProjectDirs`, `crates/shared/directories/src/lib.rs:109-110`),
  so the degradation never sees it — degrades the load to the unlocked two-file read instead of failing. A
  raw-token CI invocation in a read-only HOME works today and must keep working (case 2's today-parity),
  and a store where this process cannot complete the preamble cannot host a concurrent locked writer from
  this process either — every write requires that same lock file — so the torn window the shared lock
  closes cannot occur there. A failed **bounded shared acquisition** is not a degradation trigger: there
  the lock file exists and a wedged exclusive holder may be mid-write, so the load fails with the typed
  lock-acquisition error rather than risk the very torn observation the lock exists to prevent. That reasoning covers the single-actor store this
  spec targets (one Operator's HOME-scoped directories); an asymmetric setup where some other principal can
  create the lock file this process cannot is out of scope, and the degraded read there is still no worse
  than today's always-unlocked read. The existing `resolve_server_and_token_uses_overrides`
  test (`client.rs:112-118`) runs without `with_empty_home` deliberately — but not because the call is
  store-free: today's resolver loads both store files unconditionally before the overrides win on value
  precedence (`client.rs:15-16`), so the test reads the developer's real files and passes only because the
  override values mask whatever it finds; under this spec it runs behind the store seam like every other
  store-touching test (see Tests).

### Profile naming

- Server URLs normalize at capture, and the gate is structural: **every** value that can become
  `ProfileConfig.server` — flag, env var, prompt answer, or an accepted zeroconf discovery result — passes
  it before storage or any comparison, whatever its origin. `Url::parse` the input, then require an
  `http`/`https` scheme, a present host (`Url::host_str()`), empty userinfo, and no query or fragment (a
  Controller base URL carries neither, and the CA fetch builds its path by string-appending onto the base —
  `format!("{}/api/v1/pki/ca.crt", …)`, `auth.rs:90` — so `https://host/?q=1` would yield garbage request
  paths), and store the canonical serialization with any trailing
  slash trimmed as `ProfileConfig.server`. `Url::parse` alone is not the gate: `localhost:8443` — the likeliest
  typo for a self-hosted Controller — parses **successfully** as scheme `localhost` with no host (probed, see
  Validation item 20), which would leave the `<host>` naming half below with nothing to render; and a URL
  carrying userinfo (`https://user:pw@host/`) parses cleanly but would store credential material in
  `ProfileConfig.server` and print it through `auth list`, against the no-secrets rule — rejected with a reason
  naming the userinfo. The userinfo rejection is the one check that refuses an input today's CLI accepts *and*
  honors (today `--server` is stored and sent unvalidated, and `reqwest` turns URL userinfo into HTTP Basic
  auth — so a setup fronting the Controller with a Basic-auth reverse proxy and embedding those credentials in
  the server URL worked and now hard-fails); the `cli-usage.md` deliverable flags this as a breaking change
  with the move-credentials-out-of-the-URL remedy. Discovery is the one capture source no operator types, and it
  must pass the same gate: `parse_txt` adopts a reverse-proxy-advertised TXT `url` property **verbatim, with no
  validation**, and otherwise synthesizes `https://{ip}:{port}` with the port always explicit
  (`crates/shared/zeroconf/src/lib.rs:85-94`), and today's `login()` takes `controller.url` as-is
  (`auth.rs:506-511`). Un-gated, that breaks twice. First, normalization: a Controller advertised on port 443
  would store `https://host:443` while every later capture of the same server normalizes to `https://host`
  (the `url` crate's canonical serialization drops scheme-default ports — probed, see Validation item 22) —
  missing the refresh-in-place predicate (a duplicate profile for one identity), missing the server-scoped
  pin lookups, and false-firing the pre-flight `--server` mismatch check against the very profile discovery
  created. Second, trust: any LAN mDNS responder controls the TXT string entirely, so the userinfo rejection
  must cover the one source an attacker can influence without touching the operator's shell. A discovered URL
  failing the gate fails the login naming discovery as the source, like any other capture point. An input
  failing any of these checks fails the command with its own typed
  variant (indicative: `InvalidServerUrl`) naming the source (flag, env var, prompt answer, or discovery) and the concrete
  reason — reachable on the very first login, so never the stringly catch-all the error-enum rule bans. The
  host requirement makes the `<host>` half of name derivation total; the email half's totality is argued below. Every
  server comparison in this spec (identity match, refresh-in-place,
  CA-pin lookup) runs on that normalized form — never on the raw input string. Emails normalize via
  `MaskedEmail::canonical_form` (`crates/shared/types/src/masked_email.rs:66`, lowercasing) for identity matching
  and name derivation, so stored-case drift on the Controller cannot fork a second profile for the same user.
- Auto-derived default name: `<email>@<host>`. `host` is the normalized server URL host; append `:<port>` when the
  URL carries an explicit non-default port (`Url::port()` already omits scheme defaults). Example:
  `andrey@286.su@uptrakit.example`. IPv6 literals render bracketed (`user@example.com@[::1]:8443`) and IDN hosts
  render as punycode — both valid `ProfileName`s; the docs note the rendering. Derivation is total —
  **sanitizing, not just truncating**: `MaskedEmail::from_str` (the only validation the Controller and OIDC
  provisioning apply, `masked_email.rs:88-116`) admits whitespace and control characters inside the local part
  (`a b@x.com` parses, is stored verbatim, and comes back raw from `/auth/me`), and `ProfileName` forbids them.
  Derivation maps every character `ProfileName` disallows to `_` before the length rule; a derived name longer
  than 128 chars truncates at a codepoint boundary to leave room for a short stable hash suffix and appends it
  (hashing the full untruncated name, so the suffix is stable per identity), and
  the suffixed result itself obeys the 128-char rule. Restated: **every**
  email `/auth/me` can return yields a valid `ProfileName`, so name derivation can never fail after the token
  grant (a post-grant derivation failure would be exactly the orphan-token class the warning bullet exists for).
  Sanitization can map two distinct identities to the same derived name (`a b@x.com` and `a_b@x.com` on one
  host); the existing name-collision rule already covers this — the second login hits the hard error and picks
  an explicit `--profile` name. The same occupied-name outcome covers a derived name landing on a
  **pin-only entry for a different server** (reachable because the over-length truncation can strip the
  `@`, or via a hand-edited pin-only key): the login hits the same post-grant hard error naming the
  occupying entry and its server, with the explicit-`--profile` remedy and the orphan-token warning — never
  a silent overwrite of another server's pin. This is a name-occupancy check, not identity matching, so it
  does not contradict "a pin-only entry is never an identity collision" (below). A **same-server** pin-only
  occupant is not this case: the absorption rule (Commands) folds it into the created profile — the pin is
  inherited and the entry deleted in the same write, an in-place upgrade when the keys coincide.
- The current `login()` never learns the email (the device-flow token response carries none), so login gains one
  step: after the token grant, call `GET /auth/me` (`uptrakit-openapi-client`: `client.me()` — a method on
  `UptrakitClient` itself, `openapi-client/src/auth.rs:62`; an `auth()` accessor exists only on the mock — →
  `UserResponse.email`,
  the full address) to obtain the email for naming and identity. If that call fails, the login fails and nothing is
  persisted — no profile, no token (fail closed). The `/auth/me` client is constructed inline from the granted
  token plus the in-memory CA pin (`UptrakitClient::new(&server, Some(&token), insecure, in_memory_pin, None)`),
  never via `authenticated_client` or the resolver — at this point no profile exists and nothing is on disk.
- Any abort after a successful token grant orphans a live, non-expiring `api_tokens` row Controller-side (the
  device grant mints the token inside the poll transaction; the CLI cannot revoke it, see Deferred). This
  covers not only a failed `/auth/me` but every post-grant failure this spec introduces or keeps: the
  derived-name identity collision, the occupied-name error on a different-server pin-only entry (a
  name-occupancy abort, distinct from identity collision — see the derived-name bullet above), an explicit
  `--profile` targeting a different identity, the trust-state
  precondition mismatch (a concurrent CA rotation between candidate collection and the write, see Storage),
  and a store write failure (disk full, read-only state dir, lock acquisition error) — the naming/identity
  step now runs after the grant, so the collision errors are new post-grant abort paths. Two mitigations, applied uniformly: the
  device-flow `client_name` gains a per-invocation suffix (`cli-{host}-{date}-{6-hex}`) so orphans are
  distinguishable in `auth token list`, and every post-grant abort path prints a warning that names the created
  token's `client_name` and a remedy conditioned on store state at failure time. The condition is keyed on
  **identity, not just server**: the Controller's token endpoints are per-user — `list_api_tokens` lists only
  the calling user's tokens and `revoke_api_token` revokes only a row keyed on the caller's user id, with no
  admin bypass (`api_tokens.rs:149`, `:207`; a foreign token id 404s) — so a surviving same-server profile
  for a **different** identity can neither see nor revoke the orphan. When a full profile matching both the
  normalized server **and the just-authenticated identity** (the normalized email this run's `/auth/me`
  returned — known at every post-grant abort except the failed-`/auth/me` abort itself, since the
  naming/identity checks, the trust-state precondition, and the store write all run after it) still
  resolves — which the same-identity refresh aborts (trust-state mismatch, store write failure on a refresh)
  and the identity-already-stored-under-a-different-name collision leave standing — the remedy is immediate:
  "run `auth token list --profile <name>`, find the entry named
  `<client_name>`, and `auth token revoke <id> --profile <name>`" (the token subcommands sit behind the
  resolver, so `--profile` selects the named profile's stored token). Otherwise — no full profile for that
  server and identity (a first-login failure, the store write failed on a creation, a different-identity
  abort where only another identity's profile survives, or the failed `/auth/me` where the identity is
  unknown) — the warning falls back to the
  deferred wording "after your next successful login to this Controller, run `auth token list`, find the entry
  named `<client_name>`, and `auth token revoke <id>`"
  (`TokenCommands::Revoke` takes a UUID, `auth.rs:252-255`, and this spec does not change the token commands).
  Both forms are emitted with conflicting env-sourced globals accounted for — one rule, not per-variable
  carve-outs, and keyed on **effect**, not on rejections alone: the run knows each global's origin via
  `GlobalOrigins`, and any env-sourced global under which the emitted commands would either hit a rejection
  *or* resolve to a different Controller **or a different authenticated identity** than the one holding the
  orphan prepends the matching `unset <VAR>`
  line to the remedy — the identity axis exists because the token endpoints are per-user (above), so a
  wrong-identity resolution fails as silently as a wrong-Controller one. `UPTRAKIT_SERVER` trips the case-3
  rejection on the immediate `--profile` form *and*
  the case-4 rejection on the deferred bare invocations (whose stated trigger, a first-login failure, is
  exactly the situation an exported `UPTRAKIT_SERVER` most often produces); `UPTRAKIT_TOKEN` trips the
  case-1 token-plus-profile conflict on the immediate form (`auth login` itself ignores it — the device flow
  builds its own client — so the pairing is reachable), and on the deferred form's bare invocations no
  rejection fires — resolution case 2 adopts the raw env token (server from the default profile) and the
  commands authenticate as *that token's* owner, not necessarily the orphan's, the identity axis of the same
  silent retarget — so the deferred form prepends `unset UPTRAKIT_TOKEN` whenever the variable is set;
  and `UPTRAKIT_PROFILE` is the silent one — no
  rejection fires, but the deferred form's bare `auth token list`/`revoke` would resolve the env-named
  profile (resolution case 3 outranks the case-4 default) and target whatever Controller *that* profile
  points at, so the deferred form prepends `unset UPTRAKIT_PROFILE` whenever the variable is set. The
  immediate form needs no such prefix for it: its explicit `--profile <name>` flag outranks the env var in
  clap's precedence (probed, see Validation item 22). Flag-sourced values need no prefix; the remedy
  commands simply omit the flag.
  The deferred form is the fallback, not the rule: a blanket "wait for the next login" would tell an Operator
  whose every retry hits the same abort to wait forever while a working same-identity profile sits in the store.
  Either way only a login (or a stored profile) against the same Controller **as the same user** can reach the
  orphaned row — per-user token scoping again.
- Server seeding for `auth login` (today `resolve_server_source` seeds the prompt from the scalar `Config.server`,
  which this spec deletes): `--profile <name> auth login` seeds from that profile's server; an explicit
  `--profile` naming a profile that does **not** exist (the new-profile creation path) in a non-empty store
  **holding at least one full profile** seeds nothing — with no `--server` the login goes straight to the
  manual prompt, unseeded and without discovery, because seeding the prompt from the default profile's server
  would steer the Operator into logging into the same server and identity and hitting the post-grant
  name-collision error after the token is minted — the exact trap the flag-only rule below exists to avoid.
  That trap needs an existing identity to collide with, and pin-only entries carry none, so an **all-pin-only**
  store is exempt: there an explicit `--profile <name>` login seeds and discovers exactly as a bare login
  would (a sole pin-only entry seeds the prompt; several fall through to discovery) — the CI bootstrap
  `auth ca trust --server <url> --tofu=<fp>` followed by `--profile ci auth login` stays one seeded prompt,
  not a blind one; bare `auth login` seeds
  from the default profile's server; with no default set, a sole store entry seeds the prompt — the pin-only
  case is the expected one (the Operator
  just pinned that server via `auth ca trust`), and a sole full profile with no default (reachable only by
  hand-editing `default_profile` away) seeds the same way; with several entries and no default there is no
  unambiguous seed, so the login falls through to the discovery/prompt path like an empty store — whichever
  server the Operator then picks, its pin still applies via candidate collection. Zeroconf discovery therefore
  runs for an empty store or a store with no unambiguous seed (no default and more than one entry — several
  pin-only entries being the expected shape) — and
  never for a login that names or defaults to an existing profile, nor for a nonexistent explicit `--profile`
  in a non-empty store **holding at least one full profile** (above) — on an empty store an explicit
  `--profile <name>` login is a first login with nothing to collide with, and an all-pin-only store seeds and
  discovers as a bare login would (the exemption above). Re-login for
  an existing profile therefore never regresses into the interactive-discovery path.
- The CA-rotation gate is preserved. Today `establish_ca_trust` with `allow_rotation: false` hard-fails a login
  when the fetched CA differs from the stored pin (`crates/ui/cli/src/commands/auth.rs:132-147`). Under the profile
  model the login path collects candidate pins from every profile whose normalized server matches the login target
  and passes them to `establish_ca_trust`: a fingerprint mismatch against a matching profile's pin aborts the login
  exactly as today, and matching profiles that disagree among themselves on the pin abort with an error naming
  them and the remedy (`auth ca trust --server <url>` re-pins every matching profile at once, see Commands). A
  matching profile with no pin (`ca_pem` empty) contributes no candidate and is **not** a disagreement — only two
  present-but-different pins disagree; this rule applies wherever a candidate-pin **set** is collected — the
  login path, case 2's explicit-`--server` lookup, and the unpinned-profile fallback cases 2–4 share (where
  a matching-but-unpinned profile simply does not supply a pin). A **pinned** selected or default profile
  is the deliberate carve-out: it supplies its own pin directly, no candidate set is built, and a
  disagreeing sibling is not consulted — most-specific pin wins; the divergence stays visible in `ca
  status` and repairable by `ca trust`, per the exemption below. The CA management commands are exempt, or
  the named remedy would be unreachable: `auth ca
  trust` overwrites every matching pin (it *is* the remedy), `auth ca forget` clears them, and `auth ca status`
  reports the divergence instead of aborting. A `--tofu` login
  against an already-pinned server is a rotation, never a first contact.
- The candidate pin applies to **every** client the login path builds — device authorization, the token poll, and
  the `/auth/me` call — not only to `establish_ca_trust`. Today the login clients are built from the stored
  scalar pin unconditionally (`auth.rs:579-581` clones `config.ca_pem` with no `--tofu` involved), so a plain
  re-login against a private-CA Controller works; under the profile model a no-`--tofu` login resolves its pin
  from the matching profiles (same candidate collection) and uses it for all three clients. And the created or
  refreshed profile is written with the pin the run resolved — the `--tofu`-established pin on first contact or
  rotation, else the candidate pin from the matching profiles — so a new profile on an already-pinned Controller
  is **born pinned**: a plain `--profile bob auth login` against a server pinned by another profile stores `bob`
  with that pin, never with `ca_pem = None` (which, combined with every-login-sets-default, would make the very
  next command fall to system roots and fail TLS). When the run resolved no pin (no matching profile carries
  one), a refresh preserves whatever the profile already stores and a creation stores none. A plain re-login
  therefore can never overwrite a pinned profile with "no pin" and silently revert it to system roots.
- `uptrakit --profile <name> auth login` sets an explicit name. `auth login` consumes the global `--profile` flag as
  the create/refresh target; clap cannot redefine the same long flag on a subcommand, and the naming stays
  consistent. The create/refresh target comes from the **flag only**: an env-sourced `UPTRAKIT_PROFILE` is
  ignored by `auth login` (detected via clap's `ValueSource`, same post-parse mechanism as case 1). A persistent
  selection default makes no sense as a creation target — an Operator with `export UPTRAKIT_PROFILE=prod` in a
  shell rc who runs `auth login --server https://staging` would otherwise seed the prompt from `prod`, then hit
  the identity-collision hard error after the browser ceremony and after the token is minted, with no visible
  cause. `UPTRAKIT_PROFILE` keeps its selection role for every other command. The `directories.md` deliverable
  documents this login-only exception.
- Identity matching (the refresh predicate and both collision rules below) runs only over entries that carry an
  email; a pin-only entry (`email: None`, see Commands) is never a refresh target and never an identity
  collision.
- A login with the same normalized `(server, email)` as an existing profile refreshes that profile in place
  (token; `ca_pem` per the pin-the-run-resolved rule in the all-clients CA bullet above) and keeps its name. An
  **explicit**
  `--profile <new-name>` naming a profile that does not exist, for an identity that already exists under a
  different name, is a hard error naming that existing profile (with the `auth remove`/re-login remedy): silently
  ignoring the explicit flag would surprise, and creating a second profile for the same identity would make the
  refresh predicate non-deterministic. (Token accumulation is *not* the distinguishing cost: every login mints a
  new non-expiring `api_tokens` row and revokes nothing — the token is minted inside the poll transaction,
  `device_flow.rs:199-201` — so refresh-in-place also leaves the prior row live until `auth token revoke`.) One
  identity, one profile.
- A name collision with a different `(server, email)` identity fails with an error that asks for a different
  explicit `--profile` name (or `auth remove` first). No silent overwrite. The same rule covers an explicit
  `--profile <name>` that targets an existing profile holding a different identity: hard error with the same hints —
  an explicit name never evicts another identity's token (gated 2026-09-01, naming scheme: hard error on collision).
  One carve-out: an explicit `--profile` naming a pin-only entry for the **same** normalized server upgrades that
  entry in place (it gains the email and token and keeps the pin — there is no identity to evict). Naming a
  pin-only entry for a **different** server never reaches a post-grant collision: the server can only resolve
  from the flag, the env var, or the prompt (which the entry's own server seeds), and all three sources are
  covered by the pre-flight mismatch check in the next bullet, which aborts before any CA fetch or the device ceremony naming
  the concrete source — a post-grant collision branch for this case would be dead code, and its test
  unwritable.
- The `--server` mirror of the flag-only rule is pre-checked: when the login target names an **existing** entry
  (a refresh, or the pin-only same-server upgrade) and a resolved `--server` (flag or `UPTRAKIT_SERVER` env —
  `--server` is env-backed, `main.rs:38-40`) differs from that entry's normalized stored server, the login fails
  **before any CA fetch or the device ceremony**, naming the concrete source. The check runs on the resolved
  server whatever
  its source — flag, env var, or a different server typed at the seeded prompt — immediately after server
  resolution, ahead of `establish_ca_trust` and the discovery cross-check's own CA fetch (the same
  before-any-CA-fetch placement as the CA verbs' disagreeing-selectors check): a later slot would let the
  insecure bootstrap `fetch_ca` (`tls_danger_accept_invalid_certs(true)`, `auth.rs:77-89`) contact the wrong
  target, make the Operator confirm a fingerprint the write-on-success rule then discards, and — under
  `--tofu` against the mismatching target — surface the rotation gate's CA-mismatch error in place of the
  real selector conflict. The guarantee is identical for a prompt-typed mismatch (the refresh predicate
  cannot match and the
  same-server upgrade carve-out cannot apply), so it gets the same early abort instead of minting the orphan.
The post-grant path is already a guaranteed hard
  error there — a different server can never satisfy the refresh predicate or the same-server upgrade carve-out —
  and `resolve_server_source` gives any override precedence over the stored seed (`discovery.rs:37-38`), so an
  exported `UPTRAKIT_SERVER` would otherwise silently redirect the ceremony and mint an orphan token. Failing
  early costs nothing (the outcome is already determined) and saves the browser round-trip plus the orphan. An
  explicit `--server` equal to the entry's normalized server is allowed (it is redundant, not conflicting).
- Every successful login sets `default_profile` to the created or refreshed profile.

### Per-invocation resolution

New global flag `--profile <name>` with env fallback `UPTRAKIT_PROFILE` (same clap `global = true, env = ...`
pattern as the existing `--server`/`--token` globals in `crates/ui/cli/src/main.rs`). `--token`/`UPTRAKIT_TOKEN`
stays raw-token-only. Resolution order in `resolve_server_and_token` (`crates/ui/cli/src/client.rs`), which now also
returns the profile's `ca_pem`:

1. `--token` and `--profile` both resolved (flag or env) → error naming each concrete source (`--token` flag vs
   `UPTRAKIT_TOKEN` env var; `--profile` flag vs `UPTRAKIT_PROFILE` env var) and the remedy (drop one, or `unset`
   the env var) — an Operator with `UPTRAKIT_TOKEN` exported in a shell rc must see which invisible source fired. A
   post-parse check enforces this, not clap `conflicts_with`, so env-sourced values are covered without relying on
   clap conflict semantics.
2. `--token` (raw) → use it; server from `--server`, else from the default profile (a hand-edited default
   naming a pin-only entry is not borrowed from — the invocation fails as `NotLoggedIn` naming that entry,
   per the pin-only rule in Storage); neither available →
   `NotLoggedIn` error with a login hint (today's behavior for an unresolvable server). `ca_pem` follows the
   server: borrowed from the default profile → that profile's pin applies, and when the default profile carries
   no pin the resolver falls back to the same server-scoped lookup as the explicit branch (cases 2–4 share the
   unpinned-profile fallback — all same-server profiles are one trust domain, so a raw-token invocation
   borrowing an unpinned default still connects to a Controller a sibling profile pinned); explicit `--server` →
   look the pin up
   by normalized server across the whole profile store (a pin is public trust material, not a token, so this
   lookup is not a leak vector), falling back to system roots only when no profile matches. Today-parity: the
   current code loads `config.ca_pem` unconditionally (`client.rs:44-45`), so a CI invocation with a raw token
   against a private-CA Controller (`UPTRAKIT_SERVER` + `UPTRAKIT_TOKEN`) works today and must keep working —
   system-roots-only here would leave `--insecure` as the only escape. The parity holds for a store that
   carries the server's pin; it is interrupted **once** by the no-migration upgrade (owner decision, see
   Non-goals): the legacy scalar `ca_pem` loads as an empty profile set, so the first post-upgrade raw-token
   run against a private-CA Controller fails TLS until trust is re-established — `auth ca trust --server
   <url> --tofu=<fp>` recreates the pin as a pin-only entry on a tokenless CI host, `auth login --tofu` does
   it interactively (a bare re-login also fails TLS first — it has no pin to send). The `tofu-tls.md`
   deliverable documents this upgrade step. Profiles that match the server but
   disagree on the pin abort with an error naming them (same rule as the login-path candidate-pin collection). A
   raw token is caller-supplied, so no stored token can leak.
3. `--profile` → the named profile supplies server, token, and `ca_pem`; when that profile carries no pin, the
   resolver falls back to the case-2 server-scoped lookup with its full semantics — including the
   disagreeing-pins abort — before system roots. All same-server profiles are one
   trust domain, so a profile left unpinned (created before another profile pinned the server) still connects.
   Unknown name → error listing the stored
   profile names; never a silent fallback. `--server` alongside → error: a profile binds its token to its server,
   and sending it elsewhere is a token leak (owner decision, fail closed).
4. Neither → the default profile, with the same unpinned-profile `ca_pem` fallback as case 3. `--server`
   alongside → same rejection as case 3 (same leak vector via the
   implicit default). No default profile → `NotLoggedIn` error with a login hint.

In cases 3 and 4, "`--server`" means the value clap resolves from the flag OR the `UPTRAKIT_SERVER` env var —
the documented equivalent (`docs/end-user/cli-usage.md`); an exported env var is the same leak vector as the
flag. As in case 1, the error names the concrete source (`--server` flag vs `UPTRAKIT_SERVER` env var) and the
remedy (drop the flag, `unset` the env var, or use a raw `--token`). An Operator with `UPTRAKIT_SERVER`
exported in a shell rc therefore hits this rejection on every stored-profile invocation after first login —
deliberate fail-closed behavior; the `directories.md` deliverable documents the migration (unset the var, or
keep it for raw-token/login-only use).

Threading: `CliContext` (`crates/ui/cli/src/commands/mod.rs`) gains a `profile: Option<String>` field populated
in `main.rs` alongside the existing globals. The clap arg stays `Option<String>` like the existing
`--server`/`--token` globals — **never** `Option<ProfileName>` via a clap value parser: clap validates an
env-sourced value at parse time even when an explicit `--profile` flag is supplied (probed, see Validation
item 26), so a typed value parser would fail every invocation with a malformed exported `UPTRAKIT_PROFILE` —
including the commands whose rules ignore the env-sourced value (the login target, the Server-wins carve-out)
and the purely local commands that never consult the selection — with an error naming `--profile <PROFILE>`
instead of the invisible env source. Instead, `ProfileName::from_str` runs at the consumption sites (a single
shared helper used by the resolver, `login()`, and the CA-verb selector): a malformed value is parsed only
where the value would be honored, and its typed error names the concrete source (`--profile` flag vs
`UPTRAKIT_PROFILE` env var); where the env-sourced value is ignored — the login target, and the Server-wins
CA-verb case under an explicit `--server` flag — a malformed env value is ignored exactly like an unknown
one (same notice on the CA-verb path). Source provenance is part of the contract: four rules need to know
where a value came from, not just what it is (case 1's `--token`-vs-env naming, cases 3/4's `--server`-vs-env
naming, the login-target flag-only rule, and the CA-verb env-profile precedence rule — Server-wins,
see Commands), and `Cli::parse()` (`main.rs:295`) discards the `ArgMatches` that
carries `ValueSource`. So `main.rs` switches to `Cli::command().get_matches()` + `Cli::from_arg_matches`, and
`CliContext` carries a small typed origin next to each of `server`, `token`, and `profile` (an
`ArgOrigin { Flag, Env, Absent }` enum) that each rule's enforcement site consumes to name concrete sources
in its errors — the resolver for cases 1 and 3/4, `login()` for the login-target rule, and the CA-verb
selector for the Server-wins rule. This is a `main.rs` behavior change and counts among the non-mechanical sites below. The selection then
reaches the resolver the same way every existing
cross-cutting global (`insecure`, `request_timeout`) does — but the pass-through is a small bundle, not a bare
name, because each subcommand flattens `CliContext` into its `Params` struct and `authenticated_client` sees
only the flattened values (`ExecuteParams` copies scalars, `commands/api.rs:9-18`; origins cannot be re-derived
inside the resolver, since flag and env may carry the same value): each per-subcommand `Params` struct and
`authenticated_client()` (`crates/ui/cli/src/client.rs`) gain the `profile` selection **plus** the three
`ArgOrigin` values (as one copied `GlobalOrigins { server, token, profile }` struct, or equivalent), and
`resolve_server_and_token` takes that bundle. This is wide but mechanical churn (134
`authenticated_client` call sites across 29 files) with a second mechanical axis: both resolver entry points —
`resolve_server_and_token` and `authenticated_client`, sync `pub fn` today (`client.rs:11`, `:38`) — become
`async fn` with the store load (the load helper is async: async `uptrakit-directories` file I/O plus the
`tokio::time`-bounded lock acquisition, see Storage), so every call site also gains an `.await`; still no
per-module logic change,
since every `authenticated_client` call site already sits inside an `async fn` body. Resolution itself
stays centralized in `resolve_server_and_token`; `authenticated_client`'s CA pin and its CA-pinned
connection-failure hint switch from the scalar `Config.ca_pem` to the `ca_pem` the resolver returns.

Non-mechanical sites — the ~10 call sites that carry actual behavior change, all in `auth.rs`, `main.rs`, and
`client.rs`:

- Four direct `UptrakitClient::new` sites in `commands/auth.rs` (`status`, `token create/list/revoke`) do their own
  `load_config()` + `config.ca_pem` today; they refactor onto the resolver so profile selection and the per-profile
  pin apply.
- `ca trust`/`ca status`/`ca forget` gain server-scoped selection, and `ca trust` gains pin-only-entry creation
  on the no-match `--tofu` path (see Commands); all three also go async with the store load — `ca_status()` is
  a sync `pub fn` today (`auth.rs:894-904`) and its no-target branch now reads every profile's pin state
  through the async load. All three also gain selector inputs they never had — today `ca_status()` and
  `ca_forget()` are dispatched with no `CliContext` arguments (`auth.rs:316-322`) — including the
  `ValueSource`-dependent Server-wins branch: an env-sourced `UPTRAKIT_PROFILE` naming an unknown (or
  malformed, see Threading) profile is ignored with a notice under an explicit `--server` flag (see Commands).
  `ca_status()` additionally gains the `--output` contract (see Commands) — today it ignores `ctx.format`
  entirely and the dispatch passes it none.
- `main.rs` switches from `Cli::parse()` to `Cli::command().get_matches()` + `Cli::from_arg_matches`, threading
  `ArgOrigin` provenance for `server`/`token`/`profile` into `CliContext` (see Threading).
- `login()` + `discovery::resolve_server_source` re-seed from profiles (see Profile naming section).
- `Commands::Api` builds `ExecuteParams` inline in `main.rs` and gains the same pass-through bundle.
- `client.rs` unit tests and `tests.rs` adapt to the profile store —
  `resolve_server_and_token_uses_overrides` is a plain `#[test]` today (`client.rs:112-118`) and becomes a
  tokio test when it moves behind the store seam and the now-async resolver.

Each rejection path gets a dedicated typed variant on the CLI error enum (indicative: `UnknownProfile`,
`TokenProfileConflict`, `ProfileServerConflict`, alongside the existing `NotLoggedIn`), never a stringly catch-all;
messages name the offending sources and never print token material.

Token-free commands (`auth login` and the CA subcommands `auth ca trust`/`ca forget`/`ca status`) keep accepting
`--server` and are exempt from the case-3/4 `--server` rejection: they send no stored token anywhere, so the leak
vector the rejection closes does not exist for them. The exemption boundary is structural, not a list to
maintain: the rejection lives inside `resolve_server_and_token` and therefore applies to exactly the commands
that resolve a stored token. The purely local commands (`auth switch`, `auth list`, `auth remove`) never call
the resolver, so a `--server` (flag or env) alongside them is ignored, not rejected; `auth status` **does**
resolve a stored token (it calls `/auth/me`, like today's `status()` via `client.me()`) and hits the rejection
like any other token-bearing command.

### Commands

- `auth switch <profile>` — repoints `default_profile`. Unknown name → error listing stored names. A name
  held only by a credentials-side orphan is not a switch target either — config is authoritative for switch,
  and a dangling `default_profile` must stay unmintable — but because `auth list` renders that key, the
  unknown-name error for it additionally names the orphaned-credential state and its remedies (`auth remove
  <key>`, or a fresh login that claims the key) instead of claiming the name does not exist. A pin-only
  entry (`email: None`, see below) is rejected as a switch target with an error naming it `(pin only)` and the
  login remedy — the default must always name a full profile, or every later command would resolve case 4 to
  `NotLoggedIn`. (Seeding a bare login from a pin-only entry is not the harm — the seeding rules in Login
  flow make that the expected bootstrap; the dead default is.) The
  positional takes a clap id **distinct from the global `--profile`'s** (`#[arg(id = "profile_name",
  value_name = "PROFILE")]` on a `name: ProfileName` field), and so does `auth remove`'s: a positional that
  shares the global's id aliases the global's value and `ValueSource` in the top-level matches — a
  pre-subcommand `--profile <x>` is silently discarded and a post-subcommand one is a parse error (probed, see
  Validation item 7).
- `auth list` — name, server, email, default marker. Honors `--output`; the structured formats (`json`/`yaml`)
  carry the row state as a field (indicative: `ok` / `no_token` / `pin_only` / `pin_only_stray_credential` /
  `orphaned_credential`) **and a
  separate boolean `default` field** instead of the human-output markers — the state values do not encode
  default-ness, and structured output is the only machine-readable route to "which profile is the default";
  an orphaned-credential row carries name, state, and `default: false` only — `credentials.json`
  stores nothing else to populate `server`/`email` from. Never prints token material.
- `auth remove <profile>` — deletes the profile from both files; a name that exists only in `credentials.json`
  (orphaned credential) is also accepted and deletes that entry. Local-only: the device flow returns no token id and
  `GET /auth/me` exposes none, so the CLI cannot revoke Controller-side (deferred, see below). Removing the current
  default errors with a hint to `auth switch` first, except when it is the only **full** profile — pin-only
  entries do not count toward that exception (`auth switch` rejects them, so the hint would point at a dead end);
  the profile is then removed and `default_profile` is cleared even when pin-only entries remain.
  One trust-preserving exception to plain deletion: when the removed **full** profile carries a pin and is the
  **last** entry (full or pin-only) for its normalized server, the same locked write degrades it to a pin-only entry
  instead of dropping the pin — the identity goes (email and credential deleted; `default_profile` clears
  only when the sole-full-profile rule above applies — removing a non-default pinned last-of-server profile
  leaves the default untouched), the server and pin stay; the survivor is **always renamed** by the pin-only naming rule (the host
  form, server-hash-suffixed when that name is held by another entry **or equals the removed profile's own
  name**, see the pin-only bullet) — never kept under its old name. Keeping the old name would no longer
  *hide* the token — under the stray-credential surfacing rule (Storage) a same-key survivor's crash residue
  lists as `(pin only, stray credential)` — but it would entangle two records that must stay independently
  removable: the crash residue under the old key is the **removed identity's** live token sitting under the
  **surviving trust entry's** key, so its natural cleanup (`auth remove <old-name>`) would delete the pin
  the trust-preserving exception exists to keep, and the row would claim an upgrade-crash lineage — with a
  documented retry-the-login recovery — that was never in flight here. The rename keeps the two records
  separate: the crash residue stays a plain *surfaced* orphan credential under the old key (`auth list`
  shows `(orphaned credential)`, removable on its own), and the renamed survivor carries the pin alone —
  either can be cleaned up without destroying the other. The equal-name case is reachable
  with no hand-editing — the pin-only-upgrade lineage: a no-match `ca trust --tofu` names its entry the host
  form, a same-server `--profile <host-form>` login upgrades it in place keeping that name (the upgrade
  carve-out), and the later `auth remove` of that pinned last-of-server profile derives the very name it
  already holds — so the suffix must fire there or the survivor would keep the old key after all. The command prints a notice
  naming the surviving entry and the `auth ca forget` remedy.
  Deleting the pin outright would break the case-2 raw-token CI path the pin-only machinery exists to keep
  pinned: removing `alice@S`, the sole profile for a private-CA Controller, would silently drop
  `UPTRAKIT_SERVER` + `UPTRAKIT_TOKEN` invocations to system roots and force a re-run of the MITM-exposed TOFU
  ceremony. The pin is server trust material, not identity; `auth ca forget` stays the one deliberate way to
  drop it. When the removed profile is unpinned, or other entries for its server remain (they carry the trust
  domain), the removal is a plain delete — and removing a pin-only entry is always a plain delete (degrading it
  would be a no-op): that is the explicit removal of exactly the trust record, equivalent to `auth ca forget`
  for its server.
- `auth status` — reports the selected profile (default or `--profile`) and its identity. Its reported
  `ca_fingerprint` is computed from the same effective pin the resolver hands the request client for this
  invocation — the selected profile's own pin, or the unpinned-profile server-scoped fallback (today it
  derives from the scalar `config.ca_pem` beside a second independent read for the client,
  `auth.rs:742-753`) — so status always reports the trust its own `/auth/me` call actually used, never a
  pin the connection did not apply.
- `auth ca trust` / `auth ca forget` / `auth ca status` — CA-pin operations are **server-scoped**, because the
  candidate-pin rules treat all same-server profiles as one trust domain (disagreeing pins abort): `auth ca trust`
  and `auth ca forget` apply to **every** profile whose normalized server matches the operation target, so N
  profiles on one Controller rotate (or forget) together in one command and CLI operations can never manufacture
  the disagreeing state — it stays reachable only by hand-editing the file (two lock-time rules close the race
  routes: the login write's trust-state precondition, see Storage, aborts a login racing a concurrent rotation
  instead of writing its stale run-resolved pin over one profile; and the CA verbs' own locked re-branching
  below re-derives match/no-match under the write lock, so a `ca trust --tofu` racing a concurrent login
  rotates the new profile instead of writing a pin-only entry beside it). None of the three ever hits the
  disagreeing-pin abort (see the exemption in Profile naming): `ca trust` overwrites, `ca forget` clears, and
  `ca status` reports divergent pins per profile — the remedy stays reachable from the broken state. The target
  resolves from the selected
  profile's server (default or `--profile`), or from `--server <url>` matched against normalized
  `ProfileConfig.server` values (`--server` alone ignores the default profile — the default is only the
  fallback when no selector is given). For these verbs `--profile` is a server
  selector exactly like `--server`: naming a pin-only entry is valid and selects its server (`ca status
  --profile <host-form>` is the natural query right after a no-match `ca trust` created the entry) — the
  pin-only `NotLoggedIn` resolution rule applies only to token-bearing resolution, not here — and an unknown
  `--profile` name fails with the same unknown-name error listing the stored names as resolver case 3, never a
  silent fall-through to the no-target branch. The unknown-name check distinguishes the name's source (clap
  `ValueSource`, the same probed mechanism as the login-target rule): a nonexistent `--profile` **flag** fails
  with that error whether or not `--server` accompanies it — typed flags fail loud. An **env-sourced**
  `UPTRAKIT_PROFILE` naming an unknown profile is ignored when the command carries an explicit `--server`
  **flag** (gated 2026-09-03 → Server-wins): the verb proceeds on the `--server` target and prints a notice
  naming the ignored variable and its value. This keeps the documented CI bootstrap working — `export
  UPTRAKIT_PROFILE=ci` followed by `auth ca trust --server <url> --tofu=<fp>` must not fail before the `ci`
  profile exists. Without a `--server` flag — including when the server would come from `UPTRAKIT_SERVER` or
  the default profile — the unknown env-sourced name still fails with the unknown-name error: a flag outranks
  an env var, but two env-sourced values never silently resolve against each other. An env-sourced name that
  **does** match a stored profile keeps full selector force — the disagreeing-selectors check below applies
  unchanged. When **both** selectors are present and disagree — `--profile`
  (flag or `UPTRAKIT_PROFILE`) naming a profile whose normalized server differs from the normalized
  `--server` (flag or `UPTRAKIT_SERVER`) value — the command fails before any CA fetch or store write with an
  error naming both concrete sources and both servers, the same fail-closed shape as resolver case 1 and the
  login pre-flight mismatch: for `ca trust` and `ca forget` the two selectors define **different destructive
  targets**, and guessing (or letting one silently win) would rotate or clear the wrong Controller's trust
  domain — an exported `UPTRAKIT_PROFILE` under a `--server`-driven CI recipe is exactly the silent-retarget
  shape the orphan-remedy rule guards against. Agreeing selectors (both resolving to one normalized server)
  are redundant, not conflicting, and proceed. No matching profile: `ca trust` with
  `--tofu[=<fp>]` runs the first-contact ceremony (interactive fingerprint confirmation, or the non-interactive
  fingerprint match, exactly as today) and creates a **pin-only entry** (next bullet) — this preserves today's
  login-independent bootstrap (`ca_trust` works on an empty store when `--server` is supplied, `auth.rs:871-891`)
  and the documented non-interactive CI recipe (`tofu-tls.md:116-117`); without `--tofu` it errors — there is no
  pin to rotate — with a hint to pass `--tofu`; `ca forget` errors
  stating there is nothing to forget for that server; `ca status` is not an error — it reports that no profile
  matches and connections to that server use system roots. **No target at all** (no default, no `--profile`, no
  `--server`): `ca trust` and `ca forget` error asking for `--server` (today's `ca_trust` already errors this way
  when neither `--server` nor a stored server exists, `auth.rs:874-882`); `ca status` is again not an error — it
  reports the pin state of every profile in the store, and on an empty store reports that connections use system
  roots. That empty-store report is the true parity case: today's `ca_status` takes no server argument at all
  (the dispatch passes none, `auth.rs:316-322`) and succeeds on an empty store printing "system roots"
  (`auth.rs:894-904`). With a target, `auth ca status` reports the
  pin state of all matching profiles. Because `ca status` thereby becomes a multi-row listing, it honors
  `--output` like `auth list` (today's `ca_status()` prints bare `println!` lines and ignores the format
  entirely — the dispatch passes it nothing, `auth.rs:316-322`, `auth.rs:894-904` — this spec changes that):
  the structured formats (`json`/`yaml`) carry one row per reported profile with the profile name, the
  normalized server, and the pin state as fields (indicative: `pinned` plus the fingerprint, or
  `system_roots`); the no-match and empty-store reports are the human rendering of an empty row set —
  structured output emits the empty list, never prose. Stream discipline makes the notice and
  structured-output contracts compose: every notice and warning this spec defines (the Server-wins
  ignored-env notice, the displaced-token notice, the degradation notice, the orphan-token warning) prints
  to **stderr** — today's convention for CLI notices (`auth.rs:184` and the discovery prompts already use
  `eprintln!`) — and stdout carries only the command's own output, so `--output json`/`yaml` emits exactly
  the structured document even when a notice fires on the same invocation. These are local-only commands that send no token, so the case-3/4
  `--server` rejection does not apply here — `--server` is a selector, not a request target. The trust saves
  immediately, as today. The write applies **locked re-branching** (gated 2026-09-03 → Re-branch): the
  pre-lock load only stages the ceremony — target resolution, the disagreeing-selectors check, the CA fetch,
  and the fingerprint confirmation all run before the lock (the Storage constraints forbid network I/O and
  interaction under it) — and the match/no-match decision that governs the **write** is re-derived from the
  re-read state inside the exclusive lock, per the Storage re-read rule. Every write-reaching `ca trust` run
  carries an operator-confirmed fingerprint (`--tofu=<fp>`'s non-interactive match or the interactive
  ceremony — the no-`--tofu` no-match error fires pre-lock, before any ceremony), and that fingerprint is
  server-scoped trust material valid in either branch. Matching entries found on the re-read — full profiles
  or a pin-only entry — get their pins overwritten, even when the pre-lock state had no match: a full profile
  created by a concurrent login is rotated, not shadowed — no pin-only entry lands beside it, which is what
  keeps the pin-only invariant (Storage) race-proof. No matching entry on the re-read → the pin-only entry is
  created, even when the pre-lock match set was emptied by a concurrent `auth remove` — the confirmed pin is
  preserved rather than dropped (this makes the locked no-match branch reachable from a run started without
  `--tofu`, which is why the pin-only invariant names the locked branch, not the flag) — with its name
  derivation and suffix triggers evaluated against the re-read key sets. `ca forget` re-derives the same way:
  it clears the pins of every entry the re-read matches (deleting pin-only entries outright), and an empty
  re-derived match set fails with the same typed nothing-to-forget error as the pre-lock no-match branch —
  never a silent zero-key success. Either way a concurrent write landing between load and lock ends in the
  state a retry against the observed store would produce, and the CA verbs can neither race their way into
  disagreeing pins nor report success for a write that touched nothing.
- Pin-only entries — the no-match `ca trust --tofu` product (and `auth remove`'s trust-preserving degradation,
  above, which names its survivor by the same host-form-plus-suffix rule below). The entry holds the
  normalized server and the pin,
  `email: None`, and no credentials entry; on either creation path its auto-derived name is the host form
  `<host>[:<port>]` (the same
  host/port rendering and over-length truncation shape as derived profile names — though the suffix input
  differs, see the composition rule below; it does not collide with a derived `<email>@<host>` name **in
  practice, not by construction**: a host form contains no `@` and an untruncated derived name always does,
  but the over-length truncation can cut before the `@` and a hand-edited config key can be any valid
  `ProfileName` — a config-side holder of the host-form name, whatever its origin, is exactly what the
  first suffix trigger below covers, and the reverse direction — a login *deriving* a name a pin-only entry
  holds — is the occupied-name rule in Login flow). The hash suffix fires on either of two triggers.
  First, when the host-form name is already held by **another** existing
  config entry **or by any `credentials.json` key**: a config-side holder necessarily stores a **different**
  normalized server (on the `ca trust` path a same-server
  entry would have made this the match path, not no-match; on the degradation path the removed profile was the
  last entry for its server) — two Controllers can share one host at different subpaths, the
  CA fetch supports subpath bases (`auth.rs:90`); the credentials-side clause keeps an orphaned
  credential's record independent — without it a no-match `ca trust --tofu` would create its pin-only entry
  over the orphan's key, converting the orphan's own `(orphaned credential)` row into a
  `(pin only, stray credential)` row: still listed (the Storage surfacing rule), but entangled — the
  orphan's cleanup route would then delete the just-established pin with it, and the row would claim an
  upgrade-crash lineage the orphan never had. The suffix costs nothing and keeps the two records separately
  listed and separately removable. This is deliberately stricter than the login-side displacement rule
  (Storage): a displacing login is claiming the key as its own record and writes a **credential** for it, so
  the displaced credential is replaced by the thing the record exists to hold, with the displaced-token
  notice covering what is lost — regardless of whether the key was auto-derived or explicit, or whether the
  residue was its own (Storage states both a different identity's residue and an auto-derived creation key
  are reachable); a trust ceremony claims no credential at all — nothing it writes replaces the orphan's
  token — so it steps aside instead of displacing. Second, on the degradation path, when the derived host
  form **equals the removed profile's own name** (the pin-only-upgrade lineage, see the `auth remove` bullet):
  here no other config entry holds the name — the suffix disambiguates the survivor from the removed **key** itself,
  which the directional crash contract requires to stay a surfaced orphan-credential key; the suffixed name
  differs from the bare host form by construction, so the survivor key always differs from the removed key.
  (The credentials-side clause already forces this — the survivor is named while the removed key's credential
  entry is still present, since the config rewrite lands before the credentials deletion — so the second
  trigger is its degradation-path instance, kept named for the lineage's sake.)
  Either way the entry appends the short stable hash suffix to
  disambiguate: same suffix shape as the over-length truncation rule, but the hashed input here is the entry's
  **normalized server URL**, not the colliding name — hashing the (identical) host-form name would hand every
  same-host Controller the same suffix and dead-end at the third one, while hashing the server yields distinct
  suffixes for distinct servers in practice, so any number of same-host Controllers disambiguate. "In
  practice", not "by construction": a **short** hash is not injective, so the rule carries its own residual
  case — if the suffixed name still equals an existing key, config- or credentials-side alike (a
  truncated-digest collision between two same-host servers, or a suffixed name that happens to equal an
  orphaned credential's key), the suffix **widens** (more digest characters appended, up to the full digest)
  until the name is unique against both files' key sets; deterministic, terminating for any servers whose
  full digests differ, and never a
  silent overwrite of another entry's pin or an entanglement with a surfaced orphan's key (the same
  separate-records ground as the primary credentials-side trigger above). The credentials-side check
  adds one degenerate residual of its own: widths are finite (up to the full digest), so a hand-crafted
  credentials key set that occupies every widened form exhausts the rule — the command then fails with a
  typed pin-only naming-collision error (distinct from the login identity-collision hard error in Profile
  naming) naming the exhausted key and its remedy: every credentials-side blocker is itself a removable
  entry, so `auth remove <key>` (which accepts orphan keys) clears the collision and a retry proceeds. On
  the degradation path the error aborts the whole locked removal — nothing is deleted, the pinned profile
  stays intact — with the same remedy. Never overwrites; unreachable without deliberately crafting keys to
  the digest, but the rule fails closed rather than leaving the outcome undefined. On the `ca trust`
  path both the branch decision and these key-set evaluations read the re-read state
  under the write lock (the locked re-branching rule in Commands), so a concurrent
  write cannot invalidate the derivation between decision and write. The two
  suffix triggers compose as one rule, not two stacked suffixes: for a pin-only host-form name the suffix input
  is **always** the normalized server URL — the over-length case included: a host-form name over 128 chars
  that also collides gets one server-hashed suffix (never two stacked), and the truncation reserves room for
  the suffix **at whatever width the widening rule lands on** — if the suffix widens, the truncated base
  shortens by the same amount at a codepoint boundary, so the suffixed result always obeys the 128-char rule
  (the full digest is itself far shorter than 128 chars, so room always exists). Shortening the base cannot
  re-introduce the collision the widening resolved: the colliding names shorten identically and remain
  distinguished by the widened suffix. Server-hashing is
  just as stable per entry as name-hashing and strictly more distinguishing. A hard error on the
  **ordinary** collision would leave no remedy — pin-only entries have no naming channel to sidestep it, and
  a second Controller on the same host is reachable through normal use — which is why the rule widens
  instead of erroring; the exhaustion error above is not that case: it is reachable only through
  hand-crafted keys, and it names its own `auth remove` remedy. Invariant: a
  pin-only entry exists only while no full profile for its server does — it is created only on `ca trust`'s
  locked no-match write branch (no-match as re-derived under the write lock, see the locked re-branching
  rule in Commands — a concurrent login therefore flips the write to rotation instead of leaving a pin-only
  entry beside the new profile) or by `auth remove`'s degradation of a pinned last-of-server profile,
  and the next successful login to that server absorbs it: the created or refreshed profile inherits the
  pin (born-pinned rule; the entry contributes a candidate pin like any matching profile), and the same locked
  write deletes the pin-only entry. Until then it behaves as specified elsewhere: it feeds the case-2
  server-scoped pin lookup (which is what keeps the raw-token CI path pinned before any login), it is never a
  refresh target or identity collision (no email), it can never become the default (`auth switch` rejects a
  pin-only target, see above, and only a login otherwise sets `default_profile`), `auth list` renders it
  `(pin only)`, selecting it via `--profile` — or via a hand-edited `default_profile` pointing at it, the only
  way it can be the default — resolves as `NotLoggedIn` naming
  it in **every** resolution case that consults the default, case 2's server borrow included: a raw-token
  invocation whose server would come from a hand-edited pin-only default fails the same way rather than
  silently adopting that entry's server (the CI raw-token path is unaffected — it supplies
  `UPTRAKIT_SERVER` explicitly and never consults the default), `auth ca forget` deletes the entry outright
  (no pin-less husk), and `auth remove` accepts it.
- First-contact pinning is always operator-confirmed. Its **deliberate** entry points are three:
  `auth login --tofu`,
  `auth ca trust --server <url> --tofu[=<fp>]` (the pin-only path above — `auth login --tofu=<fp>` cannot
  replace it for CI, the device flow needs a browser), and a discovery-accepted `auth login` carrying no
  flag at all — accepting a zeroconf-discovered Controller synthesizes the interactive TOFU ceremony unless
  `--insecure` was given (the `effective_tofu` rule, `auth.rs:536-540`), so the LAN first-run bootstrap pins
  without `--tofu`; that flow is preserved unchanged under this spec, and its accepted pin follows the same
  login-success write as the flag-driven form. One race-reachable variant exists outside the flag:
  a no-`--tofu` `ca trust` rotation whose match set empties before the lock lands in the locked no-match
  branch (the re-branching rule in Commands) and persists as a pin-only entry the fingerprint its
  interactive rotation ceremony already confirmed — so every path that writes a pin, flag-bearing or not,
  runs a fingerprint confirmation first. Deliberate behavior change on the login path: today `establish_ca_trust`
  both mutates the scalar `Config.ca_pem` and persists it to disk (`save_config`) before the device flow runs, so a
  pin survives a failed or abandoned login. Under the profile model the login writes on success only — the
  profile key needs the email, which arrives only after the grant, and a pre-flow pin-only write would recreate
  the interrupted-login residue this spec deletes (see the `zeroconf-discovery.md` deliverable). So
  `establish_ca_trust`
  stops persisting itself: it returns the accepted pin, the login path holds it in memory through the device flow
  and `/auth/me`, and writes it into the created or refreshed profile only on login success; the `ca trust`
  callers persist the returned pin themselves, immediately. The "Controller CA trusted and stored" success
  message (printed today inside `establish_ca_trust`, `auth.rs:184`) moves with the write: the login path prints
  it only after the profile write succeeds, the `ca trust` path at its own immediate write — it never prints
  before a pin is actually on disk. A failed login leaves
  no pin behind; the Operator re-confirms the fingerprint on the next attempt. The rotation gate against existing
  matching-profile pins is preserved (see Profile naming section).

### Tests

Test isolation precondition — a store-path seam. Today `load_config`/`save_config` call `AppDirs::resolve("cli",
None, None)` internally (`config.rs:24-26`) with no override flag or env, and the existing test isolation is
HOME-only (`with_empty_home`, `client.rs:80-103`), which `ProjectDirs` bypasses on Linux when
`XDG_CONFIG_HOME`/`XDG_STATE_HOME` are exported. The tests below write and delete store files, so before they
land the store functions must take the location as a parameter (an `AppDirs` or equivalent handle threaded from
the caller) or the CLI must honor `UPTRAKIT_CONFIG_DIR`/`UPTRAKIT_STATE_DIR` like the other binaries
(`docs/development/directories.md`); either way, a test can never resolve the Operator's real directories. The
two independent `ENV_LOCK` statics (`client.rs:75` parking_lot, `commands/auth.rs:1359` tokio) guard the same
global env and must be unified into one, or replaced entirely by the seam.

Unit tests in `uptrakit-cli` cover success and failure paths: resolution precedence and both rejection rules
(asserting the error text names the concrete offending source — `--token` flag vs `UPTRAKIT_TOKEN`, `--server`
flag vs `UPTRAKIT_SERVER` — the consumer that justifies the threaded `ArgOrigin` bundle; the purely local
commands `auth switch`/`auth list`/`auth remove` ignore an accompanying `--server` while `auth status` hits the
rejection; `auth status` reports the selected profile and identity for both default and `--profile`
selection, and its reported `ca_fingerprint` equals the resolver's effective pin — the unpinned-selected-profile
case reports the server-scoped fallback pin, never none; `auth switch` naming a credentials-side orphan key
fails with the extended unknown-name error naming the orphaned-credential state, never repoints
`default_profile`; a login pre-flight `--server` mismatch aborts before any CA fetch — asserted against a
server handle that records no connection), name
derivation (default port, explicit port, `@` in email, IPv6 host, over-128-char truncation with hash suffix,
whitespace/control/format characters in the local part sanitized to `_` — a zero-width-space-bearing email
derives a typeable name — derivation is total over everything
`MaskedEmail::from_str` admits),
server/email normalization (trailing slash, case drift → same identity), collision and refresh-in-place (including
explicit `--profile` against a different identity → hard error; explicit new name for an identity already stored
under a different name → hard error naming that profile; the post-grant collision paths print the
orphan-token warning — the immediate `--profile` remedy form when a full profile matching both the server
**and the just-authenticated identity** survives, the
deferred wait-for-login form when none does — including when a same-server profile for a **different**
identity survives (the token endpoints are per-user) — and the `unset <VAR>` prefixes on either form when a
conflicting global came from the env — `UPTRAKIT_SERVER` on both forms, `UPTRAKIT_TOKEN` on both forms (the
case-1 conflict on the immediate, the case-2 identity retarget on the deferred),
`UPTRAKIT_PROFILE` on the deferred form (the silent-retarget case, no rejection fires) and never on
the immediate form (its explicit `--profile` flag outranks the env var); a failed `/auth/me` call fails the
login with nothing persisted — no profile, no token, no
default change — and prints the orphan-token warning), `ProfileName` `FromStr` (including rejection of
Unicode format characters — ZWSP, word joiner, BOM, bidi override — which `char::is_control()` does not
cover), switch/list/remove semantics
(including the last-full-profile case: removing it succeeds and clears the default even when pin-only entries
remain, and `auth switch` targeting a pin-only entry errors; removing a pinned last-of-server full profile
degrades it to a pin-only entry — pin preserved, survivor renamed to the host form (server-hash-suffixed on
collision **and** when the removed profile's name already equals the host form — the `ca trust` →
same-server-`--profile`-upgrade → `auth remove` lineage — asserting the survivor key always differs from the
removed key), notice printed, and `default_profile` untouched when the removed profile was not the default;
a simulated crash after the degradation's config write but before the credentials
deletion leaves a surfaced `(orphaned credential)` row under the **old** key — its own row, never a stray
credential entangled under the survivor's key; a credentials entry under a pin-only entry's key — the simulated upgrade-crash residue
(crash after the upgrade login's credentials write, before the config write) or its hand-edited equivalent —
still resolves as `NotLoggedIn` (the `email: None` predicate) and lists as `(pin only, stray credential)`,
never plain `(pin only)`, with structured state `pin_only_stray_credential`; retrying that upgrade login
prints the displaced-token notice naming the key and completes the upgrade; `auth remove` on the key deletes
both entries; a no-match `ca trust --tofu` whose host-form name equals an orphaned credential's key gets the
server-hash-suffixed name and the `(orphaned credential)` row stays listed — the credentials-side suffix
trigger — while an unpinned or not-last
removal is a plain delete and removing a pin-only entry deletes it; `auth list --output json` carries the
state field and the boolean `default` field — the default profile's row is machine-identifiable — with
an orphaned-credential row serializing name, state, and `default: false` only),
the CA-pin lifecycle (no-`--tofu` re-login resolves the pin from matching profiles for all login clients and
preserves the stored pin on refresh; a new profile created by a plain login against a pinned server is born
pinned; server-scoped `ca trust`/`ca forget` update every matching profile and, like `ca status`, succeed on
hand-edited divergent pins instead of aborting; the per-verb no-match outcomes — `ca trust --tofu[=<fp>]`
creates a pin-only entry, `ca trust` without `--tofu` errors with the `--tofu` hint, `ca forget` errors with
nothing-to-forget, `ca status` reports system roots;
an unpinned matching profile contributes no candidate and is not a disagreement; an unpinned selected profile
in cases 3/4 falls back to the server-scoped pin lookup; the success message prints only at the write site — a
login aborted after `establish_ca_trust` prints no trusted-and-stored line and stores nothing),
the pin-only entry lifecycle (created on an empty store by `ca trust --server <url> --tofu=<fp>`; feeds the
case-2 raw-token pin lookup; a later login to that server absorbs it — profile born pinned, entry deleted in
the same write; an explicit `--profile` naming it for the same server upgrades it in place, while a login
targeting it with a different resolved server aborts at the pre-flight mismatch check before the device
ceremony — from the flag, the env var, and a prompt-typed different server alike (there is no post-grant
collision path for this case); a creation login whose **derived** name equals a pin-only entry's key for a
**different** server fails post-grant with the occupied-name error naming the entry and its server —
orphan-token warning, explicit-`--profile` remedy, never a silent overwrite of that server's pin; `ca
forget` deletes it outright; `auth list` renders `(pin only)`; selecting it via
`--profile` yields `NotLoggedIn`; a sole pin-only entry seeds the bare-login prompt — as does a sole full
profile with a hand-edited-away default; several entries — pin-only, full, or mixed —
with no default fall through to discovery like an empty store; it never becomes the
default — `auth switch` rejects it, and a hand-edited `default_profile` naming one resolves as `NotLoggedIn`
naming it in every resolution case that consults the default, including case 2's server borrow (raw token,
no `--server`); a second no-match `ca trust` for the same host at a different normalized
server gets the hash-suffixed host-form name and a third same-host Controller gets a distinct suffix — the
server-hashed, not name-hashed, input rule; a forced truncated-digest suffix collision widens the suffix
until the name is unique instead of erroring or overwriting — against credentials-side keys too; a
hand-crafted credentials key set occupying every widened form fails with the pin-only naming-collision
error naming the exhausted key and the `auth remove` remedy, never an overwrite, and on the degradation
path aborts the whole removal with the pinned profile intact — the exhaustion fail-closed rule; an
over-length host-form name that also collides gets exactly one
server-hashed suffix and obeys the 128-char rule),
the no-target CA-verb outcomes (`ca trust`/`ca forget` with no default, no `--profile`, and no `--server` error
asking for `--server`; `ca status` reports every profile's pin state and succeeds on an empty store; `ca status
--profile <pin-only>` selects that entry's server and reports its pin — the server-selector reading;
`ca status --output json` carries name, server, and pin state per row, and serializes the no-match and
empty-store reports as an empty list, never prose; notices print to stderr — `ca status --server <url>
--output json` with an exported unknown `UPTRAKIT_PROFILE` emits valid JSON on stdout and the Server-wins
notice on stderr (the stream-discipline rule); a CA verb
with an unknown `--profile` name errors listing the stored names instead of falling to the no-target branch —
from the flag even when `--server` accompanies it, and from an env-sourced `UPTRAKIT_PROFILE` when no
`--server` flag is present (including with `UPTRAKIT_SERVER` set); an env-sourced unknown name alongside an
explicit `--server` flag is ignored with a notice and the verb proceeds on the `--server` target — the CI
bootstrap: exported `UPTRAKIT_PROFILE=ci` plus `ca trust --server <url> --tofu=<fp>` on a store without `ci`
creates the pin-only entry — and a malformed env-sourced value follows the same ignore/error split as an
unknown one, with a selection-consuming command's error naming `UPTRAKIT_PROFILE`, never the flag (the
parse-at-consumption rule, see Threading);
a CA verb given both `--profile` and `--server` resolving to different normalized servers fails before any
CA fetch naming both sources, while agreeing selectors proceed),
the global/positional clap-id separation (in `uptrakit --profile prod auth switch dev` the global reaches
`CliContext` as `prod` while the positional parses as `dev`; `auth switch dev --profile prod` parses instead of
erroring),
store roundtrips plus the legacy-file empty-load, the fail-closed load (a hand-edited invalid profile name in
either file fails the command with an error naming the file path and the offending key — the untyped pre-pass
rule — and the `credentials.json` error contains no token material; a hand-edited malformed `default_profile`
value fails the same way, naming the file path and the value's parse reason; a structurally wrong file fails
naming the file path and the shape reason — no key in the error for top-level or field-level violations, the
entry key and never the value for entry-value violations — exercising the shapes the typed
deserialization would silently ACCEPT via serde's sequence form: a top-level empty array `[]` (which must
NOT load as an empty store), a populated top-level array `[{...}, "name"]`, a non-object profile value
including the one-element-array form `{"profiles": {"k": ["https://x"]}}` that would populate
`ProfileConfig` positionally, alongside a plain-string profile value, and the credentials analog
`{"tokens": {"k": ["opaquetoken"]}}` that would populate the single-field `ProfileCredential` positionally —
its error names the path, the shape reason, and the key `k`, never the array's token material — and a
wrong-typed `default_profile` (`{"default_profile": []}`, likewise `{}` and a number) failing at the shape
gate naming the file path and the shape reason, never the bare typed-deserialization error), cross-file drift (profile without credential → `NotLoggedIn`
naming it; orphan credential kept across writes, listed as `(orphaned credential)`, removable via `auth remove`;
a creation-login retry targeting a key holding an orphaned credential overwrites that entry and prints the
displaced-token notice — naming the displaced key and never a `client_name`, which the store does not hold —
the same-key implicit replacement route),
directional write order (creation writes credentials first; deletion removes the config entry first — a simulated
crash between the two always yields an orphan credential, never a token-less profile; a simulated refresh crash
leaves a consistent profile with a fresh token and a stale config entry — and on a rotating-`--tofu`-refresh
crash a stale pin, recovered by retrying the login), the locked
read-modify-write (a write applies its delta on a re-read under the lock, so a profile written concurrently
between a command's initial load and its save survives; a delta whose precondition fails on the re-read state
fails the command — `auth switch X` racing `auth remove X` yields the unknown-name error, never a dangling
`default_profile`; a hand-edited dangling `default_profile` resolves as `NotLoggedIn` naming the missing
profile; a first-run write in a fresh home creates the missing config and state directories before locking
instead of failing to open `.profiles.lock`; a load under the shared read lock never observes a token-less
profile mid-write — the torn-observation rule; a locked write and a shared-locked load in one process complete
without deadlock — the write's re-read goes through the unlocked primitive, never the shared-locking helper,
and the test is a plain `#[tokio::test(start_paused = true)]` (the non-blocking bounded acquisition
completes on a current-thread runtime, see Validation item 24 — a blocking-`lock()` design would have hung
this shape, item 21, which is why that design was rejected);
a load whose read preamble fails at any step — a read-only HOME where the directories or the lock file
cannot be created — degrades to the unlocked two-file read and succeeds, and a load over pre-existing
directories never changes their permissions (the existence-check-first preamble, no re-chmod on reads); a
bounded shared acquisition that times out against a wedged exclusive holder — a dedicated OS thread holding
the lock across the test body, retry sleeps auto-advancing under `start_paused` — fails with the typed
lock-acquisition error naming `.profiles.lock` — never a degradation — and the same bounded error fires on
the write side against a wedged holder; a login write whose target server's pin set changed since candidate
collection aborts with nothing persisted and the orphan-token warning — the trust-state precondition; the
CA-verb locked re-branch: a `ca trust --tofu` whose pre-lock load found no match, racing a login that
creates a full profile for the server before the lock, rotates that profile's pin and writes no pin-only
entry; a `ca trust` rotation whose matched profiles are all concurrently removed creates the pin-only entry
carrying the confirmed fingerprint — exercised with the rotation form that passed no `--tofu` flag, the
(simulated) interactive ceremony having confirmed the fingerprint pre-lock, pinning down the
flag-independent reachability of the locked no-match branch; a `ca forget` whose match set empties between load and lock fails with
the typed nothing-to-forget error, never a silent zero-key success), the
case-2 pin lookup (explicit `--server`: matching
profile's pin applies; no match → system roots; disagreeing matches abort; a pinned selected or default
profile supplies its own pin with no candidate set — a disagreeing sibling does not abort there, the
most-specific-pin carve-out; borrowed default with no pin falls
back to the server-scoped lookup — a raw-token invocation via an unpinned default still connects to a
sibling-pinned Controller), an invalid server URL at any capture point (flag, env, prompt, or discovery) failing with the
typed `InvalidServerUrl` variant naming the source — including the host-less `localhost:8443` shape, a
userinfo-bearing URL, and a query- or fragment-bearing URL, each rejected with its concrete reason; an
accepted discovery result advertising `https://host:443` (or a TXT `url` with a trailing slash) is stored
and compared in the normalized form, so a later `--server https://host` login refreshes the same profile
instead of duplicating it, the login-target source rule
(env-sourced `UPTRAKIT_PROFILE` ignored by `auth login` — a malformed exported value included, since the
ignored source is never parsed — honored by selection; a nonexistent explicit
`--profile` in a non-empty store holding a full profile leaves the prompt unseeded and skips discovery,
while in an all-pin-only store it seeds and discovers as a bare login would; a resolved server — flag,
env, or prompt-typed — that differs from an existing login target's stored server fails before the device
ceremony naming the source, while an equal `--server` proceeds), and the login-path CA
candidate-pin collection (rotation mismatch aborts; disagreeing pins abort). Existing `client.rs`/`tests.rs` tests
adapt to the profile store — including `resolve_server_and_token_uses_overrides`, which moves behind the store
seam now that the pure-override path loads the store for the pin lookup.

## Decision log

- Per-invocation selection (gated 2026-09-01 → B): new global `--profile` + `UPTRAKIT_PROFILE`; `--token` stays
  raw-only. Owner also fixed the vocabulary: the feature uses "profile" everywhere, never "alias". Rationale: no
  dual-mode magic on `--token`, CI raw-token paths untouched.
- Naming scheme (gated 2026-09-01 → B): optional explicit name at login, auto-derived `<email>@<host>` default,
  refresh-in-place on same identity, hard error on collision. Rationale: zero-friction default, collision-safe.
- Storage (gated 2026-09-01 → A, "ignore backwards compatibility"): evolve the existing two-file pair to keyed
  maps; no migration code. The migration clause in the naming-gate option text is superseded by this later, explicit
  answer. Rationale: keeps the secret split and secure-write conventions; the per-server CA pin belongs in the
  profile.
- Profile + `--server` (gated 2026-09-01 → B): reject any stored-profile token combined with `--server`; raw
  `--token` + `--server` stays allowed. Rationale: operator-mistake and token-leak risk; fail closed.
- Login default (gated 2026-09-01 → A): every successful login sets the default. Rationale: least surprise.
- CA-verb env-profile precedence (gated 2026-09-03 → Server-wins): a CA verb with an explicit `--server` flag
  ignores an env-sourced `UPTRAKIT_PROFILE` naming an unknown profile (notice printed); an unknown `--profile`
  flag still fails, as does an unknown env-sourced name without a `--server` flag. Rationale: keeps the
  fail-loud check for typed flags and keeps the CI bootstrap (`export UPTRAKIT_PROFILE=ci` before the `ci`
  profile exists) working.
- CA-verb write-time re-branching (gated 2026-09-03 → Re-branch): `ca trust` and `ca forget` re-derive
  match/no-match from the re-read state under the exclusive write lock and apply the result to the state
  found; the ceremony (CA fetch, fingerprint confirmation) stays pre-lock. Rationale: the operator-confirmed
  fingerprint is server-scoped trust material valid in both branches, so concurrent-write races end in the
  state a retry would produce; the pin-only invariant holds against a racing login, and the silent zero-key
  `ca forget` success disappears.
- Architect defaults folded as consequences: `auth login` reuses the global `--profile` **flag** as the target
  name (flag only — env-sourced `UPTRAKIT_PROFILE` is ignored for the login target, see Profile naming); the
  `--server` rejection extends to the implicit default profile; `--token`/`--profile` mutual exclusion via a
  post-parse check; `auth remove` of the default errors with a hint unless it is the only full profile (pin-only entries do not
  count, see Commands); `ProfileName`
  validation as above; `ProfileCredential` is a struct so authn/authz Milestone 4 can extend it additively.
- Tenant axis (codebase fact, not a gate): the deployment is single-tenant and the device-code grant is
  tenant-blind (`api_tokens` has no `tenant_id`), so `(server, email)` is the full identity tuple.

## Non-goals / out of scope

- No migration of the legacy scalar store; the Operator re-runs `auth login` (owner decision). Against a
  private-CA Controller the re-run needs `--tofu` (the legacy scalar `ca_pem` is dropped with the rest of the
  file), and a raw-token CI host re-pins with `auth ca trust --server <url> --tofu=<fp>` instead — see
  resolver case 2 and the `tofu-tls.md` deliverable.
- No Controller-side API changes: no new endpoints, no wire changes, no `regen-api.sh`/`regen-asyncapi.sh` runs, no
  openapi-client changes.
- No per-tenant profile axis (single-tenant deployment; see Decision log).
- No changes to `auth token create/list/revoke` (Controller-side API-token management) beyond profile-based client
  resolution; Milestone 4 of the authn/authz proposal owns that surface.
- No frontend or Dashboard changes.

## Documentation deliverables

- `docs/end-user/cli-usage.md` — rewrite the Authentication section: profiles, naming, `switch`/`list`/`remove`,
  global `--profile`, precedence and rejection rules. Note explicitly that every login mints a new Controller-side
  API token and leaves the previous one live until `auth token revoke` (pre-existing behavior this spec keeps).
  Also update the two sections above it, which state rules this spec inverts: the "Global Options" table's
  `--server`/`--token` rows say "overrides stored config"/"overrides stored credentials" (`cli-usage.md:19-20`) —
  for token-bearing commands that combination is now a hard error — and the "Priority order" sentence
  (`cli-usage.md:43`) states flag > env > stored config, which the rejection rules replace. Both the flag table
  and the environment-variable table gain a `--profile`/`UPTRAKIT_PROFILE` row. Flag the userinfo rejection as
  a breaking change: a `--server` URL embedding Basic-auth credentials (`https://user:pw@host/`) worked
  unvalidated today and is now rejected — the remedy is moving the credentials out of the URL.
- `docs/end-user/profile-tokens.md` — update the CLI sections; disambiguate "auth profile" (this feature) from the
  user profile the page is about.
- `docs/security/tofu-tls.md` — CA pin is now per-profile; update the storage description, the command table
  (the `auth ca trust` row currently reads "Establish or rotate CA trust independently of auth",
  `tofu-tls.md:99` — under this spec the no-match `--tofu` form creates a pin-only entry instead of writing a
  scalar pin), and the "CA rotation recovery"
  recipes. State explicitly: deliberate first-contact pinning happens through three entry points —
  `auth login --tofu` / `--tofu=<fp>`, `auth ca trust --server <url> --tofu[=<fp>]` (pin-only entry), and a
  discovery-accepted `auth login` (the synthesized interactive ceremony, no flag,
  `auth.rs:536-540`) — so the documented non-interactive CI
  recipe (`tofu-tls.md:116-117`) keeps working verbatim; `auth ca trust` remains the rotation tool for existing
  profiles (server-scoped: one command re-pins every profile on the rotated Controller). Add an upgrade note
  for private-CA deployments: the legacy scalar `ca_pem` is dropped without migration, so the first
  post-upgrade connection fails TLS until trust is re-established — `auth login --tofu` interactively, or
  `auth ca trust --server <url> --tofu=<fp>` on a raw-token CI host (see Non-goals).
- `CONTEXT.md` — add an ambiguity entry: qualify "profile" as auth profile (CLI), user profile, `ServiceProfile`,
  or plugin config profile. Also note that the CLI's established `server` flag/field (`--server`,
  `ProfileConfig.server`, "server URL") names the Controller's base URL — a pre-existing CLI term this spec keeps;
  prose otherwise uses "Controller" per the controlled vocabulary. Also rewrite the existing "CLI CA Trust"
  vocabulary entry (`CONTEXT.md:243-249`): it says the CLI "stores the PEM in `config.json` as the sole TLS
  trust anchor" (now per-profile `ca_pem`) and names the two entry points as `auth login --tofu` (bootstrap) and
  `auth ca trust` (rotation) — under this spec the deliberate first-contact entry points are three: `auth login
  --tofu`, `auth ca trust --tofu[=<fp>]` (also a bootstrap path — pin-only entry), and a discovery-accepted
  `auth login` carrying no flag (the `effective_tofu` rule).
- `docs/development/directories.md` — update the "CLI Authentication Environment Variables" table (add
  `UPTRAKIT_PROFILE`, noting the login-only exception: `auth login` takes its create/refresh target from the
  flag only — and the CA-verb exception: with an explicit `--server` flag, an env-sourced unknown profile
  name is ignored with a notice) and the "Priority" sentence to the new resolution and rejection rules, including the
  `UPTRAKIT_SERVER` shell-rc migration note. While there, rename or clarify the "CLI Directory Flags" heading —
  it documents the daemon binaries' `--config-dir`/`--state-dir` flags, not the `uptrakit` CLI tool, and the
  store-path seam (Tests section) may make the CLI honor the same overrides.
- `docs/development/coding-standards.md` — the "CLI CA fingerprint helpers" entry says `establish_ca_trust`
  "persists PEM"; update to the new return-the-pin contract.
- `docs/security/zeroconf-discovery.md` — rewrite the "Trusted-CA, no-stored-server re-entry" subsection: the
  interrupted-login state it describes (pin on disk, no server) no longer exists under write-on-success. Also
  re-ground the "rotation gate is never bypassed" bullet (`:115-117`) in the profile model's candidate-pin
  wording (the gate now compares against the matching profiles' pins, not one scalar pin). Add that a
  discovered URL now passes the structural capture gate before use — scheme, host, empty userinfo, no
  query/fragment, then normalization — closing the previously-unvalidated TXT `url` adoption
  (`parse_txt` took it verbatim).
- `docs/development/zeroconf-discovery.md` — the CLI seeding description (`:58-63`) says
  `resolve_server_source` seeds the login prompt from the scalar `Config.server`; update it to the profile-based
  seeding order (selected/default profile → sole store entry of either kind → discovery, see Profile naming).
- `docs/end-user/zeroconf-discovery.md` — the "CLI Login Discovery" section states two rules this spec changes:
  "Discovery kicks in only when both `--server` is omitted and no server URL is stored from a previous login"
  (`:98-99` — under the profile model discovery also runs on a non-empty store with no default and more than
  one entry, several pin-only entries being the expected shape, and never runs for a new-profile `--profile`
  login in a non-empty store holding a full profile — an all-pin-only store discovers as a bare login
  would), and the
  accepted-controller path "pins it to local config" (`:113-115` — under write-on-success nothing is persisted
  until the login completes). Rewrite both to the profile model. This page is symlinked into
  `website/content/docs/`, so run `zola check` with the change.
- Public docstrings on the changed `config.rs`/`client.rs`/`auth.rs` items.
- No ADR: the change is internal to the CLI credential store, with no cross-component architecture impact; this spec
  is the decision record.

## Validation (assumption ledger)

1. Legacy files load cleanly into the new shapes (no-migration decision) — **tested**. Probe: scratch crate with the
   new struct shapes fed the legacy JSON (`{"server":...,"ca_pem":...}` / `{"token":"upk_abc123"}`); `cargo run`
   output: `legacy config -> profiles=0 default=None`, `legacy creds -> tokens=0`, and new-format roundtrip
   `profiles=1 default=Some("andrey@286.su@uptrakit.example")`. Serde ignores unknown fields; `#[serde(default)]`
   fills the rest.
2. `SecretString` fits the credentials file — **tested**. Probe (grill round 0): `SecretString` derives serde,
   serializes the plain value, and redacts `Debug`; roundtrip test at
   `crates/shared/types/src/secret_string.rs:149-150`.
3. `auth remove` cannot revoke Controller-side — **tested** (code inspection, grill round 0): the RFC 8628 device flow
   returns only the access token, and `GET /auth/me` returns no token id. Removal is local-only and documented.
4. clap global args with env fallback resolve in leaf dispatch — **tested by existing production usage**:
   `crates/ui/cli/src/main.rs` already defines `--server`/`--token` as `global = true, env = ...` and every leaf
   resolves them via `resolve_server_and_token`. The mutual-exclusion check is post-parse, so no assumption on clap
   env-conflict semantics remains.
5. Single-tenant identity tuple `(server, email)` — **tested** (code inspection, grill round 0): `api_tokens` has no
   `tenant_id`; email comes live from `GET /auth/me` at login. The client method exists
   (`crates/shared/openapi-client/src/auth.rs:62`, `me() -> UserResponse`) and `UserResponse.email` is the full
   `String` (`crates/shared/web-api-types/src/auth.rs:103`), not the redacted `MaskedEmail` used by other auth
   responses — a masked value could not key profile identity.
6. Host/port derivation from the server URL — **tested by workspace facts**: `url = "2"` is registered in root
   `[workspace.dependencies]`; `Url::host_str()`/`Url::port()` supply the name parts. `crates/ui/cli/Cargo.toml`
   does not yet reference it, so the change adds `url = { workspace = true }` there — a crate-manifest edit per the
   dependency policy, no new third-party dependency.
7. The `auth switch`/`auth remove` positional needs a clap id distinct from the global `--profile` —
   **tested** (probe, contrarian round 6, superseding an earlier probe that checked only `debug_assert()`): on
   clap 4.6.6, a subcommand positional sharing the global's id `profile` passes `debug_assert()` but aliases
   the global's value and `ValueSource` in the top-level matches — `uptrakit --profile prod auth switch dev`
   silently discards `prod` (top-level `profile` reports `dev`), and `uptrakit auth switch dev --profile prod`
   is a parse error ("unexpected argument"). With `#[arg(id = "profile_name", value_name = "PROFILE")]` on the
   positional, the same probe shows all four directions correct: pre-subcommand `--profile` reaches the
   top-level global, post-subcommand `--profile` parses, the positional stays subcommand-local, `--server`
   propagation is unaffected.
8. Threading breadth is mechanical, not architectural — **tested** (code inspection, review passes 2 and 4): 134
   `authenticated_client(params.server, params.token, params.insecure, params.request_timeout)` call sites across
   29 files all follow one identical shape (each `Params` struct already carries the prior globals
   `insecure`/`request_timeout`), so adding the `profile`-plus-origins pass-through bundle (see Threading)
   repeats the established pattern with no
   per-module logic change. The ~10 non-mechanical sites are inventoried in the threading section.
   `#[serde(try_from = "String")]` newtype precedent verified at
   `crates/shared/types/src/masked_email.rs:32-34` (plain `Serialize` derive, transparent newtype output).
9. CA-rotation gate and login-path facts — **tested** (code inspection, review pass 4): the stored-pin comparison
   with `allow_rotation: false` hard-fails login on CA change (`crates/ui/cli/src/commands/auth.rs:132-147`, login
   call site `:570`); `login()` seeds its server prompt from the scalar `Config.server` via
   `discovery::resolve_server_source` (`auth.rs:490-491`); the device grant mints a non-expiring `api_tokens` row
   named `cli-{host}-{date}` (`auth.rs:573-577`; `api_token.rs` has no expiry column); `write_secure_file` uses a
   fixed temp-file name (`crates/shared/directories/src/lib.rs:368`); `MaskedEmail::canonical_form` exists
   (`masked_email.rs:66`). Each fact grounds a rule added in review pass 4.
10. Advisory file locking needs no new dependency — **tested** (probe, review pass 4): a scratch program calling
    `std::fs::File::lock()` and `unlock()` compiles with plain `rustc -O` on the pinned toolchain (rustc 1.97.0;
    `file_lock` is std since Rust 1.89) and runs, printing `std file_lock OK`.
11. The two store files live in different directories **on Linux** with independent backup/sync lifecycles —
    **verified** (code inspection, contrarian rounds 1 and 12): `config.json` resolves via `dirs.config_path`
    (`crates/ui/cli/src/config.rs:30,41`) and `credentials.json` via `dirs.state_path` (`config.rs:50,61`);
    `AppDirs::resolve` (`crates/shared/directories/src/lib.rs`) maps these to distinct locations under XDG
    (`XDG_CONFIG_HOME` vs `XDG_STATE_HOME`), but on non-Linux the state dir falls back to `data_local_dir`
    (`lib.rs:129-131`) — on macOS the **same** `Application Support` directory as the config dir. The split
    is therefore a secondary, Linux-only argument for the orphan-credential keep-and-surface rule; the
    primary ground is Controller-side non-revocability (item 3): a deleted credentials row would strand a
    live token nobody can revoke or even see.
12. Round-2 concurrency and TLS facts — **verified** (code inspection, contrarian round 2): `login()` loads
    `config` before the device-code poll and saves that snapshot after it (`auth.rs:486` → `:647-651`),
    grounding the locked-delta write rule; `authenticated_client` loads `config.ca_pem` unconditionally before
    resolution (`client.rs:44-45`), grounding case 2's raw-token pin-lookup today-parity; the CLI has no
    `--ca-pem` global (`main.rs:33-66`); the store has no path-injection seam (`config.rs:24-26`) and test
    isolation is HOME-only with two independent `ENV_LOCK` statics (`client.rs:75,80-103`,
    `commands/auth.rs:1359`), grounding the test-seam precondition; `docs/security/tofu-tls.md:99` documents
    standalone `auth ca trust` bootstrap, grounding the widened doc deliverable.
13. Round-3 CA-lifecycle and plumbing facts — **verified** (code inspection, contrarian round 3): today's login
    clients are built from the stored pin unconditionally with no `--tofu` involved (`auth.rs:579-581`),
    grounding the all-clients candidate-pin rule and pin preservation on refresh; `TokenCommands::Revoke` takes
    a `Uuid` (`auth.rs:252-255`), grounding the corrected remedy wording; `MaskedEmail::from_str`
    (`masked_email.rs:88-116`) applies no charset check inside the local part, grounding sanitizing derivation;
    `Cli::parse()` (`main.rs:295`) discards `ArgMatches`, grounding the `from_arg_matches`/`ArgOrigin` threading
    requirement.
14. Round-4 client and token-lifecycle facts — **verified** (code inspection, contrarian round 4): `me()` is a
    method on `UptrakitClient` itself (`crates/shared/openapi-client/src/auth.rs:62`); the `auth()` accessor
    exists only on the mock (`openapi-client/src/mock.rs:86`) — grounding the corrected `/auth/me` citation.
    Today's `ca_status` succeeds on an empty store and prints "system roots"
    (`crates/ui/cli/src/commands/auth.rs:894-904`) — grounding the non-error `ca status` outcomes (round 7
    refined the attribution: that empty-store success is the no-**target** case, since today's `ca_status` takes
    no server argument; see item 17). The
    device grant mints the `api_tokens` row inside the poll transaction
    (`crates/ui/web-api-auth/src/auth/device_flow.rs:199-201`) and no code path revokes the prior row on
    re-login — grounding the corrected token-accumulation clause and the `cli-usage.md` deliverable note.
15. Round-5 threading fact — **verified** (code inspection, contrarian round 5): each subcommand flattens
    `CliContext` into its `Params` struct as scalars (`ExecuteParams`, `crates/ui/cli/src/commands/api.rs:9-18`;
    `CliContext` fields at `commands/mod.rs:29-35`), and `authenticated_client`/`resolve_server_and_token` see
    only `Option<&str>` values (`client.rs:38-46`) — so provenance cannot be re-derived at the resolver and the
    pass-through must carry the `ArgOrigin` values alongside `profile`, grounding the bundle prescription in
    Threading.
16. Round-6 CA-bootstrap, message, and directory facts — **verified** (code inspection, contrarian round 6):
    today's `ca_trust(server_override, tofu)` works on an **empty** store when `--server` is supplied and
    persists via `establish_ca_trust` (`crates/ui/cli/src/commands/auth.rs:871-891`), and
    `docs/security/tofu-tls.md:116-117` documents the non-interactive CI recipe
    (`uptrakit auth ca trust --tofu=<fingerprint>`) — together grounding the pin-only-entry requirement (a
    plain no-match error would delete a documented capability, and `auth login --tofu=<fp>` cannot replace it:
    the device flow needs a browser). `establish_ca_trust` prints "Controller CA trusted and stored."
    (`auth.rs:184`), grounding the message-moves-with-the-write rule. Only `save_config` ensures the config
    directory today (`config.rs:39-41`), grounding the ensure-directories-before-lock rule. The three round-6
    doc sites exist as cited: `docs/development/zeroconf-discovery.md:58-63` (scalar seeding text),
    `CONTEXT.md:243-249` ("CLI CA Trust" entry), `docs/security/zeroconf-discovery.md:115-117` (rotation-gate
    bullet).
17. Round-7 command-surface, serde, and doc facts — **verified** (code inspection + probe, contrarian round 7):
    today's `ca_status()`/`ca_forget()` take no server argument (the dispatch passes none,
    `crates/ui/cli/src/commands/auth.rs:316-322`; bodies `:894-904`, `:907-913`), and `ca_trust` errors when
    neither `--server` nor a stored server exists (`auth.rs:874-882`) — grounding the no-target CA-verb
    outcomes and the corrected parity attribution in item 14. A serde map-key error raised via
    `#[serde(try_from = "String")]` names only the parse reason and a line/column, never the key text (probe
    output: `invalid profile name: whitespace/control at line 1 column 23`), and `serde_path_to_error` is not a
    workspace dependency (transitive-only in `Cargo.lock`) — grounding the untyped-pre-pass load rule.
    `docs/end-user/cli-usage.md:19-20` ("overrides stored config"/"overrides stored credentials") and `:43`
    (flag > env > stored priority) state rules this spec inverts, and neither table has a
    `--profile`/`UPTRAKIT_PROFILE` row — grounding the widened `cli-usage.md` deliverable.
18. Round-8 discovery-doc, precedence, read-order, and subpath facts — **verified** (code inspection, contrarian
    round 8): `docs/end-user/zeroconf-discovery.md:98-99` ("Discovery kicks in only when both `--server` is
    omitted and no server URL is stored") and `:113-115` (accepted discovery "pins it to local config") state
    the scalar-model rules — grounding the end-user discovery-doc deliverable. `resolve_server_source` returns
    `Explicit` for any `server_override`, taking precedence over the stored seed
    (`crates/ui/cli/src/discovery.rs:37-38`), and `--server` is env-backed via `UPTRAKIT_SERVER`
    (`main.rs:38-40`) — grounding the pre-flight `--server` mismatch rejection at login. Today's resolution
    loads `config` then `credentials` unlocked (`client.rs:15-16`); under keyed two-file storage no single
    unlocked read order closes both torn-observation windows, because creation writes credentials-then-config
    while deletion writes config-then-credentials (opposite orders) — grounding the shared-lock read rule
    (`File::lock_shared` is part of the same std 1.89 `file_lock` stabilization probed in item 10). The CA
    fetch supports subpath base URLs (`format!("{}/api/v1/pki/ca.crt", server.trim_end_matches('/'))`,
    `auth.rs:90`), so two Controllers can share one host — grounding the pin-only host-form suffix rule.
    `auth status` calls `client.me()` today (token-bearing) — grounding its inclusion in the `--server`
    rejection.
19. Round-9 race, fallback-gap, pre-pass, and footprint facts — **verified** (code inspection + probes,
    contrarian round 9): `std::fs` advisory locks block across descriptors within one process and
    `lock_shared`/`lock` interact as expected (probe: SH→SH shares, EX→SH blocks, SH→EX blocks via
    `try_lock` → `WouldBlock`) — grounding constraint (3) and the release-before-reacquire discipline. The
    run-resolved pin is collected before the ceremony (constraints 1–2) and was written as a value, so a
    concurrent server-scoped `ca trust` between collection and the final write could yield one stale-pinned
    profile — grounding the login write's trust-state precondition. A hand-edited malformed `default_profile`
    **value** is not a map key, so the key-only pre-pass missed it and the bare serde error surfaced (probe:
    `invalid profile name: whitespace/control at line 1 column 44`, no field, no path) — grounding the
    `default_profile` pre-pass extension. Today a read of a missing store file creates nothing
    (`config.rs:31-33`) and `resolve_server_and_token_uses_overrides` (`client.rs:112-118`) deliberately runs
    without `with_empty_home` — grounding the read-footprint statement, the degraded unlocked read, and the
    test-seam note. The case-2 default-profile branch lacked the unpinned fallback that cases 3/4 state, while
    the candidate-pin rule frames "cases 2–4 alike" — grounding the case-2 fallback alignment.
20. Round-10 lock-direction, URL-gate, and site-build facts — **verified** (probes + code inspection,
    contrarian round 10): `File::lock` blocks between two descriptors in one process in **both** directions —
    a held exclusive lock blocks a later shared acquisition (EX→SH `WouldBlock`) exactly as EX→EX — so a
    locked write calling a shared-locking read helper self-deadlocks, grounding the two-layer read split (the
    write's re-read uses the unlocked primitive under its own exclusive lock). `Url::parse` accepts
    `localhost:8443` (scheme `localhost`, `host_str() = None`, `cannot_be_a_base`) and accepts userinfo
    (`https://user:pw@host/` round-trips with the credential in the serialization) — grounding the
    scheme/host/userinfo capture gate behind `InvalidServerUrl`. `website/content/docs/end-user` and
    `website/content/docs/security` are symlinks into `docs/`, and this spec's deliverables edit files under
    both trees — grounding the `zola check` entry in the success-criteria gate list (per the AGENTS.md gate
    rule).
21. Round-11 blocking-lock/runtime facts — **verified** (probes + code inspection, contrarian round 11):
    `File::lock()`/`lock_shared()` are blocking syscalls, and holding the exclusive lock across an `.await`
    while a second task blocks on a shared acquisition deadlocks a current-thread Tokio runtime (the probe's
    watchdog fired; one- and zero-extra-worker runtimes hang, two workers complete) — and even at four
    workers a worker blocked in the lock call starves the runtime's time driver, so unrelated timers never
    fire; routing the acquisition through `tokio::task::spawn_blocking` completes without deadlock even on a
    current-thread runtime. The store write path is genuinely async today (`save_config`/`save_credentials`
    are `async fn`, `config.rs:38`/`:58`; `write_secure_file` is async, `directories/src/lib.rs:335`) and
    every existing `auth.rs` tokio test is plain `#[tokio::test]` (current-thread, `auth.rs:1411-1547`) —
    grounding the outright rejection of the blocking `lock()`/`lock_shared()` variants (this item's
    `spawn_blocking` routing was the interim contract for them, superseded by the bounded non-blocking
    acquisition — see the Mechanism bullet and item 24). Today's
    `resolve_server_and_token` loads both store files unconditionally before override precedence
    (`client.rs:15-16`), and an absent HOME fails at directory resolution (`NoProjectDirs`,
    `directories/src/lib.rs:109-110`) before any store read — grounding the corrected pure-override-test
    sentence and the read-only-HOME-only degradation scope.
22. Round-12 directory-helper, discovery, and precedence facts — **verified** (code inspection + probes,
    contrarian round 12): `create_secure_dir` calls `set_dir_permissions(path)` **unconditionally**, on
    pre-existing directories too (`directories/src/lib.rs:296-297`; the setter chmods 0o700, `:446-458`), so
    on a read-only HOME an ensure step fails on the chmod (`EROFS` on a read-only mount, `EPERM` on a
    foreign-owned directory) **before** the lock-file open is ever reached
    (probed) — grounding the existence-check-first read preamble, the any-preamble-failure degradation
    trigger, and the write-path permission-healing note. Every write helper in `uptrakit-directories` is
    `async fn` — the three ensure functions (`lib.rs:159`, `:164`, `:169`), `create_secure_dir` (`:269`),
    `write_secure_file` (`:335`), and both permission setters (`:446`, `:473`) — grounding the rejection of
    the all-sync-`spawn_blocking`-closure alternative in the Mechanism bullet. On non-Linux,
    `AppDirs::resolve` maps the state dir to `data_local_dir` (`:129-131`) — on macOS the same
    `Application Support` directory as the config dir — grounding item 11's Linux-only qualification.
    Discovery adopts URLs unvalidated: `parse_txt` takes a TXT `url` property verbatim and otherwise
    synthesizes `https://{ip}:{port}` with the port always explicit
    (`crates/shared/zeroconf/src/lib.rs:85-94`), and `login()` uses `controller.url` as-is
    (`auth.rs:506-511`); the `url` crate's canonical serialization drops scheme-default ports (probed:
    `https://host:443/` serializes as `https://host/`) — together grounding the discovery leg of the capture
    gate and the normalization-mismatch rationale. Clap resolves an explicit `--profile` flag over a set
    `UPTRAKIT_PROFILE` env var (probed: flag value wins, `ValueSource::CommandLine` vs
    `ValueSource::EnvVariable`) — grounding the deferred-form-only `unset UPTRAKIT_PROFILE` prefix.
    `try_lock()`/`try_lock_shared()` ship in the same std 1.89 `file_lock` stabilization as the blocking
    variants (item 19's `WouldBlock` probe already exercised them) — grounding the bounded acquisition rule.
23. Round-13 token-scoping and signature facts — **verified** (code inspection, contrarian round 13): the
    Controller's token endpoints are per-user with no admin bypass — `list_api_tokens` calls
    `api_token_svc.list_tokens(auth_user.user_id)` and `revoke_api_token` calls
    `revoke_api_token_in_tx(&tx, token_id, auth_user.user_id)` (`crates/ui/web-api/src/routes/api_tokens.rs:149`,
    `:207`), so a token belonging to a different user can neither list nor revoke the orphan (revoke 404s) —
    grounding the identity-keyed immediate remedy and the identity axis of the `unset <VAR>` effect predicate.
    Both resolver entry points are sync today — `pub fn resolve_server_and_token` (`client.rs:11`) and
    `pub fn authenticated_client` (`client.rs:38`) — as is `pub fn ca_status()` (`auth.rs:894-904`), and
    `resolve_server_and_token_uses_overrides` is a plain `#[test]` (`client.rs:112-118`) — grounding the
    async-signature axis of the threading churn; every `authenticated_client` call site already sits inside
    an `async fn` body (verified by the round-13 sweep over the 29-file inventory), so the call-site delta is
    adding `.await`.
24. Round-14 locking and test-flavor facts — **verified** (probes, contrarian round 14): the bounded
    non-blocking acquisition completes on a current-thread Tokio runtime — probed with a writer holding
    `try_lock()` across async file I/O while a reader retries `try_lock_shared()` in a bounded loop, both
    under a `tokio::time::timeout` watchdog: no deadlock, both parties complete (`try_lock` returns
    immediately with `WouldBlock` under contention instead of parking the thread, so the runtime never
    stalls). `start_paused` **requires** the current-thread runtime flavor — probed:
    `#[tokio::test(flavor = "multi_thread", start_paused = true)]` fails to compile with
    `error: The 'start_paused' option requires the 'current_thread' runtime flavor.` — and the repo's
    testing rule mandates `start_paused` for every time-dependent test and forbids real wall-clock sleeps
    (`docs/development/testing.md:89`), with no applicable exception among its documented four; together
    these ground the plain-`#[tokio::test(start_paused = true)]` contention-test rule and the retraction of
    the earlier multi-thread test mandate (that mandate existed only to rescue the blocking-`lock()` design
    item 21 rejects — under it the two rules above are incompatible, which is itself a reason the blocking
    design could not stand). A short (truncated) hash is not injective — distinct inputs can share any fixed
    truncation of their digests — grounding the pin-only suffix rule's "in practice, not by construction"
    wording and the deterministic suffix-widening remedy for a truncated-digest collision (no code cite; a
    pigeonhole fact).
25. Round-15 serde-shape, charset, and virtual-time facts — **verified** (probes, contrarian round 15).
    Serde's derived struct `Deserialize` accepts the **sequence** form in addition to the map form: probed
    against the spec's exact `Config`/`Credentials` shapes (serde 1 / serde_json 1, `ProfileName` with
    `#[serde(try_from = "String")]`), a top-level `[]` deserializes cleanly as an empty store for both
    files, `[{"n":{"server":"…"}},"n"]` deserializes as a populated `Config` with a default, and a
    one-element array as a profile value populates `ProfileConfig` positionally
    (`{"profiles":{"ok":["https://x"]}}` is accepted), and the credentials analog holds with even less
    resistance — the single-field `ProfileCredential` makes `{"tokens":{"alice@x":["upk_abc123"]}}`
    deserialize cleanly into a populated `Credentials` (probed, contrarian round 15 verifier), while the
    legacy scalar credentials file still loads as an empty store (probed: accepted, zero tokens) because it
    carries no `tokens` field — the gate's "when present" field exemption checks entry values only where the
    field exists, so the legacy-file outcome is unchanged — and the untyped pre-pass finds no map keys
    on an array-shaped `Value` — grounding the explicit shape gate (top-level object, object field, object
    entry values in **both** files) as the sole producer of the shape error. `char::is_control()` is true only for Unicode
    `Cc`: probed, U+200B (ZWSP), U+2060 (word joiner), U+FEFF (BOM), and U+202E (bidi override) are neither
    control nor whitespace and passed the pre-fix name rule, while U+00A0 and U+001B were already rejected —
    grounding the explicit `Cf` clause. Under `#[tokio::test(start_paused = true)]` virtual-time
    auto-advance is **inhibited while a blocking-pool task is outstanding**: probed, a `spawn_blocking`
    holder of 2000ms real time completes against a 1000ms virtual retry budget (the loop waits real time,
    then acquires), a real `tokio::fs` I/O holder likewise completes, a dedicated-OS-thread wedged holder
    trips the bound instantly in virtual time, and an idle runtime auto-advances a 60s sleep in microseconds
    — grounding the dedicated-OS-thread wedge simulation as load-bearing (a `spawn_blocking` wedge would
    inhibit auto-advance and hang the wedged-holder test) and the non-deadlock test's compatibility with
    `start_paused`. The stable-digest input to the suffix rule needs no new dependency: `sha2` is already a
    `uptrakit-cli` workspace dependency (`crates/ui/cli/Cargo.toml`), used by `pem_fingerprint`
    (`auth.rs:56-65`) — `DefaultHasher` is documented as unstable across releases and is not a candidate.
26. Clap env-value parse timing — **verified** (probe, contrarian round 16): with clap 4.6.6 (the workspace's
    pinned version) and a derive arg `#[arg(long, global = true, env = "UPTRAKIT_PROFILE")] profile:
    Option<ProfileName>` whose `FromStr` rejects whitespace, a malformed exported value fails at parse time
    with `error: invalid value 'bad name' for '--profile <PROFILE>': invalid profile name` on **every**
    invocation shape probed — env only, env plus an explicit `--profile good` flag, and env plus a `--server`
    flag: the explicit flag does not suppress validation of the env value, and the error names the flag, not
    the env var — grounding the parse-at-consumption rule (the clap arg stays `Option<String>`;
    `ProfileName::from_str` runs at the consumption sites behind the provenance check, see Threading).

## Dependencies

- Cross-cycle: no open epic blocks this spec. Soft relations wired (`bd dep relate`):
  `uptrakit-spec-2026-07-12-cli-command-correctness` (same files — `commands/tail.rs`, `commands/services.rs` —
  but line-disjoint regions: that spec edits the `tail.rs:69` print arm and the `services.rs` update-freeze
  dispatch, this spec edits only their `authenticated_client` call shapes) and
  `uptrakit-spec-2026-08-11-docs-api-rest-path-drift-fix` (adjacent auth-doc edits; coordinate on shared doc lines).
- Coordination note (no bead exists to wire): authn/authz proposal Milestone 4 ("developer-token hardening",
  `.superpowers/authn-and-authz-refactoring/`, unscheduled) plans to extend CLI credential storage. The
  `ProfileCredential` struct is the extension point for added fields ({access_token, refresh_token, expires_at}).
  Milestone 3/4 may also need more than field additions — short-TTL access tokens make most invocations a
  credential write, concurrent-refresh serialization must extend beyond this spec's per-save advisory lock, and a
  scope axis on tokens would extend the `(server, email)` identity tuple and the refresh-in-place predicate. All
  of that is Milestone 3/4 design scope, and nothing here blocks it: the map key and identity predicate are
  CLI-internal details with no back-compat constraint (storage gate), and the deferred keyring bead covers a
  store swap if the substrate itself must change.
- External: none new. `serde`, `serde_json`, `clap` (v4, `derive` + `env`), `url` ("2"), `reqwest` via
  `uptrakit-openapi-client`, and `SecretString` from `uptrakit-shared-types` are all registered in the workspace
  already; `uptrakit-cli`'s own manifest newly adds `url = { workspace = true }` (see Validation item 6).

## Deferred

- Controller-side token revocation on `auth remove` — bead `uptrakit-def-cli-auth-remove-server-revoke`.
- OS keyring / secret-service backend for the credentials store — bead `uptrakit-def-cli-auth-keyring-store`.

## Success criteria

- Two or more profiles can be stored, listed, and distinguished by name; a login never evicts another profile.
- `uptrakit auth switch <profile>` repoints the default; later commands without `--profile` use it.
- `uptrakit --profile <name> <cmd>` uses that profile for exactly that invocation; for every command except
  `auth login`, `auth switch`, and `auth remove` of the current default the default is unchanged after
  (`auth login` sets it by the gated login-default rule; repointing it is `auth switch`'s purpose; removing the
  last full profile clears it).
- Unknown profile name → error listing stored names; never a silent fallback to the default. One gated
  exception (Server-wins, see Commands): a CA verb with an explicit `--server` flag ignores an env-sourced
  unknown `UPTRAKIT_PROFILE` with a printed notice — the flag-typed form still errors.
- For token-bearing commands: `--profile` + `--server` → error; default profile + `--server` → error;
  `--token` + `--profile` → error; raw `--token` + `--server` works. Token-free commands (`auth login`, the CA
  subcommands) keep accepting `--server`.
- The naming scheme is documented and collision-safe; a collision produces the explicit-name error.
- A login against an already-pinned server whose CA changed still hard-fails (rotation gate preserved).
- Tokens live in `credentials.json` (0600) as `SecretString`; no token material in logs, `auth list`, or errors.
- All quality gates pass: fmt, both clippy worlds, tests, markdownlint, and — because deliverables touch the
  `docs/end-user/`/`docs/security/` trees symlinked into `website/content/docs/` — `( cd website && zola check )`;
  the doc deliverables above land with the change.

//! CLI auth-profile naming.
//!
//! Pure naming layer for CLI auth profiles: a validated [`ProfileName`]
//! newtype, a server-URL capture gate ([`capture_server_url`]), and two
//! name-derivation functions ([`derive_default_profile_name`] and
//! [`derive_host_form_name`]). This module has no knowledge of the profile
//! store files themselves — it only computes names and validates URLs.
//!
//! # Email canonicalization
//!
//! Callers must canonicalize emails via
//! [`uptrakit_shared_types::MaskedEmail::canonical_form`] (or by parsing a
//! [`uptrakit_shared_types::MaskedEmail`]) before passing them into
//! [`derive_default_profile_name`]. This module does not reimplement
//! lowercasing/trimming.

use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;

/// Maximum length of a [`ProfileName`], measured in `char`s (not bytes).
pub const MAX_PROFILE_NAME_LEN: usize = 128;

/// Suffix width (hex digits) used by [`derive_default_profile_name`] when the
/// derived name must be truncated to fit [`MAX_PROFILE_NAME_LEN`].
const DEFAULT_NAME_SUFFIX_WIDTH: usize = 6;

/// Narrowest suffix width (hex digits) tried by [`derive_host_form_name`].
const MIN_HOST_SUFFIX_WIDTH: usize = 6;

/// Widest suffix width (hex digits) tried by [`derive_host_form_name`] —
/// the full length of a SHA-256 digest rendered as lowercase hex.
const MAX_HOST_SUFFIX_WIDTH: usize = 64;

// ---------------------------------------------------------------------
// ProfileName
// ---------------------------------------------------------------------

/// A validated CLI auth-profile name.
///
/// Rules: non-empty; at most [`MAX_PROFILE_NAME_LEN`] `char`s; no whitespace
/// (`char::is_whitespace`); no control characters (Unicode category `Cc`,
/// `char::is_control`); no Unicode format characters (category `Cf` — ZWSP,
/// word-joiner, BOM, bidi-override, etc. — which `char::is_control` does
/// *not* cover).
///
/// Implements [`Ord`] so it can key a `BTreeMap`/`BTreeSet` of profiles.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct ProfileName(String);

/// Error returned when parsing a [`ProfileName`] fails.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ParseProfileNameError {
    /// The name is empty.
    #[error("profile name must not be empty")]
    Empty,
    /// The name exceeds [`MAX_PROFILE_NAME_LEN`] characters.
    #[error("profile name must not exceed {MAX_PROFILE_NAME_LEN} characters")]
    TooLong,
    /// The name contains a whitespace character.
    #[error("profile name must not contain whitespace")]
    Whitespace,
    /// The name contains a Unicode control character (category `Cc`).
    #[error("profile name must not contain control characters")]
    Control,
    /// The name contains a Unicode format character (category `Cf`, e.g.
    /// zero-width space, word joiner, BOM, or a bidi-override control).
    #[error("profile name must not contain Unicode format characters")]
    Format,
}

impl ProfileName {
    /// Borrow the validated name as a string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Build a `ProfileName` from a string that has already been sanitized
    /// via [`sanitize_for_profile_name`] and length-bounded to
    /// [`MAX_PROFILE_NAME_LEN`] `char`s by the caller.
    ///
    /// Private by design: every caller lives in this module and upholds the
    /// invariant by construction, so this can never desync from
    /// [`FromStr::from_str`]'s validation rules without also breaking the
    /// derivation helpers' own tests.
    fn from_sanitized(s: String) -> Self {
        Self(s)
    }
}

impl FromStr for ProfileName {
    type Err = ParseProfileNameError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.is_empty() {
            return Err(ParseProfileNameError::Empty);
        }
        if s.chars().count() > MAX_PROFILE_NAME_LEN {
            return Err(ParseProfileNameError::TooLong);
        }
        for c in s.chars() {
            if c.is_whitespace() {
                return Err(ParseProfileNameError::Whitespace);
            }
            if c.is_control() {
                return Err(ParseProfileNameError::Control);
            }
            if is_format_char(c) {
                return Err(ParseProfileNameError::Format);
            }
        }
        Ok(Self(s.to_string()))
    }
}

impl TryFrom<String> for ProfileName {
    type Error = ParseProfileNameError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        value.parse()
    }
}

impl fmt::Display for ProfileName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Whether `c` is disallowed in a [`ProfileName`]: whitespace, a Unicode
/// control character (`Cc`), or a Unicode format character (`Cf`).
///
/// Single source of truth shared by [`ProfileName::from_str`] and
/// [`sanitize_for_profile_name`] so validation and derivation can never
/// diverge on which characters are rejected vs. sanitized.
fn is_disallowed_profile_char(c: char) -> bool {
    c.is_whitespace() || c.is_control() || is_format_char(c)
}

/// Whether `c` belongs to Unicode General Category `Cf` (Format).
///
/// `char::is_control()` covers only `Cc`; format characters such as
/// zero-width space (U+200B), word joiner (U+2060), the byte-order mark
/// (U+FEFF), and bidi-override controls (e.g. U+202E) are a distinct
/// category that must be checked separately. The standard library exposes
/// no `Cf` classifier and this codebase adds no new dependency for it, so
/// the category is encoded here as explicit, stable code-point ranges
/// (Unicode's `Cf` set changes only by rare, additive assignment).
fn is_format_char(c: char) -> bool {
    matches!(c,
        '\u{00AD}'
        | '\u{0600}'..='\u{0605}'
        | '\u{061C}'
        | '\u{06DD}'
        | '\u{070F}'
        | '\u{0890}'..='\u{0891}'
        | '\u{08E2}'
        | '\u{180E}'
        | '\u{200B}'..='\u{200F}'
        | '\u{202A}'..='\u{202E}'
        | '\u{2060}'..='\u{2064}'
        | '\u{2066}'..='\u{206F}'
        | '\u{FEFF}'
        | '\u{FFF9}'..='\u{FFFB}'
        | '\u{110BD}'
        | '\u{110CD}'
        | '\u{13430}'..='\u{13438}'
        | '\u{1BCA0}'..='\u{1BCA3}'
        | '\u{1D173}'..='\u{1D17A}'
        | '\u{E0001}'
        | '\u{E0020}'..='\u{E007F}'
    )
}

/// Replace every char [`is_disallowed_profile_char`] would reject with `_`.
/// Total: never fails, never shrinks the char count.
fn sanitize_for_profile_name(s: &str) -> String {
    s.chars()
        .map(|c| {
            if is_disallowed_profile_char(c) {
                '_'
            } else {
                c
            }
        })
        .collect()
}

// ---------------------------------------------------------------------
// Global-argument provenance
// ---------------------------------------------------------------------

/// Where a global CLI value (`--server`, `--token`, `--profile`) came from.
///
/// Distinguishing `Flag` from `Env` lets a rejection or a parse error name
/// the concrete source (`--profile` flag vs `UPTRAKIT_PROFILE` env var)
/// instead of speaking generically about "the value". `Absent` covers both
/// "never supplied" and clap's own default value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArgOrigin {
    /// Supplied via an explicit command-line flag.
    Flag,
    /// Supplied via the corresponding environment variable.
    Env,
    /// Not supplied at all.
    Absent,
}

/// Provenance bundle for the three cross-cutting global CLI values.
///
/// Copied wholesale into `CliContext` and every subcommand `Params` struct
/// that flattens it, alongside the values themselves — the resolver cannot
/// re-derive origin from the value alone, since a flag and its equivalent
/// env var may carry the identical string.
#[derive(Debug, Clone, Copy)]
pub struct GlobalOrigins {
    /// Where the global `--server` value came from.
    pub server: ArgOrigin,
    /// Where the global `--token` value came from.
    pub token: ArgOrigin,
    /// Where the global `--profile` value came from.
    pub profile: ArgOrigin,
}

/// Error returned by [`parse_profile_selection`] when the selected profile
/// name is malformed, naming the concrete source it came from.
#[derive(Debug, thiserror::Error)]
pub enum ParseProfileSelectionError {
    /// The `--profile` flag's value failed [`ProfileName`] validation.
    #[error("invalid --profile value: {0}")]
    Flag(#[source] ParseProfileNameError),
    /// The `UPTRAKIT_PROFILE` environment variable's value failed
    /// [`ProfileName`] validation.
    #[error("invalid UPTRAKIT_PROFILE value: {0}")]
    Env(#[source] ParseProfileNameError),
}

/// Parse a raw `--profile`/`UPTRAKIT_PROFILE` selection into a [`ProfileName`]
/// at the point of consumption.
///
/// Parsing is deliberately deferred to this call — never done at clap
/// parse-time — because an `Absent` origin (or a `None` raw value) must
/// never fail, and a caller that does not honor the env-sourced value (the
/// login target, the Server-wins CA-verb branch) can simply not call this
/// for that origin and treat the raw string as "ignored" instead. When
/// `origin` is [`ArgOrigin::Absent`] this always returns `Ok(None)`,
/// regardless of `raw`.
pub fn parse_profile_selection(
    raw: Option<&str>,
    origin: ArgOrigin,
) -> Result<Option<ProfileName>, ParseProfileSelectionError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    match origin {
        ArgOrigin::Absent => Ok(None),
        ArgOrigin::Flag => ProfileName::from_str(raw)
            .map(Some)
            .map_err(ParseProfileSelectionError::Flag),
        ArgOrigin::Env => ProfileName::from_str(raw)
            .map(Some)
            .map_err(ParseProfileSelectionError::Env),
    }
}

// ---------------------------------------------------------------------
// Server-URL capture gate
// ---------------------------------------------------------------------

/// Where a candidate server URL came from, for error attribution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerUrlSource {
    /// A `--server` (or similar) CLI flag.
    Flag,
    /// An environment variable.
    Env,
    /// An interactive prompt.
    Prompt,
    /// Zeroconf/mDNS discovery.
    Discovery,
}

impl fmt::Display for ServerUrlSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let label = match self {
            Self::Flag => "flag-supplied",
            Self::Env => "environment-variable",
            Self::Prompt => "prompt-entered",
            Self::Discovery => "discovered",
        };
        f.write_str(label)
    }
}

/// Error returned when a candidate server URL fails the capture gate.
#[derive(Debug, thiserror::Error)]
pub enum InvalidServerUrl {
    /// The value is not a syntactically valid URL.
    ///
    /// The raw input is deliberately omitted from the message: an
    /// unparseable string can still carry userinfo (e.g. a mistyped
    /// `https://user:pw@ho st/`), so echoing it would surface a password.
    /// The `url`-crate `reason` is structural and never echoes the input.
    #[error("{origin} server URL could not be parsed: {reason}")]
    ParseError {
        origin: ServerUrlSource,
        reason: String,
    },
    /// The scheme is not `http` or `https`.
    #[error("{origin} server URL must use http or https, got scheme '{scheme}'")]
    InvalidScheme {
        origin: ServerUrlSource,
        scheme: String,
    },
    /// The URL has no host component.
    #[error("{origin} server URL has no host")]
    MissingHost { origin: ServerUrlSource },
    /// The URL carries userinfo (username and/or password).
    #[error("{origin} server URL must not contain a username or password")]
    UserInfo { origin: ServerUrlSource },
    /// The URL carries a query string.
    #[error("{origin} server URL must not contain a query string")]
    Query { origin: ServerUrlSource },
    /// The URL carries a fragment.
    #[error("{origin} server URL must not contain a fragment")]
    Fragment { origin: ServerUrlSource },
}

/// Validate and canonicalize a candidate server URL.
///
/// Requires an `http`/`https` scheme, a present host, empty userinfo, no
/// query string, and no fragment. Returns the URL's canonical serialization
/// with any trailing `/` trimmed (so `https://host:443` and `https://host/`
/// both normalize to `https://host`, since `443` is the scheme-default port
/// url's serializer already omits).
pub fn capture_server_url(raw: &str, origin: ServerUrlSource) -> Result<String, InvalidServerUrl> {
    let trimmed = raw.trim();
    let parsed = Url::parse(trimmed).map_err(|e| InvalidServerUrl::ParseError {
        origin,
        reason: e.to_string(),
    })?;

    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err(InvalidServerUrl::InvalidScheme {
            origin,
            scheme: parsed.scheme().to_string(),
        });
    }
    if parsed.host().is_none() {
        return Err(InvalidServerUrl::MissingHost { origin });
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(InvalidServerUrl::UserInfo { origin });
    }
    if parsed.query().is_some() {
        return Err(InvalidServerUrl::Query { origin });
    }
    if parsed.fragment().is_some() {
        return Err(InvalidServerUrl::Fragment { origin });
    }

    let mut canonical = parsed.to_string();
    if canonical.ends_with('/') {
        canonical.pop();
    }
    Ok(canonical)
}

// ---------------------------------------------------------------------
// Name derivation
// ---------------------------------------------------------------------

fn render_host_port(host: &str, port: Option<u16>) -> String {
    match port {
        Some(p) => format!("{host}:{p}"),
        None => host.to_string(),
    }
}

fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    uptrakit_shared_types::hex::encode(hasher.finalize())
}

/// Derive the default profile name for an identity: `<canonical-email>@<host>`,
/// with `:<port>` appended when `port` is an explicit (non-scheme-default)
/// port.
///
/// `host` should already be rendered the way it must appear in the name
/// (IPv6 addresses bracketed, IDN hosts as punycode/ASCII) — typically via
/// `url::Host`'s `Display` impl on the value returned by [`Url::host`] of a
/// URL already validated by [`capture_server_url`].
///
/// Total over any `canonical_email` a `uptrakit_shared_types::MaskedEmail`
/// admits: every disallowed character is sanitized to `_` before the
/// [`MAX_PROFILE_NAME_LEN`] rule is applied, and an over-length result is
/// truncated with a stable content-hash suffix rather than rejected.
pub fn derive_default_profile_name(
    canonical_email: &str,
    host: &str,
    port: Option<u16>,
) -> ProfileName {
    let rendered_host = render_host_port(host, port);
    let base = format!("{canonical_email}@{rendered_host}");
    let sanitized = sanitize_for_profile_name(&base);

    if sanitized.chars().count() <= MAX_PROFILE_NAME_LEN {
        return ProfileName::from_sanitized(sanitized);
    }

    // Stable: hashes the full (untruncated) sanitized name, so the same
    // identity always derives the same suffix.
    let digest = sha256_hex(sanitized.as_bytes());
    let suffix_digits: String = digest.chars().take(DEFAULT_NAME_SUFFIX_WIDTH).collect();
    let suffix = format!("-{suffix_digits}");
    let suffix_len = suffix.chars().count();
    let base_budget = MAX_PROFILE_NAME_LEN.saturating_sub(suffix_len);
    let truncated_base: String = sanitized.chars().take(base_budget).collect();
    ProfileName::from_sanitized(format!("{truncated_base}{suffix}"))
}

/// Error returned when [`derive_host_form_name`] cannot find a unique
/// host-form name at any suffix width.
#[derive(Debug, thiserror::Error)]
pub enum PinOnlyNamingError {
    /// Every suffix width up to the full SHA-256 digest collided with an
    /// existing key in one of the two profile-store files.
    #[error(
        "cannot derive a unique host-form profile name for '{host}': every suffix width \
         collides with an existing key (last tried: '{colliding_key}'); run \
         `uptrakit auth remove {colliding_key}` to free it"
    )]
    Exhausted {
        host: String,
        colliding_key: ProfileName,
    },
}

/// Build the host-form candidate `<sanitized_base><-suffix_digits>`, where
/// `sanitized_base` is truncated (at a codepoint boundary) just enough to
/// keep the total at or under [`MAX_PROFILE_NAME_LEN`] chars.
fn host_form_suffixed_candidate(sanitized_base: &str, digest: &str, width: usize) -> ProfileName {
    let suffix_digits: String = digest.chars().take(width).collect();
    let suffix = format!("-{suffix_digits}");
    let suffix_len = suffix.chars().count();
    let base_budget = MAX_PROFILE_NAME_LEN.saturating_sub(suffix_len);
    let truncated_base: String = sanitized_base.chars().take(base_budget).collect();
    ProfileName::from_sanitized(format!("{truncated_base}{suffix}"))
}

/// Derive a pin-only host-form profile name: `<host>[:<port>]`, suffixed
/// with a hash of `normalized_server_url` only when needed to stay unique.
///
/// `config_keys` and `credential_keys` are the current key sets of the two
/// profile-store files; the result never collides with either. The suffix
/// hash input is always `normalized_server_url` (never the candidate name
/// itself), so two Controllers sharing a host but living at different
/// servers get distinct suffixes. `extra_collision`, when set, is treated as
/// an additional occupied name — the degradation path used when a caller is
/// renaming a profile and must avoid landing on the name of the profile
/// being removed.
///
/// Suffix width starts at 6 hex digits and widens up to the full 64-digit
/// SHA-256 digest if narrower widths keep colliding; exactly one suffix is
/// ever appended (an over-length base is truncated to make room for it, and
/// widening a suffix never re-adds a second one). Returns
/// [`PinOnlyNamingError::Exhausted`] if every width collides.
pub fn derive_host_form_name(
    config_keys: &BTreeSet<ProfileName>,
    credential_keys: &BTreeSet<ProfileName>,
    host: &str,
    port: Option<u16>,
    normalized_server_url: &str,
    extra_collision: Option<&ProfileName>,
) -> Result<ProfileName, PinOnlyNamingError> {
    let rendered = render_host_port(host, port);
    let sanitized = sanitize_for_profile_name(&rendered);

    let collides = |candidate: &ProfileName| -> bool {
        config_keys.contains(candidate)
            || credential_keys.contains(candidate)
            || extra_collision == Some(candidate)
    };

    if sanitized.chars().count() <= MAX_PROFILE_NAME_LEN {
        let candidate = ProfileName::from_sanitized(sanitized.clone());
        if !collides(&candidate) {
            return Ok(candidate);
        }
    }

    let digest = sha256_hex(normalized_server_url.as_bytes());

    for width in MIN_HOST_SUFFIX_WIDTH..=MAX_HOST_SUFFIX_WIDTH {
        let candidate = host_form_suffixed_candidate(&sanitized, &digest, width);
        if !collides(&candidate) {
            return Ok(candidate);
        }
    }

    let colliding_key = host_form_suffixed_candidate(&sanitized, &digest, MAX_HOST_SUFFIX_WIDTH);
    Err(PinOnlyNamingError::Exhausted {
        host: host.to_string(),
        colliding_key,
    })
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::assertions_on_result_states,
        reason = "test assertions — is_ok/is_err provides readable failure messages"
    )]
    use super::*;
    use uptrakit_shared_types::MaskedEmail;

    // -- ProfileName::from_str -------------------------------------------

    #[test]
    fn from_str_accepts_valid_name() {
        let name: ProfileName = "alice@example.com".parse().expect("valid");
        assert_eq!(name.as_str(), "alice@example.com");
    }

    #[test]
    fn from_str_rejects_empty() {
        assert_eq!("".parse::<ProfileName>(), Err(ParseProfileNameError::Empty));
    }

    #[test]
    fn from_str_rejects_too_long() {
        let too_long = "a".repeat(MAX_PROFILE_NAME_LEN + 1);
        assert_eq!(
            too_long.parse::<ProfileName>(),
            Err(ParseProfileNameError::TooLong)
        );
    }

    #[test]
    fn from_str_accepts_exactly_max_len() {
        let exact = "a".repeat(MAX_PROFILE_NAME_LEN);
        assert!(exact.parse::<ProfileName>().is_ok());
    }

    #[test]
    fn from_str_rejects_whitespace() {
        assert_eq!(
            "alice example".parse::<ProfileName>(),
            Err(ParseProfileNameError::Whitespace)
        );
    }

    #[test]
    fn from_str_rejects_control_char() {
        let s = format!("alice{}", '\u{0007}');
        assert_eq!(
            s.parse::<ProfileName>(),
            Err(ParseProfileNameError::Control)
        );
    }

    #[test]
    fn from_str_rejects_zero_width_space() {
        let s = format!("alice{}bob", '\u{200B}');
        assert_eq!(s.parse::<ProfileName>(), Err(ParseProfileNameError::Format));
    }

    #[test]
    fn from_str_rejects_word_joiner() {
        let s = format!("alice{}bob", '\u{2060}');
        assert_eq!(s.parse::<ProfileName>(), Err(ParseProfileNameError::Format));
    }

    #[test]
    fn from_str_rejects_bom() {
        let s = format!("alice{}bob", '\u{FEFF}');
        assert_eq!(s.parse::<ProfileName>(), Err(ParseProfileNameError::Format));
    }

    #[test]
    fn from_str_rejects_rtl_override() {
        let s = format!("alice{}bob", '\u{202E}');
        assert_eq!(s.parse::<ProfileName>(), Err(ParseProfileNameError::Format));
    }

    #[test]
    fn serde_deserialize_rejects_smuggled_invalid_name() {
        let json = format!("\"alice{}bob\"", '\u{200B}');
        let result: Result<ProfileName, _> = serde_json::from_str(&json);
        assert!(result.is_err());
    }

    #[test]
    fn serde_deserialize_accepts_valid_name() {
        // The custom `TryFrom<String>` validator must accept a well-formed
        // name; the reject path is covered by
        // `serde_deserialize_rejects_smuggled_invalid_name`.
        let recovered: ProfileName =
            serde_json::from_str("\"alice@example.com\"").expect("deserialize");
        assert_eq!(
            recovered,
            "alice@example.com".parse::<ProfileName>().expect("valid")
        );
    }

    // -- derive_default_profile_name --------------------------------------

    #[test]
    fn derive_default_no_port_omits_colon() {
        let name = derive_default_profile_name("alice@example.com", "controller.example.com", None);
        assert_eq!(name.as_str(), "alice@example.com@controller.example.com");
    }

    #[test]
    fn derive_default_explicit_port_is_appended() {
        let name =
            derive_default_profile_name("alice@example.com", "controller.example.com", Some(8443));
        assert_eq!(
            name.as_str(),
            "alice@example.com@controller.example.com:8443"
        );
    }

    #[test]
    fn derive_default_name_has_two_at_signs_and_is_valid() {
        let name = derive_default_profile_name("alice@example.com", "host.example.com", None);
        assert_eq!(name.as_str().matches('@').count(), 2);
        assert!(name.as_str().parse::<ProfileName>().is_ok());
    }

    #[test]
    fn derive_default_ipv6_host_is_bracketed() {
        let url: Url = "https://[::1]:9443/".parse().expect("valid url");
        let host = url.host().expect("host").to_string();
        let port = url.port();
        let name = derive_default_profile_name("alice@example.com", &host, port);
        assert!(name.as_str().contains("[::1]"));
        assert!(name.as_str().ends_with(":9443"));
    }

    #[test]
    fn derive_default_over_length_gets_stable_hash_suffix() {
        let long_email = format!("{}@example.com", "a".repeat(200));
        let first = derive_default_profile_name(&long_email, "controller.example.com", None);
        let second = derive_default_profile_name(&long_email, "controller.example.com", None);
        assert_eq!(first, second, "same input must derive the same suffix");
        assert!(first.as_str().chars().count() <= MAX_PROFILE_NAME_LEN);

        let (_, suffix) = first.as_str().rsplit_once('-').expect("suffix present");
        assert_eq!(suffix.chars().count(), DEFAULT_NAME_SUFFIX_WIDTH);
        assert!(
            suffix
                .chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        );
    }

    #[test]
    fn derive_default_sanitizes_format_chars_in_email_to_underscore() {
        let raw = format!("ali{}ce@example.com", '\u{200B}');
        let email = MaskedEmail::from_str(&raw).expect("admitted by MaskedEmail");
        let name = derive_default_profile_name(email.expose_email(), "host.example.com", None);
        assert!(!name.as_str().contains('\u{200B}'));
        assert!(name.as_str().contains('_'));
        assert!(name.as_str().parse::<ProfileName>().is_ok());
    }

    #[test]
    fn derive_default_is_total_over_representative_masked_emails() {
        let raw_inputs = [
            "alice@example.com",
            "Alice.Johnson+tag@Example.ORG",
            "  spaced@example.com  ",
            "ÜSER@example.com",
            "a@b.c",
        ];
        for raw in raw_inputs {
            let canonical = MaskedEmail::canonical_form(raw);
            let name = derive_default_profile_name(&canonical, "host.example.com", None);
            // Never empty, never over the limit, and always re-parses.
            assert!(!name.as_str().is_empty());
            assert!(name.as_str().chars().count() <= MAX_PROFILE_NAME_LEN);
            assert!(
                name.as_str().parse::<ProfileName>().is_ok(),
                "derived name '{}' must itself be a valid ProfileName",
                name.as_str()
            );
        }
    }

    // -- capture_server_url -------------------------------------------------

    #[test]
    fn capture_localhost_colon_port_rejected_at_scheme() {
        let err =
            capture_server_url("localhost:8443", ServerUrlSource::Env).expect_err("must reject");
        assert!(matches!(
            err,
            InvalidServerUrl::InvalidScheme {
                origin: ServerUrlSource::Env,
                ..
            }
        ));
    }

    #[test]
    fn capture_rejects_userinfo_naming_reason_and_source() {
        let err = capture_server_url("https://user:pw@host/", ServerUrlSource::Flag)
            .expect_err("must reject");
        assert!(matches!(
            err,
            InvalidServerUrl::UserInfo {
                origin: ServerUrlSource::Flag
            }
        ));
    }

    #[test]
    fn capture_rejects_query_naming_reason_and_source() {
        let err = capture_server_url("https://host/?x=1", ServerUrlSource::Prompt)
            .expect_err("must reject");
        assert!(matches!(
            err,
            InvalidServerUrl::Query {
                origin: ServerUrlSource::Prompt
            }
        ));
    }

    #[test]
    fn capture_rejects_fragment_naming_reason_and_source() {
        let err = capture_server_url("https://host/#frag", ServerUrlSource::Discovery)
            .expect_err("must reject");
        assert!(matches!(
            err,
            InvalidServerUrl::Fragment {
                origin: ServerUrlSource::Discovery
            }
        ));
    }

    #[test]
    fn capture_rejects_non_http_scheme() {
        let err =
            capture_server_url("ftp://host/", ServerUrlSource::Flag).expect_err("must reject");
        assert!(matches!(err, InvalidServerUrl::InvalidScheme { .. }));
    }

    #[test]
    fn capture_trailing_slash_and_default_port_normalize_identically() {
        let a = capture_server_url("https://host/", ServerUrlSource::Flag).expect("valid");
        let b = capture_server_url("https://host:443", ServerUrlSource::Flag).expect("valid");
        assert_eq!(a, "https://host");
        assert_eq!(a, b);
    }

    #[test]
    fn capture_accepts_valid_url_with_explicit_non_default_port() {
        let a = capture_server_url("https://host:8443/", ServerUrlSource::Flag).expect("valid");
        assert_eq!(a, "https://host:8443");
    }

    // -- derive_host_form_name -----------------------------------------------

    #[test]
    fn host_form_bare_name_when_no_collision() {
        let config_keys = BTreeSet::new();
        let credential_keys = BTreeSet::new();
        let name = derive_host_form_name(
            &config_keys,
            &credential_keys,
            "host.example.com",
            None,
            "https://server-a",
            None,
        )
        .expect("no collision");
        assert_eq!(name.as_str(), "host.example.com");
    }

    #[test]
    fn host_form_bare_name_with_port() {
        let config_keys = BTreeSet::new();
        let credential_keys = BTreeSet::new();
        let name = derive_host_form_name(
            &config_keys,
            &credential_keys,
            "host.example.com",
            Some(8443),
            "https://server-a",
            None,
        )
        .expect("no collision");
        assert_eq!(name.as_str(), "host.example.com:8443");
    }

    #[test]
    fn host_form_suffix_derives_from_server_not_name() {
        let mut config_keys = BTreeSet::new();
        let credential_keys = BTreeSet::new();
        let host = "example.com";

        // First controller at this host: plain form is free.
        let first = derive_host_form_name(
            &config_keys,
            &credential_keys,
            host,
            None,
            "https://server-a",
            None,
        )
        .expect("first succeeds");
        assert_eq!(first.as_str(), "example.com");
        config_keys.insert(first);

        // Second controller, same host, different server: plain form now
        // collides, so it gets suffixed.
        let second = derive_host_form_name(
            &config_keys,
            &credential_keys,
            host,
            None,
            "https://server-b",
            None,
        )
        .expect("second succeeds");
        assert_ne!(second.as_str(), "example.com");
        assert!(second.as_str().starts_with("example.com-"));
        config_keys.insert(second.clone());

        // Third controller, same host, yet another server: distinct suffix
        // from the second (suffix comes from the server, not the name).
        let third = derive_host_form_name(
            &config_keys,
            &credential_keys,
            host,
            None,
            "https://server-c",
            None,
        )
        .expect("third succeeds");
        assert!(third.as_str().starts_with("example.com-"));
        assert_ne!(third, second);
    }

    #[test]
    fn host_form_credential_key_collision_also_forces_suffix() {
        let config_keys = BTreeSet::new();
        let mut credential_keys = BTreeSet::new();
        let bare: ProfileName = "example.com".parse().expect("valid");
        credential_keys.insert(bare);

        let name = derive_host_form_name(
            &config_keys,
            &credential_keys,
            "example.com",
            None,
            "https://server-a",
            None,
        )
        .expect("suffixed");
        assert_ne!(name.as_str(), "example.com");
    }

    #[test]
    fn host_form_extra_collision_forces_suffix() {
        let config_keys = BTreeSet::new();
        let credential_keys = BTreeSet::new();
        let removed: ProfileName = "example.com".parse().expect("valid");

        let name = derive_host_form_name(
            &config_keys,
            &credential_keys,
            "example.com",
            None,
            "https://server-a",
            Some(&removed),
        )
        .expect("suffixed");
        assert_ne!(name, removed);
    }

    /// The widened name must be free in `credentials.json` too: an orphaned
    /// credential under the short suffix must not be taken over.
    #[test]
    fn host_form_width_six_collision_with_a_credential_key_widens_suffix() {
        let host = "example.com";
        let server = "https://server-x";
        let digest = sha256_hex(server.as_bytes());
        let suffixed = |width: usize| -> ProfileName {
            let suffix: String = digest.chars().take(width).collect();
            format!("{host}-{suffix}").parse().expect("valid")
        };
        let credential_keys: BTreeSet<ProfileName> = [
            host.parse().expect("valid"),
            suffixed(MIN_HOST_SUFFIX_WIDTH),
        ]
        .into();

        let result =
            derive_host_form_name(&BTreeSet::new(), &credential_keys, host, None, server, None)
                .expect("widened");
        assert_eq!(result, suffixed(MIN_HOST_SUFFIX_WIDTH + 1));
    }

    #[test]
    fn host_form_width_six_collision_widens_suffix() {
        let host = "example.com";
        let server = "https://server-x";
        let digest = sha256_hex(server.as_bytes());
        let width_six_suffix: String = digest.chars().take(MIN_HOST_SUFFIX_WIDTH).collect();
        let colliding: ProfileName = format!("{host}-{width_six_suffix}").parse().expect("valid");
        let bare: ProfileName = host.parse().expect("valid");

        let mut config_keys = BTreeSet::new();
        config_keys.insert(bare);
        config_keys.insert(colliding.clone());
        let credential_keys = BTreeSet::new();

        let result =
            derive_host_form_name(&config_keys, &credential_keys, host, None, server, None)
                .expect("widened");
        assert_ne!(result, colliding);
        assert!(result.as_str().starts_with("example.com-"));
        let result_suffix_len = result.as_str().chars().count() - "example.com-".chars().count();
        assert!(
            result_suffix_len > width_six_suffix.chars().count(),
            "expected a wider suffix than the colliding width-6 one"
        );
    }

    #[test]
    fn host_form_all_widths_exhausted_returns_typed_error() {
        let host = "example.com";
        let server = "https://server-y";
        let digest = sha256_hex(server.as_bytes());

        let mut config_keys = BTreeSet::new();
        let bare: ProfileName = host.parse().expect("valid");
        config_keys.insert(bare);
        for width in MIN_HOST_SUFFIX_WIDTH..=MAX_HOST_SUFFIX_WIDTH {
            let suffix_digits: String = digest.chars().take(width).collect();
            let candidate: ProfileName = format!("{host}-{suffix_digits}").parse().expect("valid");
            config_keys.insert(candidate);
        }
        let credential_keys = BTreeSet::new();

        let err = derive_host_form_name(&config_keys, &credential_keys, host, None, server, None)
            .expect_err("exhausted");
        assert!(matches!(err, PinOnlyNamingError::Exhausted { .. }));
    }

    #[test]
    fn host_form_over_length_and_colliding_gets_exactly_one_suffix_within_limit() {
        let host = "h".repeat(200);
        let server = "https://server-z";
        let digest = sha256_hex(server.as_bytes());

        // Pre-occupy the width-6 suffixed candidate to force widening too.
        let width6_suffix: String = digest.chars().take(MIN_HOST_SUFFIX_WIDTH).collect();
        let width6_full_suffix = format!("-{width6_suffix}");
        let base_budget = MAX_PROFILE_NAME_LEN - width6_full_suffix.chars().count();
        let truncated_base: String = host.chars().take(base_budget).collect();
        let colliding: ProfileName = format!("{truncated_base}{width6_full_suffix}")
            .parse()
            .expect("valid");

        let mut config_keys = BTreeSet::new();
        config_keys.insert(colliding);
        let credential_keys = BTreeSet::new();

        let result =
            derive_host_form_name(&config_keys, &credential_keys, &host, None, server, None)
                .expect("suffixed");
        assert!(result.as_str().chars().count() <= MAX_PROFILE_NAME_LEN);
        assert_eq!(
            result.as_str().matches('-').count(),
            1,
            "exactly one suffix, never stacked"
        );
    }

    // -- parse_profile_selection ---------------------------------------------

    #[test]
    fn parse_profile_selection_absent_is_ok_none() {
        assert!(
            parse_profile_selection(None, ArgOrigin::Absent)
                .expect("never fails")
                .is_none()
        );
        // Even a raw value is ignored when the origin claims absence.
        assert!(
            parse_profile_selection(Some("whatever"), ArgOrigin::Absent)
                .expect("never fails")
                .is_none()
        );
    }

    #[test]
    fn parse_profile_selection_none_raw_is_ok_none() {
        assert!(
            parse_profile_selection(None, ArgOrigin::Flag)
                .expect("never fails")
                .is_none()
        );
        assert!(
            parse_profile_selection(None, ArgOrigin::Env)
                .expect("never fails")
                .is_none()
        );
    }

    #[test]
    fn parse_profile_selection_valid_name_from_flag() {
        let name = parse_profile_selection(Some("prod"), ArgOrigin::Flag)
            .expect("valid name")
            .expect("present");
        assert_eq!(name.as_str(), "prod");
    }

    #[test]
    fn parse_profile_selection_valid_name_from_env() {
        let name = parse_profile_selection(Some("prod"), ArgOrigin::Env)
            .expect("valid name")
            .expect("present");
        assert_eq!(name.as_str(), "prod");
    }

    #[test]
    fn parse_profile_selection_flag_error_names_flag() {
        let err = parse_profile_selection(Some(""), ArgOrigin::Flag).expect_err("empty invalid");
        assert!(matches!(err, ParseProfileSelectionError::Flag(_)));
        assert!(err.to_string().contains("--profile"));
    }

    #[test]
    fn parse_profile_selection_env_error_names_env() {
        let err = parse_profile_selection(Some(""), ArgOrigin::Env).expect_err("empty invalid");
        assert!(matches!(err, ParseProfileSelectionError::Env(_)));
        assert!(err.to_string().contains("UPTRAKIT_PROFILE"));
    }
}

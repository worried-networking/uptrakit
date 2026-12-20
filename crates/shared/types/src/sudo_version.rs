//! Sudo version parsing for the sudoers `TIMEOUT=` capability gate.

use std::str::FromStr;

use thiserror::Error;

/// Minimum sudo version supporting per-`Cmnd_Spec` `TIMEOUT=` (sudoers(5)
/// added command timeouts in 1.8.20).
pub const SUDO_TIMEOUT_MIN: SudoVersion = SudoVersion {
    major: 1,
    minor: 8,
    patch: 20,
};

/// Parsed sudo version triple. Patchlevel suffixes (`1.9.13p3`) are ignored —
/// only the dotted numeric triple orders.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct SudoVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl SudoVersion {
    /// The version `major.minor.patch`.
    pub const fn new(major: u32, minor: u32, patch: u32) -> Self {
        Self {
            major,
            minor,
            patch,
        }
    }
}

/// Error parsing a [`SudoVersion`] from `sudo -V` output.
#[derive(Debug, Error)]
#[error("unparseable sudo version: {0}")]
pub struct ParseSudoVersionError(String);

impl FromStr for SudoVersion {
    type Err = ParseSudoVersionError;

    /// Accepts a bare `1.9.13p3` triple or a full `sudo -V` first line
    /// (`Sudo version 1.9.13p3`): the first whitespace-separated token that
    /// starts with a digit is the version.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let token = s
            .split_whitespace()
            .find(|tok| tok.starts_with(|c: char| c.is_ascii_digit()))
            .ok_or_else(|| ParseSudoVersionError(s.to_string()))?;
        let numeric: String = token
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .collect();
        let mut nums = numeric.split('.').map(str::parse::<u32>);
        let major = nums
            .next()
            .and_then(Result::ok)
            .ok_or_else(|| ParseSudoVersionError(s.to_string()))?;
        let minor = nums.next().and_then(Result::ok).unwrap_or(0);
        let patch = nums.next().and_then(Result::ok).unwrap_or(0);
        Ok(Self {
            major,
            minor,
            patch,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sudo_v_first_line_and_orders_against_gate() {
        let cases = [
            ("Sudo version 1.9.13p3", true),
            ("Sudo version 1.8.20", true),
            ("Sudo version 1.8.19p2", false),
            ("1.8.21", true),
            ("Sudo version 2.0", true),
        ];
        for (line, supported) in cases {
            let v: SudoVersion = line.parse().expect("parses");
            assert_eq!(v >= SUDO_TIMEOUT_MIN, supported, "line: {line}");
        }
        // .unwrap_err(), not assert!(…is_err()): assertions_on_result_states
        // is deny workspace-wide; unwrap is allowed in tests (clippy.toml).
        "Sudo version".parse::<SudoVersion>().unwrap_err();
        "garbage".parse::<SudoVersion>().unwrap_err();
    }

    #[test]
    fn parsed_components_match_the_dotted_triple() {
        let v: SudoVersion = "Sudo version 1.9.13p3".parse().expect("parses");
        assert_eq!(v, SudoVersion::new(1, 9, 13));
        let short: SudoVersion = "2.0".parse().expect("parses");
        assert_eq!(short, SudoVersion::new(2, 0, 0));
    }

    #[test]
    fn major_only_version_defaults_minor_and_patch_to_zero() {
        let v: SudoVersion = "Sudo version 2".parse().expect("parses");
        assert_eq!(v, SudoVersion::new(2, 0, 0));
    }

    #[test]
    fn error_carries_the_rejected_input() {
        // No digit-led token at all.
        let err = "Sudo version".parse::<SudoVersion>().unwrap_err();
        assert_eq!(err.0, "Sudo version");
        // Digit-led token whose major overflows u32.
        let err = "Sudo version 99999999999"
            .parse::<SudoVersion>()
            .unwrap_err();
        assert_eq!(err.0, "Sudo version 99999999999");
        // The message must carry the payload, so an operator sees what was rejected.
        assert!(
            err.to_string().contains("Sudo version 99999999999"),
            "{err}"
        );
    }
}

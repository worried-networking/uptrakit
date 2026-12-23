//! Decides, from the output of `sudo -n -l`, whether sudo permits a declared
//! command to the agent.
//!
//! The rules are those of sudoers(5): the last matching entry wins, and the
//! arguments of an entry are a wildcard pattern. A declared command has a
//! pattern as well (`apt-get update *`), so this module compares two patterns
//! and not a pattern with a text. A part that it cannot evaluate (a regular
//! expression, a digest, a character class name) never proves a grant, and it
//! counts when it takes a permission away.

use std::collections::BTreeSet;
use std::str::FromStr;
use std::time::Duration;

/// What the live grants say about one declared command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GrantDecision {
    /// sudo runs the command as declared.
    Granted,
    /// sudo runs the command, but without the declared `TIMEOUT=`.
    WithoutTimeout,
    /// sudo refuses the command, or a part of its declared arguments.
    Refused,
}

/// What the agent needs from a grant for one declared command.
#[derive(Debug, Clone, Copy)]
pub(crate) struct DeclaredCommand<'a> {
    /// The command as `bootstrap-host` writes it: path, arguments, escapes.
    pub(crate) spec: &'a str,
    /// The agent sets inline environment variables, which need `SETENV:`.
    pub(crate) needs_setenv: bool,
    /// The declared `TIMEOUT=`, when the host's sudo supports it.
    pub(crate) timeout: Option<Duration>,
}

/// Runas forms of a `sudo -l` grant line that let the agent become root.
const ROOT_RUNAS_FORMS: [&str; 3] = ["(root)", "(ALL)", "(ALL : ALL)"];

/// Decide about `declared` from the `sudo -n -l` output `grants`.
///
/// The walk goes from the last entry to the first. An entry for a part of the
/// declared arguments decides only that part. The walk ends at the first entry
/// that covers all of them, or at an entry that takes a part away.
pub(crate) fn decide(grants: &str, declared: DeclaredCommand<'_>) -> GrantDecision {
    let (path, args) = split_command(declared.spec);
    let Some(wanted) = args_pattern(args) else {
        return GrantDecision::Refused;
    };
    let timeout = declared.timeout.map(|limit| limit.as_secs().to_string());
    let entries: Vec<Entry> = grants.lines().flat_map(root_entries).collect();

    let mut has_timeout = true;
    let mut decided: Vec<Glob> = Vec::new();
    for entry in entries.iter().rev() {
        let scope = entry.scope(path);
        if let Scope::Args(args) = &scope
            && (!args.overlaps(&wanted) || decided.iter().any(|later| later.contains(args)))
        {
            continue;
        }
        if matches!(scope, Scope::OtherCommand) {
            continue;
        }
        let permits =
            !entry.denied && entry.tags.nopasswd && (entry.sets_env() || !declared.needs_setenv);
        if !permits {
            return GrantDecision::Refused;
        }
        has_timeout &= timeout.is_none() || entry.tags.timeout == timeout;
        if let Scope::Args(args) = scope {
            if args.contains(&wanted) {
                return if has_timeout {
                    GrantDecision::Granted
                } else {
                    GrantDecision::WithoutTimeout
                };
            }
            decided.push(args);
        }
    }
    GrantDecision::Refused
}

/// The tags and options that hold for an entry. An entry of a list inherits
/// them from the entry before it.
#[derive(Debug, Clone, Default)]
struct Tags {
    nopasswd: bool,
    /// `None` when neither `SETENV:` nor `NOSETENV:` was given.
    setenv: Option<bool>,
    timeout: Option<String>,
}

impl Tags {
    /// Read `word`, the tags and options before a command (`NOPASSWD:`,
    /// `TIMEOUT=730,SETENV:`). `false` when the word is not one of them.
    fn read(&mut self, word: &str) -> bool {
        let is_name = |name: &str| name.bytes().all(|b| b.is_ascii_uppercase() || b == b'_');
        let is_option = |part: &str| {
            part.strip_suffix(':')
                .or_else(|| part.split_once('=').map(|(name, _)| name))
                .is_some_and(is_name)
        };
        if !word.split(',').all(is_option) {
            return false;
        }
        for part in word.split(',') {
            match part {
                "NOPASSWD:" => self.nopasswd = true,
                "PASSWD:" => self.nopasswd = false,
                "SETENV:" => self.setenv = Some(true),
                "NOSETENV:" => self.setenv = Some(false),
                _ => {
                    if let Some(limit) = part.strip_prefix("TIMEOUT=") {
                        self.timeout = Some(limit.to_owned());
                    }
                }
            }
        }
        true
    }
}

/// One command of a root grant, with the tags that hold for it.
#[derive(Debug)]
struct Entry {
    tags: Tags,
    /// The entry holds only for a binary with a given digest.
    has_digest: bool,
    denied: bool,
    command: String,
}

/// What an [`Entry`] says about the program of the declared command.
enum Scope {
    /// It is for another program.
    OtherCommand,
    /// It is for this program with these arguments.
    Args(Glob),
    /// It is for this program, but its arguments or its digest cannot be
    /// evaluated.
    Unknown,
}

impl Entry {
    /// `ALL` implies `SETENV:`, for itself and not for the next entry.
    fn sets_env(&self) -> bool {
        self.tags.setenv.unwrap_or(self.command == "ALL")
    }

    fn scope(&self, path: &str) -> Scope {
        let (program, args) = split_command(&self.command);
        let is_all = self.command == "ALL";
        match is_all
            .then_some(true)
            .or_else(|| path_matches(program, path))
        {
            Some(false) => Scope::OtherCommand,
            Some(true) if !self.has_digest => {
                args_pattern(args).map_or(Scope::Unknown, Scope::Args)
            }
            _ => Scope::Unknown,
        }
    }
}

/// Whether `word` is the digest before a command (`sha224:<digest>`).
fn is_digest(word: &str) -> bool {
    word.split_once(':')
        .is_some_and(|(name, _)| matches!(name, "sha224" | "sha256" | "sha384" | "sha512"))
}

/// The commands of a `sudo -l` grant line, in order. Empty when the runas form
/// is not one of [`ROOT_RUNAS_FORMS`]: a grant for another user, or in an
/// unknown form, is no root grant.
fn root_entries(line: &str) -> Vec<Entry> {
    let line = line.trim();
    let Some(list) = ROOT_RUNAS_FORMS
        .iter()
        .find_map(|runas| line.strip_prefix(runas))
    else {
        return Vec::new();
    };
    // sudo prints a comma inside an argument as `\,`. Hide it, so that `, `
    // only separates commands.
    let list = list.replace("\\,", "\0");
    let mut tags = Tags::default();
    let mut has_digest = false;
    let mut entries = Vec::new();
    for entry in list.split(", ") {
        let mut command = entry.trim_start();
        while let Some((word, rest)) = command.split_once(' ') {
            if is_digest(word) {
                has_digest = true;
            } else if !tags.read(word) {
                break;
            }
            command = rest.trim_start();
        }
        // One command can have a list of digests, with the same separator.
        if is_digest(command) {
            has_digest = true;
            continue;
        }
        let positive = command.strip_prefix('!');
        entries.push(Entry {
            tags: tags.clone(),
            has_digest: std::mem::take(&mut has_digest),
            denied: positive.is_some(),
            command: positive.unwrap_or(command).replace('\0', "\\,"),
        });
    }
    entries
}

/// Split a command into its path and its arguments.
fn split_command(command: &str) -> (&str, Option<&str>) {
    command
        .split_once(' ')
        .map_or((command, None), |(path, args)| (path, Some(args)))
}

/// The arguments that an entry covers: all of them when it names none, and no
/// arguments when it names `""`. `None` when the pattern cannot be evaluated.
fn args_pattern(args: Option<&str>) -> Option<Glob> {
    match args {
        None => Some(Glob::any()),
        Some("\"\"") => Some(Glob(Vec::new())),
        Some(regex) if regex.starts_with('^') => None,
        Some(args) => args.parse().ok(),
    }
}

/// Whether the path of an entry covers the program `path`. A wildcard does not
/// match a `/`, and a path that ends in `/` covers the files directly in that
/// directory. `None` when the path cannot be evaluated.
fn path_matches(pattern: &str, path: &str) -> Option<bool> {
    if pattern.starts_with('^') {
        return None;
    }
    let mut patterns: Vec<&str> = pattern.split('/').collect();
    if patterns.last() == Some(&"") {
        patterns.pop();
        patterns.push("*");
    }
    let parts: Vec<&str> = path.split('/').collect();
    if patterns.len() != parts.len() {
        return Some(false);
    }
    for (pattern, part) in patterns.iter().zip(parts) {
        let (pattern, part): (Glob, Glob) = (pattern.parse().ok()?, part.parse().ok()?);
        if !pattern.overlaps(&part) {
            return Some(false);
        }
    }
    Some(true)
}

/// One element of a wildcard pattern.
#[derive(Debug, Clone)]
enum Token {
    /// `*`
    Star,
    /// `?`
    One,
    Literal(char),
    /// `[a-z]`, or `[!a-z]` when negated.
    Set {
        negated: bool,
        ranges: Vec<(char, char)>,
    },
}

impl Token {
    fn matches(&self, c: char) -> bool {
        match self {
            Self::Star | Self::One => true,
            Self::Literal(literal) => *literal == c,
            Self::Set { negated, ranges } => {
                ranges.iter().any(|(low, high)| (*low..=*high).contains(&c)) != *negated
            }
        }
    }
}

/// A shell wildcard pattern, as fnmatch(3) reads it without `FNM_PATHNAME`:
/// a wildcard also matches a `/` and a space.
#[derive(Debug, Clone)]
struct Glob(Vec<Token>);

/// The positions that a [`Glob`] can be at after it has read some characters.
type Positions = BTreeSet<usize>;

/// Upper limit of the comparison of two patterns. The patterns of real sudoers
/// files stay far below it.
const MAX_COMPARED_STATES: usize = 1_000;

/// A set without an end or with a name such as `[:alpha:]`, or a `\` at the
/// end of the pattern.
#[derive(Debug, thiserror::Error)]
#[error("unsupported wildcard pattern: {0}")]
struct ParseGlobError(String);

impl FromStr for Glob {
    type Err = ParseGlobError;

    fn from_str(pattern: &str) -> Result<Self, Self::Err> {
        Self::tokens(pattern)
            .map(Self)
            .ok_or_else(|| ParseGlobError(pattern.to_string()))
    }
}

impl Glob {
    /// The pattern `*`.
    fn any() -> Self {
        Self(vec![Token::Star])
    }

    /// The elements of `pattern`, or `None` when it cannot be read.
    fn tokens(pattern: &str) -> Option<Vec<Token>> {
        let mut chars = pattern.chars();
        let mut tokens = Vec::new();
        while let Some(c) = chars.next() {
            tokens.push(match c {
                '*' => Token::Star,
                '?' => Token::One,
                '\\' => Token::Literal(chars.next()?),
                '[' => Self::parse_set(&mut chars)?,
                literal => Token::Literal(literal),
            });
        }
        Some(tokens)
    }

    /// Read a set after its `[`.
    fn parse_set(chars: &mut std::str::Chars<'_>) -> Option<Token> {
        let mut next = chars.next()?;
        let negated = matches!(next, '!' | '^');
        if negated {
            next = chars.next()?;
        }
        let mut ranges = Vec::new();
        loop {
            let low = match next {
                '[' => return None,
                '\\' => chars.next()?,
                c => c,
            };
            next = chars.next()?;
            let is_range = next == '-' && !chars.as_str().starts_with(']');
            if is_range {
                let high = match chars.next()? {
                    '\\' => chars.next()?,
                    c => c,
                };
                ranges.push((low, high));
                next = chars.next()?;
            } else {
                ranges.push((low, low));
            }
            if next == ']' {
                return Some(Token::Set { negated, ranges });
            }
        }
    }

    /// Whether some text matches both patterns.
    fn overlaps(&self, other: &Self) -> bool {
        self.finds_text(other, |other_matches| other_matches)
    }

    /// Whether every text that matches `other` also matches this pattern.
    fn contains(&self, other: &Self) -> bool {
        !other.finds_text(self, |self_matches| !self_matches)
    }

    /// Whether there is a text that matches this pattern and for which `wanted`
    /// accepts the match result of `other`. Reads both patterns in step over
    /// all texts. At [`MAX_COMPARED_STATES`] the answer is `true`, which makes
    /// an entry count against the grant.
    fn finds_text(&self, other: &Self, wanted: impl Fn(bool) -> bool) -> bool {
        let alphabet = self.distinct_chars(other);
        let start = (self.positions_at(0), other.positions_at(0));
        let mut seen = BTreeSet::from([start.clone()]);
        let mut open = vec![start];
        while let Some((mine, others)) = open.pop() {
            if mine.contains(&self.0.len()) && wanted(others.contains(&other.0.len())) {
                return true;
            }
            if seen.len() > MAX_COMPARED_STATES {
                return true;
            }
            for c in &alphabet {
                let next = (self.step(&mine, *c), other.step(&others, *c));
                if !next.0.is_empty() && seen.insert(next.clone()) {
                    open.push(next);
                }
            }
        }
        false
    }

    /// One character of each group that the two patterns can tell apart: the
    /// characters that they name and the neighbors of these.
    fn distinct_chars(&self, other: &Self) -> BTreeSet<char> {
        let named = self.0.iter().chain(&other.0).flat_map(|token| match token {
            Token::Star | Token::One => Vec::new(),
            Token::Literal(c) => vec![*c],
            Token::Set { ranges, .. } => ranges.iter().flat_map(|(a, b)| [*a, *b]).collect(),
        });
        named
            .chain(['x'])
            .flat_map(|c| {
                let code = u32::from(c);
                [code.checked_sub(1), Some(code), code.checked_add(1)]
            })
            .flatten()
            .filter_map(char::from_u32)
            .collect()
    }

    /// `position` and the positions behind it that a `*` reaches with no
    /// character.
    fn positions_at(&self, position: usize) -> Positions {
        let stars = self
            .0
            .iter()
            .skip(position)
            .take_while(|token| matches!(token, Token::Star))
            .count();
        (position..=position + stars).collect()
    }

    fn step(&self, positions: &Positions, c: char) -> Positions {
        positions
            .iter()
            .filter_map(|position| Some((*position, self.0.get(*position)?)))
            .filter(|(_, token)| token.matches(c))
            .flat_map(|(position, token)| match token {
                Token::Star => self.positions_at(position),
                _ => self.positions_at(position + 1),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// sudoers writes `:`, `,` and `=` in arguments with a `\`, and the
    /// command that sudo compares has none.
    #[test]
    fn a_backslash_makes_the_next_character_literal() {
        let glob = |pattern: &str| pattern.parse::<Glob>().expect("valid");
        assert!(glob("Dir??Etc").contains(&glob(r"Dir\:\:Etc")));
        assert!(!glob(r"updat\?").overlaps(&glob("update")));
        r"update\"
            .parse::<Glob>()
            .expect_err("the last backslash escapes nothing");
    }

    /// No text matches both patterns, but the comparison has to track each
    /// position of the last 21 characters. It stops at the limit and gives the
    /// answer that counts against a grant.
    #[test]
    fn a_comparison_over_the_limit_counts_against_the_grant() {
        let ends = |c: char| {
            format!("*{c}{}", "?".repeat(20))
                .parse::<Glob>()
                .expect("valid")
        };
        assert!(ends('a').overlaps(&ends('b')));
        assert!(!ends('a').contains(&ends('a')));
    }
}

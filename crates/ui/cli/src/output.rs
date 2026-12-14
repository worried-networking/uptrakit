use crate::error::{CliError, Result};
use rootcause::prelude::*;
use serde::Serialize;
use uptrakit_build_info::BuildInfo;

/// Output format for CLI responses.
///
/// # Design note (`#[non_exhaustive]`)
///
/// `#[non_exhaustive]` is intentionally absent here. `OutputFormat` implements
/// `clap::ValueEnum`, which requires exhaustive matching inside this crate when
/// dispatching output formatting. The only consumers outside the binary are the
/// intra-workspace integration tests, which also match exhaustively. Adding
/// `#[non_exhaustive]` would break those test `match` arms without providing
/// any semver-safety benefit for a crate-internal type.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum OutputFormat {
    /// Human-readable output (default)
    #[default]
    Human,
    /// Compact JSON output
    Json,
    /// YAML output
    Yaml,
}

impl std::fmt::Display for OutputFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Human => write!(f, "human"),
            Self::Json => write!(f, "json"),
            Self::Yaml => write!(f, "yaml"),
        }
    }
}

/// Implemented by every type that can be formatted as human-readable CLI output.
///
/// Command handler functions return typed response objects. `main.rs` calls
/// [`print_output`] with the response, and the `Human` format branch delegates
/// to this method. JSON/YAML branches serialise via `serde`.
pub trait HumanOutput {
    fn to_human_string(&self) -> String;
}

impl HumanOutput for BuildInfo {
    fn to_human_string(&self) -> String {
        self.render_human()
    }
}

/// Print a typed, serializable value in the requested format to stdout.
///
/// Delegates to [`write_output`] with the locked process stdout.
pub fn print_output<T: Serialize + HumanOutput>(format: OutputFormat, value: &T) -> Result<()> {
    write_output(format, value, &mut std::io::stdout().lock())
}

/// Write a typed, serializable value in the requested format to `out`.
///
/// - `Human`: writes `value.to_human_string()` as is.
/// - `Json`: compact JSON plus a trailing newline via `serde_json`.
/// - `Yaml`: YAML via `serde_yaml_ng`, as is.
pub fn write_output<T: Serialize + HumanOutput, W: std::io::Write>(
    format: OutputFormat,
    value: &T,
    out: &mut W,
) -> Result<()> {
    match format {
        OutputFormat::Human => {
            write!(out, "{}", value.to_human_string()).context_to::<CliError>()?;
        }
        OutputFormat::Json => {
            let json = serde_json::to_string(value).context_to()?;
            writeln!(out, "{json}").context_to::<CliError>()?;
        }
        OutputFormat::Yaml => {
            let yaml = serde_yaml_ng::to_string(value).context_to::<CliError>()?;
            write!(out, "{yaml}").context_to::<CliError>()?;
        }
    }
    Ok(())
}

/// Write each notice plus a newline to `err` (the stderr stream).
pub fn emit_notices<E: std::io::Write>(notices: &[String], err: &mut E) -> Result<()> {
    for notice in notices {
        writeln!(err, "{notice}").context_to::<CliError>()?;
    }
    Ok(())
}

/// Emit a command result with stream discipline: notices go to `err`, then the
/// output document goes to `out`, so stdout carries only command output.
pub fn emit<T: Serialize + HumanOutput, O: std::io::Write, E: std::io::Write>(
    format: OutputFormat,
    value: &T,
    notices: &[String],
    out: &mut O,
    err: &mut E,
) -> Result<()> {
    emit_notices(notices, err)?;
    write_output(format, value, out)
}

/// Print a `serde_json::Value` in the requested format.
///
/// Used by the `api` command which already works with `Value`.
///
/// - `Human`: pretty-printed JSON (current behaviour).
/// - `Json`: compact JSON.
/// - `Yaml`: YAML.
pub fn print_value(format: OutputFormat, value: &serde_json::Value) -> Result<()> {
    match format {
        OutputFormat::Human => {
            let pretty = serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string());
            println!("{pretty}");
        }
        OutputFormat::Json => {
            let json = serde_json::to_string(value).context_to()?;
            println!("{json}");
        }
        OutputFormat::Yaml => {
            let yaml = serde_yaml_ng::to_string(value).context_to::<CliError>()?;
            print!("{yaml}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::assertions_on_result_states,
        reason = "test assertions — assert!(result.is_ok/is_err()) is idiomatic in tests"
    )]

    use super::*;

    #[test]
    fn default_format_is_human() {
        assert_eq!(OutputFormat::default(), OutputFormat::Human);
    }

    #[test]
    fn display_formats() {
        assert_eq!(OutputFormat::Human.to_string(), "human");
        assert_eq!(OutputFormat::Json.to_string(), "json");
        assert_eq!(OutputFormat::Yaml.to_string(), "yaml");
    }

    struct SimpleOutput {
        text: String,
    }

    impl serde::Serialize for SimpleOutput {
        fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
            s.serialize_str(&self.text)
        }
    }

    impl HumanOutput for SimpleOutput {
        fn to_human_string(&self) -> String {
            self.text.clone()
        }
    }

    #[test]
    fn print_output_human_uses_human_string() {
        let val = SimpleOutput {
            text: "Custom human output\n".to_string(),
        };
        let result = print_output(OutputFormat::Human, &val);
        assert!(result.is_ok());
    }

    #[test]
    fn print_output_json_serializes_value() {
        let val = SimpleOutput {
            text: "hello".to_string(),
        };
        let result = print_output(OutputFormat::Json, &val);
        assert!(result.is_ok());
    }

    #[test]
    fn write_output_human_is_string_as_is() {
        let val = SimpleOutput {
            text: "line\n".to_string(),
        };
        let mut out = Vec::new();
        write_output(OutputFormat::Human, &val, &mut out).expect("write");
        assert_eq!(out, b"line\n");
    }

    #[test]
    fn write_output_json_is_compact_with_newline() {
        let val = SimpleOutput {
            text: "hi".to_string(),
        };
        let mut out = Vec::new();
        write_output(OutputFormat::Json, &val, &mut out).expect("write");
        assert_eq!(out, b"\"hi\"\n");
    }

    struct TwoFields;

    impl serde::Serialize for TwoFields {
        fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
            use serde::ser::SerializeStruct as _;
            let mut st = s.serialize_struct("TwoFields", 2)?;
            st.serialize_field("a", &1)?;
            st.serialize_field("b", &[2, 3])?;
            st.end()
        }
    }

    impl HumanOutput for TwoFields {
        fn to_human_string(&self) -> String {
            String::new()
        }
    }

    #[test]
    fn write_output_json_multi_field_is_single_line() {
        let mut out = Vec::new();
        write_output(OutputFormat::Json, &TwoFields, &mut out).expect("write");
        assert_eq!(out, b"{\"a\":1,\"b\":[2,3]}\n");
    }

    #[test]
    fn emit_surfaces_notice_write_error_before_writing_output() {
        let val = SimpleOutput {
            text: "doc".to_string(),
        };
        let notices = vec!["warn".to_string()];
        let mut out = Vec::new();
        let result = emit(
            OutputFormat::Human,
            &val,
            &notices,
            &mut out,
            &mut FailingWriter,
        );
        assert!(result.is_err());
        assert!(out.is_empty());
    }

    #[test]
    fn write_output_yaml_is_yaml_document() {
        let val = SimpleOutput {
            text: "hi".to_string(),
        };
        let mut out = Vec::new();
        write_output(OutputFormat::Yaml, &val, &mut out).expect("write");
        assert_eq!(out, b"hi\n");
    }

    #[test]
    fn emit_separates_streams_and_notices_end_with_newline() {
        let val = SimpleOutput {
            text: "doc".to_string(),
        };
        let notices = vec!["warn one".to_string(), "warn two".to_string()];
        let mut out = Vec::new();
        let mut err = Vec::new();
        emit(OutputFormat::Human, &val, &notices, &mut out, &mut err).expect("emit");
        assert_eq!(out, b"doc");
        assert_eq!(err, b"warn one\nwarn two\n");
    }

    struct FailingWriter;

    impl std::io::Write for FailingWriter {
        fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("sink closed"))
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::Error::other("sink closed"))
        }
    }

    #[test]
    fn write_output_propagates_write_errors_for_every_format() {
        let val = SimpleOutput {
            text: "hi".to_string(),
        };
        for format in [OutputFormat::Human, OutputFormat::Json, OutputFormat::Yaml] {
            assert!(
                write_output(format, &val, &mut FailingWriter).is_err(),
                "{format} must surface the write error"
            );
        }
    }

    #[test]
    fn emit_notices_propagates_write_errors() {
        let notices = vec!["warn".to_string()];
        assert!(emit_notices(&notices, &mut FailingWriter).is_err());
    }
}

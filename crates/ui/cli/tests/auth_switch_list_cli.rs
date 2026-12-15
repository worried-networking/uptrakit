//! Binary-level tests for `uptrakit auth switch`, `uptrakit auth list`,
//! `uptrakit auth ca status`, `uptrakit auth ca trust` over an unreadable
//! or rotated stored pin, and the stdout/stderr stream discipline of
//! `--output`.
//!
//! The real `uptrakit` binary is spawned against a throwaway home so the
//! child resolves its config and state directories inside temp dirs and no
//! ambient environment leaks in.

#![expect(
    clippy::expect_used,
    reason = "integration test file: panics on failure are acceptable"
)]

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use serde_json::json;

const CONFIG_JSON: &str = r#"{
  "profiles": {
    "alice": {"server": "https://a.example.com", "email": "alice@e.com"},
    "bob": {"server": "https://b.example.com", "email": "bob@e.com"}
  },
  "default_profile": "alice"
}"#;

const CREDENTIALS_JSON: &str = r#"{"tokens": {"alice": {"token": "tok-alice"}}}"#;

struct Env {
    home: tempfile::TempDir,
}

impl Env {
    fn new() -> Self {
        Self {
            home: tempfile::tempdir().expect("temp home"),
        }
    }

    fn config_dir(&self) -> PathBuf {
        if cfg!(target_os = "macos") {
            self.home
                .path()
                .join("Library/Application Support/org.uptrakit.cli")
        } else {
            self.home.path().join("xdg-config/cli")
        }
    }

    fn state_dir(&self) -> PathBuf {
        if cfg!(target_os = "macos") {
            self.config_dir()
        } else {
            self.home.path().join("xdg-state/cli")
        }
    }

    fn seed(&self, config: &str, credentials: &str) {
        fs::create_dir_all(self.config_dir()).expect("config dir");
        fs::create_dir_all(self.state_dir()).expect("state dir");
        fs::write(self.config_dir().join("config.json"), config).expect("write config");
        let creds = self.state_dir().join("credentials.json");
        fs::write(&creds, credentials).expect("write credentials");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&creds, fs::Permissions::from_mode(0o600)).expect("chmod");
        }
    }

    fn default_profile(&self) -> String {
        let text = fs::read_to_string(self.config_dir().join("config.json")).expect("read config");
        let v: serde_json::Value = serde_json::from_str(&text).expect("config json");
        v.get("default_profile")
            .and_then(|d| d.as_str())
            .expect("default_profile string")
            .to_string()
    }

    /// Run with the child's stdout connected to a pipe whose read end is
    /// already closed, so the first stdout write fails with `EPIPE`.
    fn run_with_closed_stdout(&self, args: &[&str]) -> Output {
        let (reader, writer) = std::io::pipe().expect("pipe");
        drop(reader);
        Command::new(env!("CARGO_BIN_EXE_uptrakit"))
            .args(args)
            .env_clear()
            .env("HOME", self.home.path())
            .env("XDG_CONFIG_HOME", self.home.path().join("xdg-config"))
            .env("XDG_STATE_HOME", self.home.path().join("xdg-state"))
            .env("XDG_DATA_HOME", self.home.path().join("xdg-data"))
            .stdout(Stdio::from(writer))
            .stderr(Stdio::piped())
            .output()
            .expect("spawn uptrakit")
    }

    fn run(&self, args: &[&str]) -> Output {
        self.run_env(args, &[])
    }

    /// Run with extra environment variables on top of the cleared base env.
    fn run_env(&self, args: &[&str], vars: &[(&str, &str)]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_uptrakit"))
            .args(args)
            .env_clear()
            .env("HOME", self.home.path())
            .env("XDG_CONFIG_HOME", self.home.path().join("xdg-config"))
            .env("XDG_STATE_HOME", self.home.path().join("xdg-state"))
            .env("XDG_DATA_HOME", self.home.path().join("xdg-data"))
            .envs(vars.iter().copied())
            .output()
            .expect("spawn uptrakit")
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).expect("utf8")
}

fn expected_rows() -> serde_json::Value {
    json!([
        {"name": "alice", "server": "https://a.example.com", "email": "alice@e.com",
         "state": "ok", "default": true},
        {"name": "bob", "server": "https://b.example.com", "email": "bob@e.com",
         "state": "no_token", "default": false},
    ])
}

#[test]
fn auth_list_json_is_one_array_on_stdout_only() {
    let env = Env::new();
    env.seed(CONFIG_JSON, CREDENTIALS_JSON);
    let out = env.run(&["auth", "list", "--output", "json"]);
    assert!(out.status.success(), "stderr: {}", text(&out.stderr));
    let doc: serde_json::Value = serde_json::from_str(&text(&out.stdout)).expect("one document");
    assert_eq!(doc, expected_rows());
    assert_eq!(text(&out.stderr), "");
}

#[test]
fn auth_list_fails_when_stdout_write_fails() {
    let env = Env::new();
    env.seed(CONFIG_JSON, CREDENTIALS_JSON);
    let out = env.run_with_closed_stdout(&["auth", "list", "--output", "json"]);
    assert!(
        !out.status.success(),
        "a failed stdout write must not exit 0; stderr: {}",
        text(&out.stderr)
    );
}

#[test]
fn auth_list_yaml_is_a_sequence_on_stdout_only() {
    let env = Env::new();
    env.seed(CONFIG_JSON, CREDENTIALS_JSON);
    let out = env.run(&["auth", "list", "--output", "yaml"]);
    assert!(out.status.success(), "stderr: {}", text(&out.stderr));
    let stdout = text(&out.stdout);
    assert!(stdout.starts_with("- "), "YAML sequence expected: {stdout}");
    let doc: serde_json::Value = serde_yaml_ng::from_str(&stdout).expect("yaml document");
    assert_eq!(doc, expected_rows());
    assert_eq!(text(&out.stderr), "");
}

#[test]
fn auth_list_human_prints_rows_on_stdout_only() {
    let env = Env::new();
    env.seed(CONFIG_JSON, CREDENTIALS_JSON);
    let out = env.run(&["auth", "list"]);
    assert!(out.status.success(), "stderr: {}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        "* alice https://a.example.com alice@e.com\n  bob https://b.example.com bob@e.com\n"
    );
    assert_eq!(text(&out.stderr), "");
}

#[test]
fn auth_list_fails_on_malformed_config() {
    let env = Env::new();
    env.seed("[]", CREDENTIALS_JSON);
    let out = env.run(&["auth", "list", "--output", "json"]);
    assert!(!out.status.success());
    assert_eq!(text(&out.stdout), "");
}

#[test]
fn auth_switch_sets_default_and_prints_nothing() {
    let env = Env::new();
    env.seed(CONFIG_JSON, CREDENTIALS_JSON);
    let out = env.run(&["auth", "switch", "bob"]);
    assert!(out.status.success(), "stderr: {}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "");
    assert_eq!(env.default_profile(), "bob");
}

#[test]
fn auth_switch_unknown_profile_fails_and_keeps_default() {
    let env = Env::new();
    env.seed(CONFIG_JSON, CREDENTIALS_JSON);
    let out = env.run(&["auth", "switch", "ghost"]);
    assert!(!out.status.success());
    assert!(
        text(&out.stderr).contains("ghost"),
        "stderr: {}",
        text(&out.stderr)
    );
    assert_eq!(env.default_profile(), "alice");
}

#[test]
fn version_json_goes_through_print_output_to_stdout() {
    let env = Env::new();
    let out = env.run(&["--version", "--output", "json"]);
    assert!(out.status.success(), "stderr: {}", text(&out.stderr));
    let doc: serde_json::Value = serde_json::from_str(&text(&out.stdout)).expect("json document");
    assert!(doc.is_object(), "build info object expected: {doc}");
    assert_eq!(text(&out.stderr), "");
}

const REMOVE_CONFIG_JSON: &str = r#"{
  "profiles": {
    "alice": {"server": "https://a.example.com", "email": "alice@e.com", "ca_pem": "PEM-A"},
    "bob": {"server": "https://b.example.com", "email": "bob@e.com"}
  },
  "default_profile": "bob"
}"#;

const REMOVE_CREDENTIALS_JSON: &str =
    r#"{"tokens": {"alice": {"token": "tok-alice"}, "bob": {"token": "tok-bob"}}}"#;

#[test]
fn auth_remove_degradation_notice_on_stderr_only_and_globals_ignored() {
    let env = Env::new();
    env.seed(REMOVE_CONFIG_JSON, REMOVE_CREDENTIALS_JSON);
    let out = env.run(&[
        "--server",
        "https://other.example.com",
        "--token",
        "x",
        "--profile",
        "zzz",
        "auth",
        "remove",
        "alice",
    ]);
    assert!(out.status.success(), "stderr: {}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "");
    assert_eq!(
        text(&out.stderr),
        "Removed profile 'alice'. Its CA pin was kept as pin-only entry 'a.example.com'; \
         run `uptrakit auth ca forget --profile a.example.com` to drop it.\n"
    );
    let config: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(env.config_dir().join("config.json")).expect("read config"),
    )
    .expect("config json");
    assert_eq!(
        config,
        json!({
            "profiles": {
                "a.example.com": {"server": "https://a.example.com", "email": null, "ca_pem": "PEM-A"},
                "bob": {"server": "https://b.example.com", "email": "bob@e.com", "ca_pem": null}
            },
            "default_profile": "bob"
        })
    );
    let creds = fs::read_to_string(env.state_dir().join("credentials.json")).expect("read creds");
    assert!(!creds.contains("tok-alice") && creds.contains("tok-bob"));
}

#[test]
fn ca_status_server_wins_via_binary_json_rows_on_stdout_notice_on_stderr() {
    let env = Env::new();
    env.seed(CONFIG_JSON, CREDENTIALS_JSON);
    let out = env.run_env(
        &[
            "auth",
            "ca",
            "status",
            "--server",
            "https://b.example.com",
            "--output",
            "json",
        ],
        &[("UPTRAKIT_PROFILE", "ci")],
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        "[{\"name\":\"bob\",\"server\":\"https://b.example.com\",\"state\":\"system_roots\"}]\n"
    );
    assert_eq!(
        text(&out.stderr),
        "Notice: ignoring UPTRAKIT_PROFILE=ci: no stored profile has that name; using the --server target https://b.example.com.\n"
    );
}

#[test]
fn ca_status_profile_flag_selects_its_server_human_row() {
    let env = Env::new();
    env.seed(CONFIG_JSON, CREDENTIALS_JSON);
    let out = env.run(&["auth", "ca", "status", "--profile", "bob"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(
        text(&out.stdout),
        "bob  https://b.example.com  system roots\n"
    );
    assert_eq!(text(&out.stderr), "");
}

#[test]
fn ca_status_env_server_with_unknown_env_profile_fails_naming_known_profiles() {
    let env = Env::new();
    env.seed(CONFIG_JSON, CREDENTIALS_JSON);
    let out = env.run_env(
        &["auth", "ca", "status"],
        &[
            ("UPTRAKIT_SERVER", "https://a.example.com"),
            ("UPTRAKIT_PROFILE", "ci"),
        ],
    );
    assert!(!out.status.success());
    assert_eq!(text(&out.stdout), "");
    let err = text(&out.stderr);
    assert!(
        err.contains("unknown profile 'ci'") && err.contains("alice"),
        "{err}"
    );
}

/// A fresh self-signed CA as `(pem, sha256 fingerprint)`.
fn self_signed_ca() -> (String, String) {
    use sha2::{Digest as _, Sha256};
    use std::fmt::Write as _;

    let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P384_SHA384).expect("key pair");
    let cert = rcgen::CertificateParams::default()
        .self_signed(&key)
        .expect("self-signed cert");
    let fingerprint =
        Sha256::digest(cert.der().as_ref())
            .iter()
            .fold(String::new(), |mut acc, b| {
                write!(acc, "{b:02x}").expect("write to string");
                acc
            });
    (cert.pem(), fingerprint)
}

#[test]
fn ca_trust_replaces_unreadable_pin_and_warns_on_stderr() {
    use httpmock::prelude::*;

    let (pem, fingerprint) = self_signed_ca();

    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(GET).path("/api/v1/pki/ca.crt");
        then.status(200).body(pem.as_str());
    });
    let base = server.base_url();

    let env = Env::new();
    let config = json!({
        "profiles": {"alice": {"server": base, "email": "alice@e.com", "ca_pem": "garbage"}},
        "default_profile": "alice"
    })
    .to_string();
    env.seed(&config, CREDENTIALS_JSON);

    let tofu = format!("--tofu={fingerprint}");
    let out = env.run(&["auth", "ca", "trust", "--server", &base, &tofu]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "");
    let err = text(&out.stderr);
    assert!(err.contains("the stored CA pin is unreadable"), "{err}");
    assert!(
        err.contains("a change of the Controller CA cannot be detected"),
        "{err}"
    );

    let saved = fs::read_to_string(env.config_dir().join("config.json")).expect("read config");
    let saved: serde_json::Value = serde_json::from_str(&saved).expect("config json");
    assert_eq!(
        saved["profiles"]["alice"]["ca_pem"].as_str(),
        Some(pem.as_str())
    );
}

#[test]
fn ca_trust_rotation_warns_with_the_stored_fingerprint() {
    use httpmock::prelude::*;

    let (pem, fingerprint) = self_signed_ca();
    let (old_pem, old_fingerprint) = self_signed_ca();

    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(GET).path("/api/v1/pki/ca.crt");
        then.status(200).body(pem.as_str());
    });
    let base = server.base_url();

    let env = Env::new();
    let config = json!({
        "profiles": {"alice": {"server": base, "email": "alice@e.com", "ca_pem": old_pem}},
        "default_profile": "alice"
    })
    .to_string();
    env.seed(&config, CREDENTIALS_JSON);

    let tofu = format!("--tofu={fingerprint}");
    let out = env.run(&["auth", "ca", "trust", "--server", &base, &tofu]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let err = text(&out.stderr);
    assert!(err.contains(&format!("stored: {old_fingerprint}")), "{err}");

    let saved = fs::read_to_string(env.config_dir().join("config.json")).expect("read config");
    let saved: serde_json::Value = serde_json::from_str(&saved).expect("config json");
    assert_eq!(
        saved["profiles"]["alice"]["ca_pem"].as_str(),
        Some(pem.as_str())
    );
}

//! Binary-level tests for `uptrakit auth switch`, `auth list`, `auth remove`,
//! `auth ca status`, `auth ca trust` and `auth ca forget`, and the
//! stdout/stderr stream discipline of `--output`.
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

    /// Run with `input` on the child's stdin, which is a pipe and not a
    /// terminal.
    fn run_with_stdin(&self, args: &[&str], input: &str) -> Output {
        use std::io::Write as _;
        let mut child = Command::new(env!("CARGO_BIN_EXE_uptrakit"))
            .args(args)
            .env_clear()
            .env("HOME", self.home.path())
            .env("XDG_CONFIG_HOME", self.home.path().join("xdg-config"))
            .env("XDG_STATE_HOME", self.home.path().join("xdg-state"))
            .env("XDG_DATA_HOME", self.home.path().join("xdg-data"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn uptrakit");
        let mut stdin = child.stdin.take().expect("child stdin");
        stdin.write_all(input.as_bytes()).expect("write stdin");
        drop(stdin);
        child.wait_with_output().expect("wait for uptrakit")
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
        "* alice https://a.example.com alice@e.com\n  bob https://b.example.com bob@e.com (no token)\n"
    );
    assert_eq!(text(&out.stderr), "");
}

/// `auth list` and `auth switch` are purely local: they ignore the global
/// selectors, also when an exported `UPTRAKIT_PROFILE` is not a valid name.
#[test]
fn auth_list_and_switch_ignore_globals_from_flags_and_env() {
    let vars = [
        ("UPTRAKIT_SERVER", "https://other.example.com"),
        ("UPTRAKIT_TOKEN", "x"),
        ("UPTRAKIT_PROFILE", "not a valid name"),
    ];
    let flags = [
        "--server",
        "https://other.example.com",
        "--token",
        "x",
        "--profile",
        "zzz",
    ];

    let env = Env::new();
    env.seed(CONFIG_JSON, CREDENTIALS_JSON);
    for out in [
        env.run_env(&["auth", "list", "--output", "json"], &vars),
        env.run(&[&flags[..], &["auth", "list", "--output", "json"]].concat()),
    ] {
        assert!(out.status.success(), "stderr: {}", text(&out.stderr));
        let doc: serde_json::Value = serde_json::from_str(&text(&out.stdout)).expect("json");
        assert_eq!(doc, expected_rows());
        assert_eq!(text(&out.stderr), "");
    }

    let out = env.run_env(&["auth", "switch", "bob"], &vars);
    assert!(out.status.success(), "stderr: {}", text(&out.stderr));
    assert_eq!(env.default_profile(), "bob");
    let out = env.run(&[&flags[..], &["auth", "switch", "alice"]].concat());
    assert!(out.status.success(), "stderr: {}", text(&out.stderr));
    assert_eq!(env.default_profile(), "alice");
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
fn auth_remove_ignores_globals_from_env() {
    let env = Env::new();
    env.seed(REMOVE_CONFIG_JSON, REMOVE_CREDENTIALS_JSON);
    let out = env.run_env(
        &["auth", "remove", "alice"],
        &[
            ("UPTRAKIT_SERVER", "https://other.example.com"),
            ("UPTRAKIT_TOKEN", "x"),
            ("UPTRAKIT_PROFILE", "not a valid name"),
        ],
    );
    assert!(out.status.success(), "stderr: {}", text(&out.stderr));
    let creds = fs::read_to_string(env.state_dir().join("credentials.json")).expect("read creds");
    assert!(!creds.contains("tok-alice") && creds.contains("tok-bob"));
}

#[test]
fn auth_remove_unknown_profile_fails_and_lists_the_stored_names() {
    let env = Env::new();
    env.seed(CONFIG_JSON, CREDENTIALS_JSON);
    let out = env.run(&["auth", "remove", "ghost"]);
    assert!(!out.status.success());
    assert_eq!(text(&out.stdout), "");
    let err = text(&out.stderr);
    assert!(err.contains("ghost") && err.contains("alice, bob"), "{err}");
}

/// Both login prompts (with and without a stored server as the proposal)
/// name the prompt as the source of an invalid URL.
#[test]
fn login_prompt_names_the_prompt_as_the_source_of_an_invalid_url() {
    let env = Env::new();
    env.seed(CONFIG_JSON, CREDENTIALS_JSON);
    for (args, shown) in [
        (
            vec!["auth", "login"],
            "Server URL [https://a.example.com]: ",
        ),
        (vec!["--profile", "ci", "auth", "login"], "Server URL: "),
    ] {
        let out = env.run_with_stdin(&args, "ftp://ctrl.example.com\n");
        assert!(!out.status.success());
        let err = text(&out.stderr);
        assert!(err.contains(shown), "{err}");
        assert!(err.contains("prompt-entered"), "{err}");
    }
}

/// `auth ca forget` is a remedy for disagreeing pins, so it must not abort on
/// them.
#[test]
fn ca_forget_clears_disagreeing_pins_of_one_server() {
    let env = Env::new();
    env.seed(
        r#"{"profiles":{
            "alice":{"server":"https://a.example.com","email":"alice@e.com","ca_pem":"PEM-1"},
            "bob":{"server":"https://a.example.com","email":"bob@e.com","ca_pem":"PEM-2"}
        },"default_profile":"alice"}"#,
        r#"{"tokens":{}}"#,
    );
    let out = env.run(&["auth", "ca", "forget", "--server", "https://a.example.com"]);
    assert!(out.status.success(), "stderr: {}", text(&out.stderr));
    let config: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(env.config_dir().join("config.json")).expect("read config"),
    )
    .expect("config json");
    for profile in ["alice", "bob"] {
        assert!(config["profiles"][profile]["ca_pem"].is_null(), "{profile}");
    }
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

/// Parsed `config.json` of the child's home.
fn saved_config(env: &Env) -> serde_json::Value {
    let text = fs::read_to_string(env.config_dir().join("config.json")).expect("read config");
    serde_json::from_str(&text).expect("config json")
}

/// A mock Controller serving `pem` as its CA.
fn mock_ca(pem: &str) -> httpmock::MockServer {
    use httpmock::prelude::*;

    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(GET).path("/api/v1/pki/ca.crt");
        then.status(200).body(pem);
    });
    server
}

#[test]
fn ca_trust_server_flag_rotates_every_match_and_leaves_stdout_empty() {
    let (new_pem, fingerprint) = self_signed_ca();
    let (old_pem, _) = self_signed_ca();
    let server = mock_ca(&new_pem);
    let base = server.base_url();

    let env = Env::new();
    let config = json!({
        "profiles": {
            "alice": {"server": base, "email": "alice@e.com", "ca_pem": old_pem},
            "bob": {"server": base, "email": "bob@e.com"},
            "a.example.com": {"server": base, "ca_pem": old_pem},
            "carol": {"server": "https://c.example.com", "email": "c@e.com", "ca_pem": "PEM-C"}
        },
        "default_profile": "carol"
    })
    .to_string();
    env.seed(&config, CREDENTIALS_JSON);

    let tofu = format!("--tofu={fingerprint}");
    let out = env.run(&["auth", "ca", "trust", "--server", &base, &tofu]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "");
    assert!(
        text(&out.stderr).ends_with(&format!(
            "Controller CA trusted and stored for 3 profile(s) on {base}: a.example.com, alice, bob.\n"
        )),
        "{}",
        text(&out.stderr)
    );
    let saved = saved_config(&env);
    for key in ["alice", "bob", "a.example.com"] {
        assert_eq!(
            saved["profiles"][key]["ca_pem"].as_str(),
            Some(new_pem.as_str()),
            "{key}"
        );
    }
    assert_eq!(saved["profiles"]["carol"]["ca_pem"], "PEM-C");
    assert_eq!(saved["profiles"].as_object().expect("map").len(), 4);
    assert_eq!(saved["default_profile"], "carol");
}

#[test]
fn ca_trust_profile_flag_selects_its_server() {
    let (new_pem, fingerprint) = self_signed_ca();
    let server = mock_ca(&new_pem);
    let base = server.base_url();

    let env = Env::new();
    let config = json!({
        "profiles": {
            "alice": {"server": base, "email": "alice@e.com"},
            "zed": {"server": base, "email": "zed@e.com"},
            "bob": {"server": "https://b.example.com", "email": "bob@e.com", "ca_pem": "PEM-B"}
        },
        "default_profile": "bob"
    })
    .to_string();
    env.seed(&config, CREDENTIALS_JSON);

    let tofu = format!("--tofu={fingerprint}");
    let out = env.run(&["auth", "ca", "trust", "--profile", "alice", &tofu]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "");
    assert!(
        text(&out.stderr).contains(&format!("2 profile(s) on {base}: alice, zed.")),
        "{}",
        text(&out.stderr)
    );
    let saved = saved_config(&env);
    for key in ["alice", "zed"] {
        assert_eq!(
            saved["profiles"][key]["ca_pem"].as_str(),
            Some(new_pem.as_str()),
            "{key}"
        );
    }
    assert_eq!(saved["profiles"]["bob"]["ca_pem"], "PEM-B");
    assert_eq!(saved["default_profile"], "bob");
}

#[test]
fn ca_trust_origins_flag_server_beats_env_profile_but_env_server_does_not() {
    let (new_pem, fingerprint) = self_signed_ca();
    let server = mock_ca(&new_pem);
    let base = server.base_url();

    let env = Env::new();
    let config = json!({
        "profiles": {"alice": {"server": base, "email": "alice@e.com"}},
        "default_profile": "alice"
    })
    .to_string();
    env.seed(&config, CREDENTIALS_JSON);
    let tofu = format!("--tofu={fingerprint}");

    // Env profile that names no stored profile loses to the --server flag.
    let out = env.run_env(
        &["auth", "ca", "trust", "--server", &base, &tofu],
        &[("UPTRAKIT_PROFILE", "ci")],
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "");
    let err = text(&out.stderr);
    assert!(err.contains("ignoring UPTRAKIT_PROFILE=ci"), "{err}");
    assert!(
        err.contains(&format!("using the --server target {base}")),
        "{err}"
    );
    assert_eq!(
        saved_config(&env)["profiles"]["alice"]["ca_pem"].as_str(),
        Some(new_pem.as_str())
    );

    // The same names from the environment: the unknown profile fails.
    let out = env.run_env(
        &["auth", "ca", "trust", &tofu],
        &[
            ("UPTRAKIT_SERVER", base.as_str()),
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

#[test]
fn ca_trust_env_server_selects_the_server() {
    let (new_pem, fingerprint) = self_signed_ca();
    let server = mock_ca(&new_pem);
    let base = server.base_url();

    let env = Env::new();
    env.seed(CONFIG_JSON, CREDENTIALS_JSON);
    let tofu = format!("--tofu={fingerprint}");
    let out = env.run_env(
        &["auth", "ca", "trust", &tofu],
        &[("UPTRAKIT_SERVER", base.as_str())],
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "");
    assert!(
        text(&out.stderr).contains("as pin-only entry '127.0.0.1:"),
        "{}",
        text(&out.stderr)
    );
    let saved = saved_config(&env);
    assert_eq!(saved["profiles"].as_object().expect("map").len(), 3);
    assert!(saved["profiles"]["alice"]["ca_pem"].is_null());
}

#[test]
fn ca_trust_without_tofu_and_no_match_fails_with_the_hint() {
    let env = Env::new();
    env.seed(CONFIG_JSON, CREDENTIALS_JSON);
    let before = saved_config(&env);
    let out = env.run(&["auth", "ca", "trust", "--server", "https://z.example.com"]);
    assert!(!out.status.success());
    assert_eq!(text(&out.stdout), "");
    assert!(
        text(&out.stderr).contains(
            "no stored profile matches server 'https://z.example.com', so there is no CA pin \
             to rotate; pass --tofu (or --tofu=<fingerprint>) to establish first-contact trust"
        ),
        "{}",
        text(&out.stderr)
    );
    assert_eq!(saved_config(&env), before);
}

#[test]
fn ca_trust_rotation_warning_uses_the_healthy_pin_when_a_damaged_one_sorts_first() {
    let (new_pem, fingerprint) = self_signed_ca();
    let (old_pem, old_fingerprint) = self_signed_ca();
    let server = mock_ca(&new_pem);
    let base = server.base_url();

    let env = Env::new();
    let config = json!({
        "profiles": {
            "aaa": {"server": base, "email": "a@e.com", "ca_pem": "garbage"},
            "bbb": {"server": base, "email": "b@e.com", "ca_pem": old_pem}
        },
        "default_profile": "aaa"
    })
    .to_string();
    env.seed(&config, CREDENTIALS_JSON);

    let tofu = format!("--tofu={fingerprint}");
    let out = env.run(&["auth", "ca", "trust", "--server", &base, &tofu]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let err = text(&out.stderr);
    assert!(err.contains(&format!("stored: {old_fingerprint}")), "{err}");
    let saved = saved_config(&env);
    for key in ["aaa", "bbb"] {
        assert_eq!(
            saved["profiles"][key]["ca_pem"].as_str(),
            Some(new_pem.as_str())
        );
    }
}

/// The two selectors name different destructive targets, so `ca trust` must
/// fail before it fetches a CA or writes the store.
#[test]
fn ca_trust_disagreeing_selectors_fail_before_any_fetch_or_write() {
    use httpmock::prelude::*;

    let (pem, fingerprint) = self_signed_ca();
    let server = MockServer::start();
    let ca = server.mock(|when, then| {
        when.method(GET).path("/api/v1/pki/ca.crt");
        then.status(200).body(&pem);
    });
    let base = server.base_url();

    let env = Env::new();
    let config = json!({
        "profiles": {
            "alice": {"server": "https://a.example.com", "email": "alice@e.com", "ca_pem": "PEM-A"},
            "bob": {"server": base, "email": "bob@e.com", "ca_pem": "PEM-B"}
        },
        "default_profile": "alice"
    });
    env.seed(&config.to_string(), CREDENTIALS_JSON);

    let tofu = format!("--tofu={fingerprint}");
    let out = env.run(&[
        "auth",
        "ca",
        "trust",
        "--profile",
        "alice",
        "--server",
        &base,
        &tofu,
    ]);
    assert!(!out.status.success());
    assert_eq!(text(&out.stdout), "");
    let stderr = text(&out.stderr);
    for part in ["--profile", "--server", "https://a.example.com", &base] {
        assert!(stderr.contains(part), "missing {part}: {stderr}");
    }
    assert_eq!(ca.calls(), 0, "no CA fetch before the selector check");
    assert_eq!(saved_config(&env), config);
}

/// Same rule for `ca forget`: neither server's trust may be cleared.
#[test]
fn ca_forget_disagreeing_selectors_fail_and_keep_the_store() {
    let env = Env::new();
    env.seed(&forget_config(), CREDENTIALS_JSON);
    let before = saved_config(&env);
    let out = env.run(&[
        "auth",
        "ca",
        "forget",
        "--profile",
        "carol",
        "--server",
        "https://ctl.example.com",
    ]);
    assert!(!out.status.success());
    assert_eq!(text(&out.stdout), "");
    let stderr = text(&out.stderr);
    for part in [
        "--profile",
        "--server",
        "https://c.example.com",
        "https://ctl.example.com",
    ] {
        assert!(stderr.contains(part), "missing {part}: {stderr}");
    }
    assert_eq!(saved_config(&env), before);
}

fn forget_config() -> String {
    json!({
        "profiles": {
            "alice": {"server": "https://ctl.example.com", "email": "alice@e.com", "ca_pem": "PEM-C"},
            "ctl.example.com": {"server": "https://ctl.example.com", "ca_pem": "PEM-C"},
            "carol": {"server": "https://c.example.com", "email": "c@e.com", "ca_pem": "PEM-K"}
        },
        "default_profile": "carol"
    })
    .to_string()
}

const FORGET_LINE: &str = "Stored CA trust removed for https://ctl.example.com (cleared: alice; \
                           pin-only entries deleted: ctl.example.com). System roots will be used \
                           for future connections to it.\n";

fn assert_forgotten(env: &Env) {
    let saved = saved_config(env);
    let at = |pointer: &str| saved.pointer(pointer).cloned();
    assert_eq!(at("/profiles/alice/ca_pem"), Some(serde_json::Value::Null));
    assert!(at("/profiles/alice/email").is_some());
    assert_eq!(at("/profiles/ctl.example.com"), None);
    assert_eq!(at("/profiles/carol/ca_pem"), Some(json!("PEM-K")));
    assert_eq!(at("/default_profile"), Some(json!("carol")));
}

#[test]
fn ca_forget_server_flag_clears_matches_and_leaves_stdout_empty() {
    let env = Env::new();
    env.seed(&forget_config(), CREDENTIALS_JSON);
    let out = env.run(&[
        "auth",
        "ca",
        "forget",
        "--server",
        "https://ctl.example.com",
    ]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "");
    assert_eq!(text(&out.stderr), FORGET_LINE);
    assert_forgotten(&env);
}

#[test]
fn ca_forget_profile_flag_selects_its_server() {
    let env = Env::new();
    env.seed(&forget_config(), CREDENTIALS_JSON);
    let out = env.run(&["auth", "ca", "forget", "--profile", "alice"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "");
    assert_eq!(text(&out.stderr), FORGET_LINE);
    assert_forgotten(&env);
}

#[test]
fn ca_forget_env_server_selects_the_server_and_flag_server_beats_env_profile() {
    let env = Env::new();
    env.seed(&forget_config(), CREDENTIALS_JSON);
    let out = env.run_env(
        &["auth", "ca", "forget"],
        &[("UPTRAKIT_SERVER", "https://ctl.example.com")],
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "");
    assert_eq!(text(&out.stderr), FORGET_LINE);
    assert_forgotten(&env);

    let env = Env::new();
    env.seed(&forget_config(), CREDENTIALS_JSON);
    let out = env.run_env(
        &[
            "auth",
            "ca",
            "forget",
            "--server",
            "https://ctl.example.com",
        ],
        &[("UPTRAKIT_PROFILE", "ci")],
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    let err = text(&out.stderr);
    assert!(err.contains("ignoring UPTRAKIT_PROFILE=ci"), "{err}");
    assert!(err.ends_with(FORGET_LINE), "{err}");

    let env = Env::new();
    env.seed(&forget_config(), CREDENTIALS_JSON);
    let out = env.run_env(
        &["auth", "ca", "forget"],
        &[
            ("UPTRAKIT_SERVER", "https://ctl.example.com"),
            ("UPTRAKIT_PROFILE", "ci"),
        ],
    );
    assert!(!out.status.success());
    assert!(text(&out.stderr).contains("unknown profile 'ci'"));
}

#[test]
fn ca_forget_without_target_or_without_trust_fails() {
    let env = Env::new();
    env.seed(r#"{"profiles": {}}"#, r#"{"tokens": {}}"#);
    let out = env.run(&["auth", "ca", "forget"]);
    assert!(!out.status.success());
    assert_eq!(text(&out.stdout), "");
    assert!(
        text(&out.stderr).contains(
            "no CA trust target; supply --server <url> (or --profile <name>) to choose which \
             server's CA trust to forget"
        ),
        "{}",
        text(&out.stderr)
    );

    let env = Env::new();
    env.seed(CONFIG_JSON, CREDENTIALS_JSON);
    let before = saved_config(&env);
    let out = env.run(&["auth", "ca", "forget", "--server", "https://a.example.com"]);
    assert!(!out.status.success());
    assert_eq!(text(&out.stdout), "");
    assert!(
        text(&out.stderr).contains(
            "no stored profile for server 'https://a.example.com' holds CA trust; there is \
             nothing to forget"
        ),
        "{}",
        text(&out.stderr)
    );
    assert_eq!(saved_config(&env), before);
}

#[test]
fn ca_trust_bare_tofu_without_a_terminal_fails_before_writing() {
    use httpmock::prelude::*;

    let (pem, _) = self_signed_ca();
    let server = MockServer::start();
    let ca_endpoint = server.mock(|when, then| {
        when.method(GET).path("/api/v1/pki/ca.crt");
        then.status(200).body(pem.as_str());
    });
    let base = server.base_url();

    let env = Env::new();
    env.seed(r#"{"profiles": {}}"#, r#"{"tokens": {}}"#);
    let before = fs::read(env.config_dir().join("config.json")).expect("read config");

    let out = env.run(&["auth", "ca", "trust", "--server", &base, "--tofu"]);
    assert!(!out.status.success());
    assert_eq!(text(&out.stdout), "");
    assert!(
        text(&out.stderr)
            .contains("--tofu requires interactive confirmation when no fingerprint is provided"),
        "{}",
        text(&out.stderr)
    );
    ca_endpoint.assert_calls(1);
    assert_eq!(
        fs::read(env.config_dir().join("config.json")).expect("read config"),
        before
    );
}

/// Without `--tofu`, a stored entry for the server is enough to start the
/// confirmation ceremony. The missing terminal then stops it.
#[test]
fn ca_trust_without_tofu_and_with_a_match_reaches_the_confirmation() {
    use httpmock::prelude::*;

    let (pem, _) = self_signed_ca();
    let server = MockServer::start();
    let ca_endpoint = server.mock(|when, then| {
        when.method(GET).path("/api/v1/pki/ca.crt");
        then.status(200).body(pem.as_str());
    });
    let base = server.base_url();

    let env = Env::new();
    env.seed(
        &format!(
            r#"{{"profiles": {{"alice": {{"server": "{base}", "email": "alice@example.com"}}}}}}"#
        ),
        r#"{"tokens": {}}"#,
    );
    let before = fs::read(env.config_dir().join("config.json")).expect("read config");

    let out = env.run(&["auth", "ca", "trust", "--server", &base]);
    assert!(!out.status.success());
    let stderr = text(&out.stderr);
    assert!(
        stderr.contains("requires interactive confirmation when no fingerprint is provided"),
        "{stderr}"
    );
    assert!(!stderr.contains("no stored profile matches"), "{stderr}");
    ca_endpoint.assert_calls(1);
    assert_eq!(
        fs::read(env.config_dir().join("config.json")).expect("read config"),
        before
    );
}

#[test]
fn ca_trust_name_exhaustion_fails_with_the_reason_text_and_writes_nothing() {
    use sha2::{Digest as _, Sha256};
    use std::fmt::Write as _;

    let (pem, fingerprint) = self_signed_ca();
    let server = mock_ca(&pem);
    let base = server.base_url();
    let host_form = base.trim_start_matches("http://").to_string();
    let digest = Sha256::digest(base.as_bytes())
        .iter()
        .fold(String::new(), |mut acc, b| {
            write!(acc, "{b:02x}").expect("write to string");
            acc
        });

    let mut profiles = serde_json::Map::new();
    let held = json!({"server": "https://other.example.com", "email": "o@e.com"});
    profiles.insert(host_form.clone(), held.clone());
    for width in 6..=64 {
        let suffix: String = digest.chars().take(width).collect();
        profiles.insert(format!("{host_form}-{suffix}"), held.clone());
    }
    let config = json!({"profiles": profiles}).to_string();

    let env = Env::new();
    env.seed(&config, r#"{"tokens": {}}"#);
    let before = fs::read(env.config_dir().join("config.json")).expect("read config");

    let tofu = format!("--tofu={fingerprint}");
    let out = env.run(&["auth", "ca", "trust", "--server", &base, &tofu]);
    assert!(!out.status.success());
    assert_eq!(text(&out.stdout), "");
    assert!(
        text(&out.stderr).contains(
            "cannot name the new pin-only entry: cannot derive a unique host-form profile name"
        ),
        "{}",
        text(&out.stderr)
    );
    assert!(
        !text(&out.stderr).contains("trusted and stored"),
        "a failed write must not announce a stored pin: {}",
        text(&out.stderr)
    );
    assert_eq!(
        fs::read(env.config_dir().join("config.json")).expect("read config"),
        before
    );
}

/// A mock Controller that serves `pem` as its CA and runs the device flow.
/// With `grant`, the flow grants a token and `/auth/me` reports `email`.
/// Without it, the Operator denies the request.
fn mock_login_controller(pem: &str, email: &str, grant: bool) -> httpmock::MockServer {
    use httpmock::prelude::*;
    use reqwest::StatusCode;

    let server = mock_ca(pem);
    server.mock(|when, then| {
        when.method(POST).path("/api/v1/oauth/device_authorization");
        then.status(StatusCode::OK.as_u16()).json_body(json!({
            "device_code": "dev-code",
            "user_code": "USER-CODE",
            "verification_uri": server.url("/verify"),
            "verification_uri_complete": server.url("/verify?code=USER-CODE"),
            "expires_in": 600,
            "interval": 0,
        }));
    });
    if grant {
        server.mock(|when, then| {
            when.method(POST).path("/api/v1/oauth/token");
            then.status(StatusCode::OK.as_u16()).json_body(json!({
                "access_token": "new-tok",
                "token_type": "Bearer",
            }));
        });
        server.mock(|when, then| {
            when.method(GET).path("/api/v1/auth/me");
            then.status(StatusCode::OK.as_u16()).json_body(json!({
                "id": "550e8400-e29b-41d4-a716-446655440000",
                "email": email,
                "first_name": "Test",
                "last_name": "User",
                "actions": ["settings:read"],
                "authority": "ok",
                "has_pending_email_change": false,
            }));
        });
    } else {
        server.mock(|when, then| {
            when.method(POST).path("/api/v1/oauth/token");
            then.status(StatusCode::BAD_REQUEST.as_u16())
                .json_body(json!({"error": "access_denied"}));
        });
    }
    server
}

/// The bytes of `config.json` and `credentials.json` of the child's home.
fn store_bytes(env: &Env) -> (Vec<u8>, Vec<u8>) {
    (
        fs::read(env.config_dir().join("config.json")).expect("read config"),
        fs::read(env.state_dir().join("credentials.json")).expect("read credentials"),
    )
}

// The two login tests below wait one poll interval of the device flow (one
// second) in real time. The child process owns that clock, so a paused
// test clock cannot shorten it.

/// The login write fails after the grant: the target profile holds another
/// identity, which only `/auth/me` reveals. The login must warn about the
/// orphaned token with the remedy for the profile of the same identity, and
/// must not claim that it stored the CA it pinned in this run.
#[test]
fn login_write_failure_warns_about_the_orphan_and_never_claims_the_pin() {
    let (pem, fingerprint) = self_signed_ca();
    let server = mock_login_controller(&pem, "alice@e.com", true);
    let base = server.base_url();

    let env = Env::new();
    let config = json!({
        "profiles": {
            "work": {"server": base, "email": "bob@e.com"},
            "mine": {"server": base, "email": "alice@e.com"}
        },
        "default_profile": "mine"
    })
    .to_string();
    let credentials =
        r#"{"tokens": {"work": {"token": "tok-bob"}, "mine": {"token": "tok-alice"}}}"#;
    env.seed(&config, credentials);
    let before = store_bytes(&env);

    let tofu = format!("--tofu={fingerprint}");
    let out = env.run(&[
        "auth",
        "login",
        "--server",
        &base,
        "--profile",
        "work",
        &tofu,
    ]);

    assert!(!out.status.success(), "{}", text(&out.stderr));
    let err = text(&out.stderr);
    assert!(
        err.contains("Warning: login did not complete, but an API token named `cli-"),
        "{err}"
    );
    assert!(
        err.contains("uptrakit auth token list --profile mine"),
        "the warning must name the profile of the same identity: {err}"
    );
    assert!(
        !err.contains("Controller CA trusted and stored"),
        "a failed write stores no pin: {err}"
    );
    assert_eq!(store_bytes(&env), before, "a failed write changes no file");
}

/// The Operator denies the device flow after the run accepted a CA by TOFU.
/// The accepted pin lives only in memory, so the store stays unchanged.
#[test]
fn login_denied_after_tofu_leaves_the_store_unchanged() {
    let (pem, fingerprint) = self_signed_ca();
    let server = mock_login_controller(&pem, "alice@e.com", false);
    let base = server.base_url();

    let env = Env::new();
    env.seed(CONFIG_JSON, CREDENTIALS_JSON);
    let before = store_bytes(&env);

    let tofu = format!("--tofu={fingerprint}");
    let out = env.run(&["auth", "login", "--server", &base, &tofu]);

    assert!(!out.status.success(), "{}", text(&out.stderr));
    let err = text(&out.stderr);
    assert!(err.contains("authorization denied"), "{err}");
    assert!(!err.contains("Controller CA trusted and stored"), "{err}");
    assert_eq!(store_bytes(&env), before, "a denied login stores nothing");
}

//! Black-box tests of the binary's surface. None reaches a portal: each
//! renders help or info, or is refused by argument checks that run before
//! the vault or the portal is read, or reads an empty test vault. The config
//! directory is a temp dir, never the developer's. `ECW_KEYCHAIN_SERVICE` is set, so the vault's key
//! is a test file, never a keychain item.

mod support_bin;

use assert_cmd::Command;
use predicates::prelude::*;
use serde_json::Value;

fn tmp() -> std::path::PathBuf {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "ecw-cli-test-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A config directory with profiles `home` and `work` and practice
/// `clinic`.
fn configured() -> std::path::PathBuf {
    let base = tmp();
    std::fs::create_dir_all(base.join("ecw")).unwrap();
    std::fs::write(
        base.join("ecw").join("config.json"),
        serde_json::json!({
            "profiles": { "home": {}, "work": {} },
            "orgs": { "clinic": { "portal": "https://example.ecwcloud.com/portal1" } }
        })
        .to_string(),
    )
    .unwrap();
    base
}

fn ecw_in(config: std::path::PathBuf) -> Command {
    let mut cmd = support_bin::command();
    cmd.env("ECW_KEYCHAIN_SERVICE", "piekstra.ecw.hermetic-tests")
        .env("ECW_TEST_KEYS", "1")
        .env("HOME", config.join("home"))
        .env("XDG_CONFIG_HOME", config)
        // No test reaches a portal: a read that got past its checks would
        // hit this closed port, not a practice.
        .env("ECW_TEST_PORTAL_ROOT", "http://127.0.0.1:9/portal1")
        .env_remove("NO_COLOR");
    cmd
}

fn ecw() -> Command {
    ecw_in(configured())
}

fn error_of(out: &assert_cmd::assert::Assert) -> Value {
    serde_json::from_slice(&out.get_output().stdout).expect("one JSON error document on stdout")
}

const COMMANDS: &[&str] = &[
    "auth login",
    "auth status",
    "auth logout",
    "auth reset",
    "profiles list",
    "profiles add",
    "profiles rename",
    "profiles remove",
    "profiles leftovers",
    "orgs list",
    "orgs add",
    "orgs remove",
    "orgs check",
    "api",
    "config path",
    "config show",
    "self-update",
    "completions",
    "info",
];

#[test]
fn every_command_renders_help() {
    for c in COMMANDS {
        let args: Vec<&str> = c.split(' ').chain(["--help"]).collect();
        ecw().args(&args).assert().success();
    }
}

#[test]
fn help_says_read_only_and_unofficial() {
    let out = ecw().arg("--help").assert().success();
    let help = String::from_utf8_lossy(&out.get_output().stdout).to_lowercase();
    assert!(help.contains("read-only") && help.contains("unofficial"), "{help}");
}

#[test]
fn info_declares_the_profiles_and_the_login_profiles_capability() {
    let out = ecw().arg("info").assert().success();
    let v: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(v["schema"], "cli-info/v1");
    assert_eq!(v["name"], "ecw");
    let caps: Vec<&str> = v["capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(caps.contains(&"login-profiles"), "{caps:?}");
    let profiles: Vec<&str> = v["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(profiles.contains(&"health-records/v1"), "{profiles:?}");
    assert!(v["build"].is_object(), "info names the build");
}

#[test]
fn completions_render() {
    for shell in ["bash", "zsh", "fish"] {
        ecw().args(["completions", shell]).assert().success();
    }
}

#[test]
fn no_color_is_accepted() {
    ecw().env("NO_COLOR", "1").arg("info").assert().success();
}

#[test]
fn a_lone_profile_or_practice_is_never_picked() {
    // One profile: still required.
    let base = tmp();
    ecw_in(base.clone())
        .args(["-q", "profiles", "add", "solo"])
        .assert()
        .success();
    ecw_in(base.clone())
        .args([
            "-q",
            "orgs",
            "add",
            "clinic",
            "--portal",
            "https://example.ecwcloud.com/portal1/",
        ])
        .assert()
        .success();
    ecw_in(base.clone())
        .args(["auth", "status", "--org", "clinic"])
        .assert()
        .code(2);
    // One practice: still required.
    ecw_in(base)
        .args(["auth", "status", "--profile", "solo"])
        .assert()
        .code(2);
}

#[test]
fn an_unknown_profile_or_practice_is_a_usage_error() {
    ecw()
        .args(["auth", "status", "--profile", "nobody", "--org", "clinic"])
        .assert()
        .code(2);
    let out = ecw()
        .args(["auth", "status", "--profile", "home", "--org", "elsewhere", "--json"])
        .assert()
        .code(2);
    assert!(error_of(&out)["error"]["message"].as_str().unwrap().contains("clinic"));
}

/// `ECW_ORG` named a practice in earlier releases.
#[test]
fn the_practice_is_not_read_from_the_environment() {
    ecw()
        .env("ECW_ORG", "clinic")
        .args(["auth", "status", "--profile", "home"])
        .assert()
        .code(2);
}

#[test]
fn auth_status_without_a_sign_in_says_so() {
    let out = ecw()
        .args(["auth", "status", "--profile", "home", "--org", "clinic", "--json"])
        .assert()
        .success();
    let v: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(v["schema"], "auth-status/v1");
    assert_eq!(v["authenticated"], false);
    assert_eq!(v["credential_in_keychain"], false);
}

#[test]
fn auth_logout_without_a_sign_in_removes_nothing() {
    ecw()
        .args(["auth", "logout", "--profile", "home", "--org", "clinic", "--json"])
        .assert()
        .success()
        .stdout(predicate::str::contains("\"session_removed\": false"));
}

#[test]
fn auth_reset_needs_force_without_a_terminal() {
    ecw().args(["auth", "reset"]).assert().code(6);
    ecw().args(["-q", "auth", "reset", "--force"]).assert().success();
}

#[test]
fn a_read_without_a_sign_in_is_exit_3() {
    let out = ecw()
        .args([
            "api",
            "GET",
            "/jsp/x.jsp",
            "--profile",
            "home",
            "--org",
            "clinic",
            "--json",
        ])
        .assert()
        .code(3);
    let e = error_of(&out);
    assert!(e["error"]["remedy"].as_str().unwrap().contains("auth login"), "{e}");
}

#[test]
fn api_is_read_only() {
    for m in ["POST", "PUT", "DELETE"] {
        ecw()
            .args(["api", m, "/x", "--profile", "home", "--org", "clinic"])
            .assert()
            .code(2);
    }
}

#[test]
fn auth_login_takes_no_password_on_the_command_line() {
    // There is no --password flag at all.
    ecw()
        .args([
            "auth",
            "login",
            "--profile",
            "home",
            "--org",
            "clinic",
            "--username",
            "u",
            "--password",
            "p",
        ])
        .assert()
        .code(2);
    // A user name is required.
    ecw()
        .args(["auth", "login", "--profile", "home", "--org", "clinic", "--stdin"])
        .write_stdin("x")
        .assert()
        .code(2);
    // An empty password is refused before anything is sent.
    ecw()
        .args([
            "auth",
            "login",
            "--profile",
            "home",
            "--org",
            "clinic",
            "--username",
            "u",
            "--stdin",
        ])
        .write_stdin("")
        .assert()
        .code(2);
}

#[test]
fn profiles_add_list_remove() {
    let base = tmp();
    ecw_in(base.clone())
        .args(["-q", "profiles", "add", "adult1"])
        .assert()
        .success();
    ecw_in(base.clone())
        .args(["profiles", "add", "Bad Name"])
        .assert()
        .code(2);
    ecw_in(base.clone())
        .args(["profiles", "list"])
        .assert()
        .success()
        .stdout(predicate::str::contains("adult1"));
    ecw_in(base.clone())
        .args(["profiles", "remove", "adult1"])
        .assert()
        .code(6);
    ecw_in(base.clone())
        .args(["-q", "profiles", "remove", "adult1", "--force"])
        .assert()
        .success();
    ecw_in(base)
        .args(["profiles", "remove", "adult1", "--force"])
        .assert()
        .code(2);
}

#[test]
fn orgs_add_takes_only_an_ecw_portal_and_sends_nothing() {
    let base = tmp();
    for bad in [
        "http://example.ecwcloud.com/portal1/",
        "https://example.org/portal1/",
        "https://example.ecwcloud.com/nothing/",
    ] {
        ecw_in(base.clone())
            .args(["orgs", "add", "clinic", "--portal", bad])
            .assert()
            .code(2);
    }
    let out = ecw_in(base.clone())
        .args([
            "orgs",
            "add",
            "clinic",
            "--portal",
            "https://example.ecwcloud.com/portal1/jsp/100mp/login_otp.jsp",
            "--json",
        ])
        .assert()
        .success();
    let v: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(v["schema"], "org-add/v1");
    assert_eq!(v["portal"], "https://example.ecwcloud.com/portal1");
    let list = ecw_in(base.clone()).args(["orgs", "list", "--json"]).assert().success();
    let l: Value = serde_json::from_slice(&list.get_output().stdout).unwrap();
    assert_eq!(l["schema"], "org-list/v1");
    assert_eq!(l["orgs"][0]["name"], "clinic");
    ecw_in(base.clone())
        .args(["-q", "orgs", "remove", "clinic"])
        .assert()
        .success();
    ecw_in(base).args(["orgs", "remove", "clinic"]).assert().code(4);
}

#[test]
fn config_show_holds_no_secret() {
    let out = ecw().args(["config", "show", "--json"]).assert().success();
    let v: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(v["schema"], "config/v1");
    assert!(v["orgs"]["clinic"]["portal"].is_string());
}

/// `auth reset` is cli-common's: `auth-reset/v1` counts what went as
/// `entries_removed` (0.3.0), and as `removed` too, the field of the releases
/// before, deprecated and kept for this version.
#[test]
fn auth_reset_counts_what_it_removes() {
    let out = ecw().args(["auth", "reset", "--force", "--json"]).assert().success();
    let v: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(v["schema"], "auth-reset/v1", "{v}");
    assert_eq!(v["entries_removed"], 0, "{v}");
    assert_eq!(v["removed"], v["entries_removed"], "{v}");
    assert_eq!(v["ended_at_provider"], false, "{v}");
}

/// `auth key` reads the vault's key and says what came of it, with no profile:
/// none yet is `absent`, exit 0.
#[test]
fn auth_key_says_what_the_keychain_did() {
    let out = ecw().args(["auth", "key", "--json"]).assert().success();
    let v: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(
        (&v["schema"], &v["outcome"]),
        (&"auth-key/v1".into(), &"absent".into()),
        "{v}"
    );
    ecw().args(["auth", "key", "--profile", "home"]).assert().code(2);
}

/// An export that fails before its stream begins ends stderr with its `--json`
/// error document, for medrec to read its reason; stdout stays empty.
#[test]
fn an_export_that_fails_before_its_header_ends_stderr_with_its_error_document() {
    let out = ecw()
        .args([
            "records",
            "export",
            "--profile",
            "home",
            "--org",
            "clinic",
            "--patient",
            "p1",
            "--ndjson",
        ])
        .assert()
        .code(3);
    let output = out.get_output();
    assert!(output.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&output.stderr);
    let last = stderr.lines().last().unwrap();
    let v: Value = serde_json::from_str(last).unwrap_or_else(|_| panic!("{stderr}"));
    assert_eq!(v["error"]["code"], "auth", "{v}");
    assert!(stderr.lines().next().unwrap().starts_with("error: "), "{stderr}");
}

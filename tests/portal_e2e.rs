//! The sign-in and reads against the mock portal (tests/support), through
//! the binary. Every run uses an empty test keychain service and a temp
//! config, so nothing here reads the owner's keychain or vault, and the
//! portal is a server on 127.0.0.1.

mod support;

use assert_cmd::Command;
use serde_json::Value;
use support::{Mock, PASSWORD, USERNAME};

fn tmp() -> std::path::PathBuf {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "ecw-e2e-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A config with profile `home` and practice `clinic`, read through the
/// mock.
struct Env {
    config: std::path::PathBuf,
    mock: Mock,
}

impl Env {
    fn new() -> Env {
        let env = Env {
            config: tmp(),
            mock: Mock::start(),
        };
        env.ecw().args(["-q", "profiles", "add", "home"]).assert().success();
        env.ecw()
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
        env
    }

    fn ecw(&self) -> Command {
        let mut cmd = Command::cargo_bin("ecw").unwrap();
        cmd.env("ECW_KEYCHAIN_SERVICE", "piekstra.ecw.hermetic-tests")
            .env("XDG_CONFIG_HOME", &self.config)
            .env("ECW_TEST_PORTAL_ROOT", &self.mock.root)
            .env_remove("ECW_PROFILE")
            .env_remove("ECW_ORG");
        cmd
    }

    fn login(&self, password: &str) -> assert_cmd::assert::Assert {
        self.ecw()
            .args([
                "auth",
                "login",
                "--profile",
                "home",
                "--org",
                "clinic",
                "--username",
                USERNAME,
                "--stdin",
                "--json",
            ])
            .write_stdin(password)
            .assert()
    }
}

fn json_of(out: &assert_cmd::assert::Assert) -> Value {
    serde_json::from_slice(&out.get_output().stdout).expect("one JSON document on stdout")
}

#[test]
fn a_sign_in_is_stored_and_reads_go_through() {
    let env = Env::new();
    let out = env.login(PASSWORD).success();
    let v = json_of(&out);
    assert_eq!(v["schema"], "auth-login/v1");
    assert_eq!(v["verified"], true);

    let status = env
        .ecw()
        .args(["auth", "status", "--profile", "home", "--org", "clinic", "--json"])
        .assert()
        .success();
    let s = json_of(&status);
    assert_eq!(s["authenticated"], true);
    assert_eq!(s["method"], "password");
    assert!(s["signed_in_at"].is_string());
    // The status names no secret.
    let text = String::from_utf8_lossy(&status.get_output().stdout).into_owned();
    assert!(!text.contains(USERNAME) && !text.contains(PASSWORD), "{text}");

    let read = env
        .ecw()
        .args([
            "-q",
            "api",
            "GET",
            "/jsp/jspnew/home.jsp",
            "--profile",
            "home",
            "--org",
            "clinic",
        ])
        .assert()
        .success();
    assert!(String::from_utf8_lossy(&read.get_output().stdout).contains("Synthetic signed-in page"));
    assert_eq!(env.mock.sign_ins(), 1, "the kept session served the read");
}

#[test]
fn an_ended_session_signs_in_again_by_itself() {
    let env = Env::new();
    env.login(PASSWORD).success();
    env.mock.expire();
    let read = env
        .ecw()
        .args([
            "api",
            "get",
            "/jsp/jspnew/home.jsp",
            "--profile",
            "home",
            "--org",
            "clinic",
        ])
        .assert()
        .success();
    assert!(String::from_utf8_lossy(&read.get_output().stderr).contains("signing in again"));
    assert_eq!(env.mock.sign_ins(), 2);
    // The new session is kept: the next read signs in no more.
    env.ecw()
        .args([
            "-q",
            "api",
            "GET",
            "/jsp/jspnew/home.jsp",
            "--profile",
            "home",
            "--org",
            "clinic",
        ])
        .assert()
        .success();
    assert_eq!(env.mock.sign_ins(), 2);
}

#[test]
fn a_wrong_password_is_exit_3_and_stores_nothing() {
    let env = Env::new();
    let out = env.login("not the password").code(3);
    let e = json_of(&out);
    assert_eq!(e["error"]["reason"], "credential_refused");
    env.ecw()
        .args(["auth", "status", "--profile", "home", "--org", "clinic", "--json"])
        .assert()
        .success()
        .stdout(predicates::str::contains("\"authenticated\": false"));
    // A read with nothing stored is exit 3 and sends nothing.
    let before = env.mock.requests().len();
    env.ecw()
        .args([
            "api",
            "GET",
            "/jsp/jspnew/home.jsp",
            "--profile",
            "home",
            "--org",
            "clinic",
        ])
        .assert()
        .code(3);
    assert_eq!(env.mock.requests().len(), before);
}

#[test]
fn a_second_login_needs_overwrite_and_logout_removes_it() {
    let env = Env::new();
    env.login(PASSWORD).success();
    env.login(PASSWORD).code(2);
    env.ecw()
        .args([
            "-q",
            "auth",
            "login",
            "--profile",
            "home",
            "--org",
            "clinic",
            "--username",
            USERNAME,
            "--stdin",
            "--overwrite",
        ])
        .write_stdin(PASSWORD)
        .assert()
        .success();
    let out = env
        .ecw()
        .args(["auth", "logout", "--profile", "home", "--org", "clinic", "--json"])
        .assert()
        .success();
    assert_eq!(json_of(&out)["session_removed"], true);
    env.ecw()
        .args(["orgs", "remove", "clinic", "--json"])
        .assert()
        .success();
}

#[test]
fn a_practice_with_a_stored_sign_in_is_not_removed() {
    let env = Env::new();
    env.login(PASSWORD).success();
    env.ecw().args(["orgs", "remove", "clinic"]).assert().code(2);
    env.ecw()
        .args(["profiles", "remove", "home", "--force", "--json"])
        .assert()
        .success()
        .stdout(predicates::str::contains("clinic"));
    env.ecw().args(["orgs", "remove", "clinic"]).assert().success();
}

#[test]
fn reads_stay_on_the_portal_and_send_only_get() {
    let env = Env::new();
    env.login(PASSWORD).success();
    let before = env.mock.requests().len();
    for path in [
        "https://example.org/portal1/x",
        "jsp/x.jsp",
        "http://127.0.0.1:1/portal1/x",
    ] {
        env.ecw()
            .args(["api", "GET", path, "--profile", "home", "--org", "clinic"])
            .assert()
            .code(2);
    }
    env.ecw()
        .args([
            "api",
            "POST",
            "/jsp/jspnew/home.jsp",
            "--profile",
            "home",
            "--org",
            "clinic",
        ])
        .assert()
        .code(2);
    assert_eq!(env.mock.requests().len(), before, "nothing was sent");
}

#[test]
fn orgs_check_reads_the_page_and_the_list() {
    // healow's list, served by a one-shot server on 127.0.0.1.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        for stream in listener.incoming().flatten().take(2) {
            let mut stream = stream;
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let body = r#"{"resourceType":"Bundle","type":"collection","entry":[
                {"resource":{"resourceType":"Endpoint","id":"ABCDEF","name":"Example Clinic"}},
                {"resource":{"resourceType":"Organization","id":"ABCDEF","name":"Example Clinic"}}]}"#;
            let _ = stream.write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            );
        }
    });
    let env = Env::new();
    let out = env
        .ecw()
        .env("ECW_TEST_HEALOW_URL", format!("http://127.0.0.1:{port}/list"))
        .args(["orgs", "check", "clinic", "--json"])
        .assert()
        .success();
    let v = json_of(&out);
    assert_eq!(v["schema"], "org-check/v1");
    assert_eq!(v["practice_name"], "Example Clinic");
    assert_eq!(v["practice_code"], "ABCDEF");
    assert_eq!(v["patient_api"], true);
}

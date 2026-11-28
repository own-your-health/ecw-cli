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

fn signed_in() -> Env {
    let env = Env::new();
    env.login(PASSWORD).success();
    env
}

fn lines(out: &assert_cmd::assert::Assert) -> Vec<Value> {
    String::from_utf8_lossy(&out.get_output().stdout)
        .lines()
        .map(|l| serde_json::from_str(l).expect("an NDJSON line"))
        .collect()
}

const WHO: [&str; 4] = ["--profile", "home", "--org", "clinic"];

#[test]
fn the_export_streams_the_health_record_and_the_documents() {
    let env = signed_in();
    let out = env
        .ecw()
        .args(["records", "export", "--ndjson"])
        .args(WHO)
        .assert()
        .success();
    let l = lines(&out);
    let header = &l[0];
    assert_eq!(header["schema"], "records-stream/v1");
    assert_eq!(header["method"], "portal");
    assert_eq!(header["patient"]["id"], "E-0001");
    assert_eq!(header["organization"]["id"], "ecw-clinic");
    assert_eq!(header["organization"]["name"], "Example Clinic");
    assert_eq!(header["organization"]["vendor"], "eclinicalworks");

    let of = |t: &str| l.iter().filter(|v| v["resourceType"] == t).collect::<Vec<_>>();
    let refs = of("DocumentReference");
    let ccda = refs.iter().find(|r| r["id"] == "ccda").expect("the health record");
    assert_eq!(ccda["type"]["coding"][0]["code"], "34133-9");
    assert_eq!(ccda["subject"]["reference"], "Patient/E-0001");
    assert_eq!(ccda["context"]["period"]["start"], "2020-01-02");
    let letter = refs.iter().find(|r| r["id"] == "doc-101").expect("the letter");
    assert_eq!(letter["description"], "Example letter");
    assert_eq!(letter["content"][0]["attachment"]["contentType"], "application/pdf");
    assert_eq!(letter["context"]["period"]["start"], "2020-01-03");

    let bins = of("Binary");
    let xml = bins.iter().find(|b| b["id"] == "ccda").unwrap();
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(xml["data"].as_str().unwrap())
        .unwrap();
    assert!(String::from_utf8_lossy(&bytes).contains("<ClinicalDocument"));

    // The image the portal fails to serve is a skip, not a failed export.
    let trailer = l.last().unwrap();
    assert_eq!(trailer["schema"], "records-stream-end/v1");
    assert_eq!(trailer["complete"], true);
    assert_eq!(trailer["counts"]["DocumentReference"], 2);
    assert_eq!(trailer["counts"]["Binary"], 2);
    assert_eq!(trailer["counts"]["Patient"], 1);
    assert_eq!(trailer["counts"]["Organization"], 1);
    assert_eq!(trailer["skipped"].as_array().unwrap().len(), 1);
    assert_eq!(trailer["skipped"][0]["id"], "doc-102");

    // The steps in the page's order, every post with the page's token.
    let reqs = env.mock.requests();
    let at = |p: &str| {
        reqs.iter()
            .position(|r| r.contains(p))
            .unwrap_or_else(|| panic!("{p}: {reqs:?}"))
    };
    assert!(at("requestPHR.jsp") < at("renderPHR.jsp"));
    assert!(at("renderPHR.jsp") < at("downloadPHR.jsp"));
}

#[test]
fn a_patient_that_is_not_the_logins_is_exit_4_before_any_output() {
    let env = signed_in();
    let out = env
        .ecw()
        .args(["records", "export", "--ndjson", "--patient", "E-9999"])
        .args(WHO)
        .assert()
        .code(4);
    assert!(out.get_output().stdout.is_empty());
    env.ecw()
        .args(["records", "export", "--ndjson", "--patient", "E-0001"])
        .args(WHO)
        .assert()
        .success();
}

#[test]
fn no_health_record_is_exit_4() {
    let env = signed_in();
    env.mock.no_record();
    let out = env
        .ecw()
        .args(["records", "export", "--ndjson"])
        .args(WHO)
        .assert()
        .code(4);
    assert!(out.get_output().stdout.is_empty());
}

#[test]
fn the_export_signs_in_again_when_the_session_ended() {
    let env = signed_in();
    env.mock.expire();
    let out = env
        .ecw()
        .args(["-q", "records", "export", "--ndjson"])
        .args(WHO)
        .assert()
        .success();
    assert_eq!(lines(&out).last().unwrap()["complete"], true);
    assert_eq!(env.mock.sign_ins(), 2);
}

#[test]
fn patients_list_names_the_logins_patient() {
    let env = signed_in();
    let out = env
        .ecw()
        .args(["patients", "list", "--json"])
        .args(WHO)
        .assert()
        .success();
    let v = json_of(&out);
    assert_eq!(v["schema"], "patient-list/v1");
    assert_eq!(v["items"][0]["id"], "E-0001");
    assert_eq!(v["items"][0]["organization"], "ecw-clinic");
}

#[test]
fn documents_list_and_download() {
    let env = signed_in();
    let out = env
        .ecw()
        .args(["documents", "list", "--json"])
        .args(WHO)
        .assert()
        .success();
    let v = json_of(&out);
    assert_eq!(v["schema"], "document-list/v1");
    let ids: Vec<&str> = v["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        ["ccda", "doc-102", "doc-101"],
        "the health record, then newest first"
    );

    let ranged = env
        .ecw()
        .args(["documents", "list", "--json", "--since", "2020-01-04"])
        .args(WHO)
        .assert()
        .success();
    assert_eq!(json_of(&ranged)["items"].as_array().unwrap().len(), 1);

    let dir = tmp();
    let file = dir.join("letter.pdf");
    let saved = env
        .ecw()
        .args([
            "documents",
            "download",
            "doc-101",
            "-o",
            file.to_str().unwrap(),
            "--json",
        ])
        .args(WHO)
        .assert()
        .success();
    assert_eq!(json_of(&saved)["schema"], "document-download/v1");
    assert!(std::fs::read(&file).unwrap().starts_with(b"%PDF"));

    env.ecw()
        .args(["documents", "download", "doc-999", "-o", file.to_str().unwrap()])
        .args(WHO)
        .assert()
        .code(4);

    let all = dir.join("all");
    let batch = env
        .ecw()
        .args(["documents", "download", "--all", "-o", all.to_str().unwrap(), "--json"])
        .args(WHO)
        .assert()
        .success();
    let b = json_of(&batch);
    assert_eq!(b["items"].as_array().unwrap().len(), 2, "{b}");
    assert_eq!(b["skipped"].as_array().unwrap().len(), 1, "{b}");
    assert!(all.join("ccda.xml").exists());
    assert!(all.join("2020-01-03-doc-101.pdf").exists());
}

#[test]
fn reading_commands_need_a_profile_and_a_practice() {
    let env = Env::new();
    env.ecw()
        .args(["records", "export", "--ndjson", "--org", "clinic"])
        .assert()
        .code(2);
    env.ecw()
        .args(["records", "export", "--ndjson", "--profile", "home"])
        .assert()
        .code(2);
    env.ecw().args(["records", "export"]).args(WHO).assert().code(2);
    // Not signed in yet.
    env.ecw()
        .args(["records", "export", "--ndjson"])
        .args(WHO)
        .assert()
        .code(3);
}

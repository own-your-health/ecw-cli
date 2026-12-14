//! The sign-in and reads against the mock portal (tests/support), through
//! the binary. Every run uses an empty test keychain service and a temp
//! config, so nothing here reads the owner's keychain or vault, and the
//! portal is a server on 127.0.0.1.

mod support;
mod support_bin;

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
        let mut cmd = support_bin::command();
        cmd.env("ECW_KEYCHAIN_SERVICE", "piekstra.ecw.hermetic-tests")
            .env("ECW_TEST_KEYS", "1")
            .env("XDG_CONFIG_HOME", &self.config)
            // A config write takes its lock under HOME.
            .env("HOME", self.config.join("home"))
            .env("ECW_TEST_PORTAL_ROOT", &self.mock.root);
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
    assert_eq!(e["error"]["reason"], "password_refused");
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
        .success();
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

/// The synthetic patient's id, as ecw derives it for the test practice.
fn patient() -> String {
    ecw::records::patient_id("/portal1", "2.999.1", "E-0001")
}

fn skips(trailer: &Value) -> Vec<(String, String)> {
    trailer["skipped"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            (
                s["id"].as_str().unwrap().to_string(),
                s["code"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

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
    assert_eq!(header["patient"]["id"], patient());
    assert_eq!(header["organization"]["id"], "ecw-clinic");
    assert_eq!(header["organization"]["name"], "Example Clinic");
    assert_eq!(header["organization"]["vendor"], "eclinicalworks");
    // The practice's own patient id never leaves the C-CDA.
    let text = String::from_utf8_lossy(&out.get_output().stdout).into_owned();
    let outside_ccda: String = l
        .iter()
        .filter(|v| v["resourceType"] != "Binary")
        .map(|v| v.to_string())
        .collect();
    assert!(!outside_ccda.contains("E-0001"), "{text}");

    for v in l.iter().filter(|v| v.get("resourceType").is_some()) {
        assert_eq!(v["meta"]["source"], "ecw:portal", "{v}");
        assert_eq!(v["meta"]["tag"][0]["code"], "mapped-from-patient-portal");
        assert!(v["meta"]["lastUpdated"].is_string(), "{v}");
    }

    let of = |t: &str| l.iter().filter(|v| v["resourceType"] == t).collect::<Vec<_>>();
    let refs = of("DocumentReference");
    let ccda = refs.iter().find(|r| r["id"] == "ccda").expect("the health record");
    assert_eq!(ccda["type"]["coding"][0]["code"], "34133-9");
    assert_eq!(ccda["subject"]["reference"], format!("Patient/{}", patient()));
    assert_eq!(ccda["date"], "1111-11-11T00:00:00Z");
    assert_eq!(ccda["meta"]["lastUpdated"], "1111-11-11T00:00:00Z");
    assert_eq!(ccda["category"][0]["text"], "health record");
    let letter = refs.iter().find(|r| r["id"] == "doc-101").expect("the letter");
    assert_eq!(letter["description"], "Example letter");
    assert_eq!(letter["category"][0]["text"], "Letter");
    assert_eq!(letter["date"], "2020-01-03T00:00:00Z");
    assert_eq!(letter["content"][0]["attachment"]["contentType"], "application/pdf");

    let bins = of("Binary");
    let xml = bins.iter().find(|b| b["id"] == "ccda").unwrap();
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(xml["data"].as_str().unwrap())
        .unwrap();
    assert!(String::from_utf8_lossy(&bytes).contains("<ClinicalDocument"));
    let letter_bin = bins.iter().find(|b| b["id"] == "doc-101").unwrap();
    assert_eq!(letter_bin["meta"]["lastUpdated"], "2020-01-03T00:00:00Z");

    // Both grid pages were read. The image the portal fails to serve and
    // the "report" that is an error page are skips, not a failed export.
    let trailer = l.last().unwrap();
    assert_eq!(trailer["schema"], "records-stream-end/v1");
    assert_eq!(trailer["complete"], true);
    assert_eq!(trailer["counts"]["DocumentReference"], 2);
    assert_eq!(trailer["counts"]["Binary"], 2);
    assert_eq!(trailer["counts"]["Patient"], 1);
    assert_eq!(trailer["counts"]["Organization"], 1);
    let mut sk = skips(trailer);
    sk.sort();
    assert_eq!(
        sk,
        [
            ("doc-102".to_string(), "upstream".to_string()),
            ("doc-103".to_string(), "verify_failed".to_string())
        ]
    );

    // The steps in the page's order.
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
fn since_bounds_the_published_documents() {
    let env = signed_in();
    let out = env
        .ecw()
        .args(["records", "export", "--ndjson", "--since", "2020-01-04"])
        .args(WHO)
        .assert()
        .success();
    let l = lines(&out);
    assert_eq!(l[0]["since"], "2020-01-04");
    assert_eq!(l[0]["since_unbounded"], serde_json::json!(["Organization", "Patient"]));
    let ids: Vec<&str> = l
        .iter()
        .filter(|v| v["resourceType"] == "DocumentReference")
        .map(|v| v["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["ccda"], "the letter is older; the other two are skips");
    env.ecw()
        .args(["records", "export", "--ndjson", "--since", "2020-13-01"])
        .args(WHO)
        .assert()
        .code(2);
}

#[test]
fn the_export_can_go_to_a_directory_on_a_test_server() {
    let env = signed_in();
    let dir = tmp();
    let out = env
        .ecw()
        .args(["records", "export", "--json", "-o", dir.to_str().unwrap()])
        .args(WHO)
        .assert()
        .success();
    let v = json_of(&out);
    assert_eq!(v["schema"], "records-export/v1");
    assert_eq!(v["complete"], true);
    assert!(dir.join("records.ndjson").exists());
}

#[test]
fn json_with_ndjson_is_a_usage_error_before_any_request() {
    let env = signed_in();
    let before = env.mock.requests().len();
    env.ecw()
        .args(["records", "export", "--ndjson", "--json"])
        .args(WHO)
        .assert()
        .code(2);
    assert_eq!(env.mock.requests().len(), before);
}

#[test]
fn a_patient_that_is_not_the_logins_is_exit_4_before_any_output() {
    let env = signed_in();
    let out = env
        .ecw()
        .args([
            "records",
            "export",
            "--ndjson",
            "--patient",
            "e000000000000000000000000",
        ])
        .args(WHO)
        .assert()
        .code(4);
    assert!(out.get_output().stdout.is_empty());
    // The error does not repeat the value given.
    assert!(!String::from_utf8_lossy(&out.get_output().stderr).contains("e000000000000000000000000"));
    env.ecw()
        .args(["records", "export", "--ndjson", "--patient", &patient()])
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
fn a_session_that_ends_between_the_record_steps_runs_all_three_again() {
    let env = signed_in();
    env.mock.end_on_render();
    let out = env
        .ecw()
        .args(["-q", "records", "export", "--ndjson"])
        .args(WHO)
        .assert()
        .success();
    let l = lines(&out);
    assert!(l.iter().any(|v| v["resourceType"] == "Binary" && v["id"] == "ccda"));
    assert_eq!(env.mock.sign_ins(), 2, "one sign-in for the run, not one per step");
    let requests = env
        .mock
        .requests()
        .iter()
        .filter(|r| r.contains("requestPHR.jsp"))
        .count();
    assert_eq!(requests, 2);
}

#[test]
fn a_failed_sign_in_mid_export_is_the_runs_only_one() {
    let env = signed_in();
    env.mock.end_on_file();
    let out = env
        .ecw()
        .args(["-q", "records", "export", "--ndjson"])
        .args(WHO)
        .assert()
        .failure();
    assert_eq!(env.mock.sign_ins(), 2, "the stored sign-in, then one attempt");
    let l = lines(&out);
    assert_eq!(l.last().unwrap()["complete"], false);
    let files = |r: &String| r.contains("ftpdataservlet");
    let asked = env.mock.requests().iter().filter(|r| files(r)).count();
    assert_eq!(asked, 1, "no other document was asked for");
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
    assert_eq!(v["items"][0]["id"], patient());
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
        ["ccda", "doc-103", "doc-102", "doc-101"],
        "the health record, then newest first"
    );
    assert_eq!(v["items"][3]["file"], "2020-01-03-doc-101.pdf");
    assert_eq!(v["items"][3]["category"], "Letter");

    let limited = env
        .ecw()
        .args(["documents", "list", "--json", "--limit", "1"])
        .args(WHO)
        .assert()
        .success();
    let lv = json_of(&limited);
    assert_eq!(lv["items"].as_array().unwrap().len(), 1);
    assert_eq!(lv["total"], 4, "total counts what --limit left out");

    let ranged = env
        .ecw()
        .args(["documents", "list", "--json", "--since", "2020-01-04"])
        .args(WHO)
        .assert()
        .success();
    assert_eq!(json_of(&ranged)["items"].as_array().unwrap().len(), 2);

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
    let sv = json_of(&saved);
    assert_eq!(sv["schema"], "document-download/v1");
    assert_eq!(sv["file"], "letter.pdf");
    assert!(std::fs::read(&file).unwrap().starts_with(b"%PDF"));

    // Without -o, its own name in the current directory; `get` is `download`.
    env.ecw()
        .current_dir(&dir)
        .args(["-q", "documents", "get", "doc-101"])
        .args(WHO)
        .assert()
        .success();
    assert!(dir.join("2020-01-03-doc-101.pdf").exists());

    let piped = env
        .ecw()
        .args(["documents", "download", "doc-101", "-o", "-"])
        .args(WHO)
        .assert()
        .success();
    assert!(piped.get_output().stdout.starts_with(b"%PDF"));

    env.ecw()
        .args(["documents", "download", "doc-103", "-o", file.to_str().unwrap()])
        .args(WHO)
        .assert()
        .code(5);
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
    let mut codes: Vec<&str> = b["skipped"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["code"].as_str().unwrap())
        .collect();
    codes.sort();
    assert_eq!(codes, ["upstream", "verify_failed"], "{b}");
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

/// A run that started with one sign-in never writes over a newer one, which
/// can be another account's, and a profile that was removed and added again
/// gets nothing.
#[test]
fn a_read_never_writes_over_a_newer_sign_in() {
    let w = signed_in();
    let who = ["--profile", "home", "--org", "clinic"];
    let status = || -> Value {
        let out = w.ecw().args(["auth", "status", "--json"]).args(who).assert().success();
        serde_json::from_slice(&out.get_output().stdout).unwrap()
    };
    let read = ["api", "GET", "/jsp/jspnew/home.jsp"];
    let before = status()["signed_in_at"].clone();
    // The password is read from a variable: the commands run while a read waits.
    let mut commands = [w.ecw(), w.ecw()];
    commands[0].args(["auth", "logout"]).args(who);
    commands[1]
        .env("ECW_E2E_PASSWORD", PASSWORD)
        .args([
            "auth",
            "login",
            "--username",
            USERNAME,
            "--from-env",
            "ECW_E2E_PASSWORD",
        ])
        .args(who);
    let (tell, codes) = std::sync::mpsc::channel();
    w.mock.meanwhile(move || {
        // A sign-in is told from another by when it was made, to the second.
        std::thread::sleep(std::time::Duration::from_millis(1100));
        for mut c in commands {
            let _ = tell.send(c.output().unwrap().status.code());
        }
        std::thread::sleep(std::time::Duration::from_millis(1100));
    });
    w.ecw().args(read).args(who).assert().success();
    assert_eq!(codes.iter().collect::<Vec<_>>(), [Some(0), Some(0)]);
    let s = status();
    assert_ne!(s["signed_in_at"], before, "{s}");
    // Its own session was dead by then: it went on with the new sign-in's.
    assert_eq!(w.mock.sign_ins(), 2);

    let mut commands = [w.ecw(), w.ecw()];
    commands[0].args(["profiles", "remove", "home", "--force"]);
    commands[1].args(["profiles", "add", "home"]);
    let (tell, codes) = std::sync::mpsc::channel();
    w.mock.meanwhile(move || {
        for mut c in commands {
            let _ = tell.send(c.output().unwrap().status.code());
        }
    });
    w.ecw().args(read).args(who).assert().success();
    assert_eq!(codes.iter().collect::<Vec<_>>(), [Some(0), Some(0)]);
    assert_eq!(status()["credential_in_keychain"], false);
}

/// A sign-in whose profile was removed meanwhile stores nothing, also when one
/// of its name was added again.
#[test]
fn a_sign_in_stores_nothing_for_a_profile_removed_meanwhile() {
    for added_again in [false, true] {
        let w = Env::new();
        let mut commands = vec![w.ecw()];
        commands[0].args(["profiles", "remove", "home", "--force"]);
        if added_again {
            commands.push(w.ecw());
            commands[1].args(["profiles", "add", "home"]);
        }
        let (tell, codes) = std::sync::mpsc::channel();
        w.mock.meanwhile(move || {
            for mut c in commands {
                let _ = tell.send(c.output().unwrap().status.code());
            }
        });
        w.ecw()
            .args(["auth", "login", "--username", USERNAME, "--stdin"])
            .args(["--profile", "home", "--org", "clinic"])
            .write_stdin(PASSWORD)
            .assert()
            .failure();
        assert!(codes.iter().all(|c| c == Some(0)));
        if !added_again {
            w.ecw().args(["-q", "profiles", "add", "home"]).assert().success();
        }
        let out = w
            .ecw()
            .args(["auth", "status", "--json"])
            .args(["--profile", "home", "--org", "clinic"])
            .assert()
            .success();
        let s: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
        assert_eq!(s["credential_in_keychain"], false, "{s}");
        let vault = std::fs::read_dir(w.config.join("ecw/vault"))
            .into_iter()
            .flatten()
            .flatten();
        assert_eq!(
            vault
                .filter(|f| f.path().extension().is_some_and(|e| e == "pkv"))
                .count(),
            0
        );
    }
}

/// One read, and `auth status` after it: the exit code, `error.reason`, and the
/// status.
fn read_then_status(w: &Env) -> (Option<i32>, Value, Value) {
    let json = |args: &[&str]| {
        let out = w.ecw().args(args).args(WHO).output().unwrap();
        let v: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
        (out.status.code(), v)
    };
    let (code, v) = json(&["patients", "list", "--json"]);
    let (_, status) = json(&["auth", "status", "--json"]);
    (code, v["error"]["reason"].clone(), status)
}

/// A password that the portal did not take is sent once, whatever runs after it:
/// refused, the account locked, or twice without an answer. Why is in `auth
/// status`. A server error judged nothing, and stops nothing.
#[test]
fn a_password_that_did_not_sign_in_is_sent_once() {
    type Fault = fn(&mut support::State);
    let faults: [(Fault, i32, &str, &str); 6] = [
        (|s| s.password = Some("another one"), 3, "refused", "password_refused"),
        (|s| s.locked = true, 3, "locked", "account_locked"),
        (|s| s.asks_for_code = true, 3, "needs_person", "password_needs_person"),
        (|s| s.no_answer = true, 5, "outcome_unknown", "password_outcome_unknown"),
        // The portal took the password, and its dashboard says nothing.
        (
            |s| (s.lands, s.dashboard_status) = (Some("home.jsp"), Some("500 Internal Server Error")),
            5,
            "outcome_unknown",
            "password_outcome_unknown",
        ),
        (
            |s| (s.lands, s.dashboard_status) = (Some("home.jsp"), Some("429 Too Many Requests")),
            5,
            "outcome_unknown",
            "password_outcome_unknown",
        ),
    ];
    for (fault, code, why, reason) in faults {
        let w = signed_in();
        let set = |change: Fault| change(&mut w.mock.state.lock().unwrap());
        w.mock.expire();
        set(fault);
        let (first, said, status) = read_then_status(&w);
        assert_eq!(first, Some(code), "{why}");
        // The try itself says the same as the commands it stops.
        let says = why != "outcome_unknown";
        assert_eq!(said, if says { reason.into() } else { Value::Null });
        assert_eq!(status["authenticated"], false, "{status}");
        assert_eq!(status["password_block"]["reason"], reason, "{status}");
        assert!(status["password_block"].get("password_id").is_none(), "{status}");
        // One without an answer may be tried once more, later.
        assert_eq!(
            status["password_block"].get("again_at").is_some(),
            why == "outcome_unknown"
        );
        for _ in 0..2 {
            let (again, said, _) = read_then_status(&w);
            assert_eq!((again, said), (Some(3), reason.into()));
        }
        assert_eq!(w.mock.sign_ins(), 2, "the sign-in and one try: {why}");

        // A person has it sent once more: not without being asked, and the record
        // stays while nothing judges the password.
        set(|s| {
            (s.password, s.locked, s.no_answer, s.asks_for_code) = (None, false, false, false);
            (s.lands, s.dashboard_status) = (None, None);
            s.sign_in_broken = true;
        });
        w.ecw().args(["auth", "retry"]).args(WHO).assert().code(6);
        assert_eq!(w.mock.sign_ins(), 2);
        let retry = || w.ecw().args(["auth", "retry", "--force", "--json"]).args(WHO).assert();
        retry().code(5);
        assert_eq!(w.mock.sign_ins(), 3);
        let (stopped, said, after) = read_then_status(&w);
        assert_eq!((stopped, said), (Some(3), reason.into()));
        assert_eq!(after["password_block"], status["password_block"]);
        assert_eq!(w.mock.sign_ins(), 3);

        set(|s| s.sign_in_broken = false);
        let done = json_of(&retry().success());
        assert_eq!((&done["org"], &done["sent"]), (&"clinic".into(), &true.into()));
        assert_eq!(w.mock.sign_ins(), 4);
        let (after, _, status) = read_then_status(&w);
        assert_eq!((after, &status["password_block"]), (Some(0), &Value::Null));
        // Nothing is left to retry, and nothing is sent.
        let again = json_of(&retry().success());
        assert_eq!((&again["signed_in"], &again["sent"]), (&true.into(), &false.into()));
        assert_eq!(w.mock.sign_ins(), 4);
    }

    let w = signed_in();
    w.mock.expire();
    w.mock.state.lock().unwrap().sign_in_broken = true;
    for sign_ins in [2, 3] {
        let (code, _, status) = read_then_status(&w);
        assert_eq!((code, &status["password_block"]), (Some(5), &Value::Null));
        assert_eq!(w.mock.sign_ins(), sign_ins);
    }
}

/// A portal that lands a sign-in elsewhere than on its dashboard is signed in
/// when the dashboard reads after it. `auth login` stores nothing while the
/// portal asks for a step of the person's.
#[test]
fn only_the_dashboard_shows_a_session() {
    let w = Env::new();
    w.mock.state.lock().unwrap().asks_for_code = true;
    let said = w.login(PASSWORD).code(3);
    let said = json_of(&said).to_string();
    assert!(said.contains("/jsp/jspnew/template.jsp"), "{said}");
    assert!(said.contains("ecw auth login --overwrite"), "{said}");
    let (_, _, status) = read_then_status(&w);
    assert_eq!(status["credential_in_keychain"], false, "{status}");

    w.mock.state.lock().unwrap().asks_for_code = false;
    w.mock.state.lock().unwrap().lands = Some("home.jsp");
    w.login(PASSWORD).success();
    let (read, _, status) = read_then_status(&w);
    assert_eq!((read, &status["home"]), (Some(0), &"/jsp/jspnew/home.jsp".into()));
}

/// The run that meets a step of the person's says what to do, as the commands it
/// stops do.
#[test]
fn a_step_of_the_persons_is_named_at_once() {
    let w = signed_in();
    w.mock.expire();
    w.mock.state.lock().unwrap().asks_for_code = true;
    let remedy = || {
        let out = w.ecw().args(["patients", "list", "--json"]).args(WHO).assert().code(3);
        json_of(&out)["error"]["remedy"].as_str().unwrap().to_string()
    };
    let first = remedy();
    assert!(
        first.contains("ecw auth retry --profile home --org clinic") && first.contains("a code each time"),
        "{first}"
    );
    assert_eq!(remedy(), first);
    assert_eq!(w.mock.sign_ins(), 2);
}

/// The portal changes the session's cookie while the first write-back of a run
/// fails. The next one stores it, so the next command goes on with the session.
#[test]
fn cookies_whose_write_failed_are_stored_by_the_next_write() {
    let w = signed_in();
    let config = w.config.join("ecw/config.json");
    let kept = std::fs::read(&config).unwrap();
    let state = w.mock.state.clone();
    state.lock().unwrap().rotate_session = true;
    w.mock.on_request("requestPHR.jsp", move || {
        std::fs::write(&config, "not a config").unwrap();
        let mend: support::Change = Box::new(move || std::fs::write(&config, kept).unwrap());
        state.lock().unwrap().on_request = Some(("renderPHR.jsp", mend));
    });
    let out = w
        .ecw()
        .args(["records", "export", "--ndjson"])
        .args(WHO)
        .assert()
        .success();
    let said = String::from_utf8_lossy(&out.get_output().stderr).to_string();
    assert!(said.contains("warning"), "{said}");
    assert_eq!(read_then_status(&w).0, Some(0));
    assert_eq!(w.mock.sign_ins(), 1);
}

/// The session another run stored has ended too by the time this one reads with
/// it: then this one signs in, once.
#[test]
fn a_session_taken_from_another_run_can_have_ended() {
    let w = signed_in();
    w.mock.expire();
    let read = || {
        let mut c = w.ecw();
        c.args(["api", "GET", "/jsp/jspnew/home.jsp"]).args(WHO);
        c
    };
    let (mut other, state) = (read(), w.mock.state.clone());
    let (tell, code) = std::sync::mpsc::channel();
    w.mock.meanwhile(move || {
        tell.send(other.output().unwrap().status.code()).unwrap();
        state.lock().unwrap().session = None;
    });
    read().assert().success();
    assert_eq!(code.recv().unwrap(), Some(0));
    assert_eq!(w.mock.sign_ins(), 3, "a person's, the other run's and this one's");
}

/// Another run signs in between the health record's request and render steps.
/// The portal keeps them on the session, so all three run again on that one.
#[test]
fn the_record_steps_run_again_on_a_session_another_run_stored() {
    let w = signed_in();
    let mut other = w.ecw();
    other.args(["api", "GET", "/jsp/jspnew/home.jsp"]).args(WHO);
    let state = w.mock.state.clone();
    let (tell, code) = std::sync::mpsc::channel();
    w.mock.on_request("renderPHR.jsp", move || {
        state.lock().unwrap().session = None;
        tell.send(other.output().unwrap().status.code()).unwrap();
    });
    let out = w
        .ecw()
        .args(["-q", "records", "export", "--ndjson"])
        .args(WHO)
        .assert()
        .success();
    assert_eq!(code.recv().unwrap(), Some(0));
    assert_eq!(lines(&out).last().unwrap()["complete"], true);
    assert_eq!(w.mock.sign_ins(), 2, "the other run's");
    let asked = w.mock.requests();
    assert_eq!(asked.iter().filter(|r| r.contains("requestPHR.jsp")).count(), 2);
}

/// `auth retry` whose sign-in could not be stored is an error: the record is
/// still there and stops the next command.
#[test]
fn a_retry_that_cannot_be_stored_did_not_work() {
    let w = signed_in();
    w.mock.expire();
    w.mock.state.lock().unwrap().password = Some("another one");
    assert_eq!(read_then_status(&w).0, Some(3));
    w.mock.state.lock().unwrap().password = None;
    let config = w.config.join("ecw/config.json");
    let kept = std::fs::read(&config).unwrap();
    let broken = config.clone();
    w.mock.on_request("dashboard.jsp", move || {
        std::fs::write(&broken, "not a config").unwrap()
    });
    let out = w
        .ecw()
        .args(["-q", "auth", "retry", "--force"])
        .args(WHO)
        .assert()
        .failure();
    let said = String::from_utf8_lossy(&out.get_output().stderr).to_string();
    assert!(said.contains("could not be stored"), "{said}");
    std::fs::write(&config, kept).unwrap();
    assert_eq!(read_then_status(&w).0, Some(3));
}

/// `documents download --all` stops where its sign-in cannot be renewed, rather
/// than skip every file that is left.
#[test]
fn a_download_that_cannot_sign_in_again_stops() {
    let w = signed_in();
    w.mock.end_on_file();
    let dir = w.config.join("downloads");
    let mut download = w.ecw();
    download
        .args(["documents", "download", "--all", "-o"])
        .arg(&dir)
        .args(WHO);
    download.assert().code(5);
    let asked = w.mock.requests();
    assert_eq!(asked.iter().filter(|r| r.contains("ftpdataservlet")).count(), 1);
    assert_eq!(w.mock.sign_ins(), 2);
}

/// Another run signs in again while this one waits for its answer: this one takes
/// the session that run stored, sends no second password, and leaves the newer
/// cookies in the vault.
#[test]
fn two_runs_sign_in_again_once() {
    let w = signed_in();
    w.mock.expire();
    let read = || {
        let mut c = w.ecw();
        c.args(["api", "GET", "/jsp/jspnew/home.jsp"]).args(WHO);
        c
    };
    let mut other = read();
    let (tell, code) = std::sync::mpsc::channel();
    w.mock
        .meanwhile(move || tell.send(other.output().unwrap().status.code()).unwrap());
    read().assert().success();
    assert_eq!(code.recv().unwrap(), Some(0));
    assert_eq!(w.mock.sign_ins(), 2);
    read().assert().success();
    assert_eq!(w.mock.sign_ins(), 2, "the stored session is the live one");
}

/// The password changed, and a person stores the new one while a run waits with
/// the old one in hand: the run never sends that.
#[test]
fn a_run_never_sends_a_password_that_was_replaced() {
    let w = signed_in();
    w.mock.expire();
    w.mock.state.lock().unwrap().password = Some("another one");
    let mut login = w.ecw();
    login
        .env("ECW_E2E_PASSWORD", "another one")
        .args(["auth", "login", "--overwrite", "--username", USERNAME])
        .args(["--from-env", "ECW_E2E_PASSWORD"])
        .args(WHO);
    let (tell, code) = std::sync::mpsc::channel();
    w.mock
        .meanwhile(move || tell.send(login.output().unwrap().status.code()).unwrap());
    let (read, _, status) = read_then_status(&w);
    assert_eq!((code.recv().unwrap(), read), (Some(0), Some(0)));
    assert_eq!(status["password_block"], Value::Null);
    assert_eq!(w.mock.sign_ins(), 2, "the two sign-ins of a person");
}

/// A run that signed in again with the password goes on writing its sign-in
/// back: that is now the one it started with. The answer that comes late tells
/// the first write from the last one.
#[test]
fn a_run_that_signed_in_again_keeps_its_later_reads_too() {
    let w = signed_in();
    let who = ["--profile", "home", "--org", "clinic"];
    // The new sign-in is in another second than the first one, which tells them apart.
    std::thread::sleep(std::time::Duration::from_millis(1100));
    w.mock.expire();
    let late = std::time::Duration::from_secs(3);
    w.mock.state.lock().unwrap().slow = Some(("renderPHR.jsp", late));
    let mut export = w.ecw();
    export.args(["-q", "records", "export", "--ndjson"]).args(who);
    export.assert().success();
    let out = w.ecw().args(["auth", "status", "--json"]).args(who).assert().success();
    let s: Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    let at = |key: &str| secs(s[key].as_str().unwrap());
    assert!(at("used_at") >= at("signed_in_at") + 2, "{s}");
}

/// An RFC 3339 time in UTC as seconds into its month.
fn secs(t: &str) -> u64 {
    let of = |i: usize| t[i..i + 2].parse::<u64>().unwrap();
    of(8) * 86_400 + of(11) * 3600 + of(14) * 60 + of(17)
}

/// A read whose sign-in could not be put back went through all the same: its
/// output and exit 0, with a warning.
#[test]
fn a_read_whose_sign_in_cannot_be_kept_succeeds_with_a_warning() {
    let w = signed_in();
    let read = |quiet: &[&str]| {
        let args = [
            "api",
            "GET",
            "/jsp/jspnew/home.jsp",
            "--profile",
            "home",
            "--org",
            "clinic",
        ];
        let out = w.ecw().args(args).args(quiet).assert().success().get_output().clone();
        (out.stdout, String::from_utf8(out.stderr).unwrap())
    };
    let (normal, said) = read(&[]);
    assert!(!said.contains("warning"), "{said}");
    let config = w.config.join("ecw/config.json");
    let kept = std::fs::read(&config).unwrap();
    for (quiet, warnings) in [(&[][..], 1), (&["-q"], 0)] {
        let broken = config.clone();
        w.mock
            .meanwhile(move || std::fs::write(&broken, "not a config").unwrap());
        let (out, said) = read(quiet);
        assert_eq!(out, normal);
        let said = said.matches("the sign-in's changes were not stored").count();
        assert_eq!(said, warnings, "{quiet:?}");
        std::fs::write(&config, &kept).unwrap();
        assert_eq!(read(&[]).0, normal);
    }
}

/// What v0.1.0 stored (`fixtures/written-by-v0.1.0.json`) is there with no
/// sign-in and no new key. A rename moves none of it, and the config keeps the
/// shape v0.1.0 reads until then.
#[test]
fn what_an_earlier_release_stored_works_without_a_new_sign_in() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let w = Env::new();
    let old: Value = serde_json::from_str(include_str!("fixtures/written-by-v0.1.0.json")).unwrap();
    let dir = w.config.join("ecw");
    let vault = dir.join("vault");
    std::fs::write(dir.join("config.json"), old["config"].to_string()).unwrap();
    std::fs::create_dir_all(vault.join("test-keys")).unwrap();
    std::fs::write(vault.join("test-keys/vault-key"), old["vault_key"].as_str().unwrap()).unwrap();
    for (file, sealed) in old["vault"].as_object().unwrap() {
        let bytes = STANDARD.decode(sealed.as_str().unwrap()).unwrap();
        std::fs::write(vault.join(file), bytes).unwrap();
    }
    let files = || {
        let all = std::fs::read_dir(&vault).unwrap();
        let mut all: Vec<_> = all.map(|f| f.unwrap().path()).filter(|p| p.is_file()).collect();
        all.retain(|p| p.extension().is_some_and(|e| e == "pkv"));
        all.sort();
        all
    };
    let before = files();
    assert_eq!(before.len(), 2);
    let status = |profile: &str| -> Value {
        let args = ["auth", "status", "--json", "--profile", profile, "--org", "clinic"];
        let out = w.ecw().args(args).assert().success();
        serde_json::from_slice(&out.get_output().stdout).unwrap()
    };
    let was = status("adult1");
    assert_eq!(was["authenticated"], true, "{was}");
    let raw = || std::fs::read_to_string(dir.join("config.json")).unwrap();
    assert!(!raw().contains("storage_name"), "{}", raw());
    w.ecw()
        .args(["-q", "profiles", "rename", "adult1", "home"])
        .assert()
        .success();
    assert_eq!(status("home")["signed_in_at"], was["signed_in_at"]);
    assert_eq!(files(), before);
    w.ecw().args(["-q", "profiles", "add", "adult1"]).assert().success();
    assert_eq!(status("adult1")["authenticated"], false);
}

//! `orgs check`: what a practice's public sign-in page says about it, and
//! whether healow's public list of practices with eClinicalWorks' patient
//! API turned on carries it. Signs in to nothing and sends no credential.

use std::io::Read;
use std::time::Duration;

use pk_cli_core::{output, CliError};
use serde_json::{json, Value};

use crate::auth::root_of;
use crate::orgs::{self, Org, HEALOW_ENDPOINTS};
use crate::portal::{Client, Jar, LOGIN_PAGE, USER_AGENT};
use crate::session;

/// For the tests only, with [`session::KEYCHAIN_SERVICE_ENV`] set: healow's
/// list is read from this loopback address instead.
pub const TEST_HEALOW_ENV: &str = "ECW_TEST_HEALOW_URL";

/// The most of healow's list read into memory. It was about 15 MB in
/// November 2026.
const MAX_LIST: u64 = 128 * 1024 * 1024;

pub fn run(name: Option<&str>, org: &Org, json_mode: bool, quiet: bool) -> Result<(), CliError> {
    let mut client = Client::new(&root_of(org)?, Jar::default())?;
    let page = client.get(&client.url(LOGIN_PAGE)?)?;
    if page.status != 200 {
        return Err(CliError::Upstream(format!(
            "the portal's sign-in page answered {}",
            page.status
        )));
    }
    let facts = orgs::page_facts(&page.text());
    if !quiet && !json_mode {
        eprintln!("reading healow's list of practices with the patient API on (about 15 MB)…");
    }
    let listed = match &facts.practice_code {
        Some(code) => {
            let list = healow_list()?;
            Some(orgs::in_healow_list(&list, code))
        }
        None => None,
    };
    let v = json!({
        "org": name,
        "portal": org.portal.as_str(),
        "practice_name": facts.practice_name,
        "practice_code": facts.practice_code,
        "patient_api": listed.as_ref().map(Option::is_some),
        "healow_name": listed.clone().flatten().flatten(),
    });
    output::emit(json_mode, "org-check", v, render);
    Ok(())
}

fn render(v: &Value) {
    let s = |k: &str| v[k].as_str().unwrap_or("not shown").to_string();
    println!("Portal:        {}", s("portal"));
    println!("Practice:      {}", s("practice_name"));
    println!("Practice code: {}", s("practice_code"));
    let api = match v["patient_api"].as_bool() {
        Some(true) => "on (listed by healow)".to_string(),
        Some(false) => "off: not in healow's list of practices with the patient API on".to_string(),
        None => "unknown: the page shows no practice code".to_string(),
    };
    println!("Patient API:   {api}");
}

fn healow_list() -> Result<Value, CliError> {
    let url = match std::env::var(TEST_HEALOW_ENV).ok().filter(|_| session::hermetic()) {
        Some(u) if u.starts_with("http://127.0.0.1:") || u.starts_with("http://localhost:") => u,
        Some(_) => {
            return Err(CliError::Usage(format!(
                "{TEST_HEALOW_ENV} must be a server on this machine"
            )))
        }
        None => HEALOW_ENDPOINTS.to_string(),
    };
    let http = reqwest::blocking::Client::builder()
        .user_agent(USER_AGENT)
        .redirect(pk_cli_core::transport::secure_redirects())
        .timeout(Duration::from_secs(180))
        .build()
        .map_err(|e| CliError::Other(format!("building the HTTP client: {e}")))?;
    let resp = http
        .get(&url)
        .header("Accept", "application/fhir+json, application/json")
        .send()
        .map_err(|e| CliError::Upstream(format!("could not read healow's list: {}", e.without_url())))?;
    if !resp.status().is_success() {
        return Err(CliError::Upstream(format!(
            "healow's list answered {}",
            resp.status().as_u16()
        )));
    }
    let mut body = Vec::new();
    resp.take(MAX_LIST + 1)
        .read_to_end(&mut body)
        .map_err(|e| CliError::Upstream(format!("reading healow's list: {e}")))?;
    if body.len() as u64 > MAX_LIST {
        return Err(CliError::Upstream(format!("healow's list is over {MAX_LIST} bytes")));
    }
    serde_json::from_slice(&body).map_err(|_| CliError::Upstream("healow's list is not JSON".into()))
}

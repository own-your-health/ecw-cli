//! The practices: each one's eClinicalWorks patient portal, kept in the
//! config under a name of the user's own. A practice is local
//! configuration; no practice is named in this code.
//!
//! eClinicalWorks hosts a practice's portal at
//! `https://<host>.ecwcloud.com/portal<N>/`, where `<N>` is the practice's
//! portal number (docs/api.md, "The portal"). [`Portal`] is that root.

use std::collections::BTreeMap;

use pk_cli_core::CliError;
use serde::{Deserialize, Serialize};
use url::Url;

use crate::cli::BIN;

/// The hosts eClinicalWorks serves practice portals from. A portal address
/// on any other host is refused before anything is sent to it, so the
/// stored password only ever goes to eClinicalWorks.
pub const PORTAL_DOMAINS: &[&str] = &["ecwcloud.com", "eclinicalweb.com"];

/// healow's public list of practices with eClinicalWorks' patient FHIR API
/// turned on: a FHIR R4 Bundle of Endpoint and Organization resources,
/// about 15 MB (docs/api.md, "The patient API").
pub const HEALOW_ENDPOINTS: &str = "https://connect4.healow.com/apps/api/v1/fhir/activated_clinical_endpoints";

/// A practice's portal root, `https://<host>/portal<N>`, with no trailing
/// slash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Portal(String);

impl Portal {
    /// The portal of an address on it: its sign-in page or any page under
    /// `/portal<N>/`. https only, on an eClinicalWorks host, with the
    /// portal's number in the first path segment.
    pub fn parse(address: &str) -> Result<Portal, CliError> {
        let bad = |why: &str| {
            CliError::Usage(format!("`{address}` is not an eClinicalWorks portal address: {why}")).with_remedy(
                "give the portal's sign-in page as the practice's website links it, \
                 e.g. https://example.ecwcloud.com/portal12345/jsp/100mp/login_otp.jsp",
            )
        };
        let url = Url::parse(address.trim()).map_err(|_| bad("not a URL"))?;
        if url.scheme() != "https" {
            return Err(bad("it must be https"));
        }
        if !url.username().is_empty() || url.password().is_some() || url.port().is_some() {
            return Err(bad("it carries a user, password or port"));
        }
        let host = url
            .host_str()
            .ok_or_else(|| bad("it has no host"))?
            .to_ascii_lowercase();
        if !is_portal_host(&host) {
            return Err(bad(&format!("its host is not under {}", PORTAL_DOMAINS.join(" or "))));
        }
        let first = url.path_segments().and_then(|mut s| s.next()).unwrap_or("");
        let number = first.strip_prefix("portal").unwrap_or("");
        if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
            return Err(bad("its path does not start with /portal<number>/"));
        }
        Ok(Portal(format!("https://{host}/{first}")))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The portal's host.
    pub fn host(&self) -> &str {
        self.0.trim_start_matches("https://").split('/').next().unwrap_or("")
    }

    /// The portal's path root, `/portal<N>`: the context its own scripts
    /// post to.
    pub fn context(&self) -> &str {
        let host_end = "https://".len() + self.host().len();
        &self.0[host_end..]
    }

    /// The URL of `path` under the portal root (`path` with a leading /).
    pub fn url(&self, path: &str) -> String {
        format!("{}{}", self.0, path)
    }

    /// The sign-in page.
    pub fn login_page(&self) -> String {
        self.url("/jsp/100mp/login_otp.jsp")
    }

    /// Whether `url` is on this portal: its host, under its root. A URL
    /// anywhere else gets no cookie.
    pub fn owns(&self, url: &str) -> bool {
        let Ok(u) = Url::parse(url) else {
            return false;
        };
        u.scheme() == "https"
            && u.port().is_none()
            && u.host_str().map(str::to_ascii_lowercase).as_deref() == Some(self.host())
            && (u.path() == self.context() || u.path().starts_with(&format!("{}/", self.context())))
    }
}

/// Whether `host` is one eClinicalWorks serves portals from: one of
/// [`PORTAL_DOMAINS`] or a name under one.
pub fn is_portal_host(host: &str) -> bool {
    PORTAL_DOMAINS
        .iter()
        .any(|d| host == *d || host.strip_suffix(d).is_some_and(|rest| rest.ends_with('.')))
}

/// One configured practice.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Org {
    /// The portal root.
    pub portal: Portal,
}

/// The configured practices, by name.
pub type Orgs = BTreeMap<String, Org>;

/// A practice name: 1 to 32 lowercase letters, digits, `-` or `_`, starting
/// with a letter or a digit; the same rule as a profile's.
pub fn parse_name(name: &str) -> Result<String, CliError> {
    let ok = !name.is_empty()
        && name.len() <= 32
        && name
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_');
    if ok {
        Ok(name.to_string())
    } else {
        Err(CliError::Usage(format!(
            "`{name}` is not a practice name: 1 to 32 lowercase letters, digits, `-` or `_`, starting with a letter \
             or a digit"
        )))
    }
}

/// The practice a command reads: `--org` (or `ECW_ORG`), which must be
/// configured. Never picked when not given, even when one is configured.
pub fn resolve<'a>(given: Option<&str>, orgs: &'a Orgs) -> Result<(String, &'a Org), CliError> {
    let names = || orgs.keys().cloned().collect::<Vec<_>>().join(", ");
    let Some(name) = given.map(str::trim).filter(|s| !s.is_empty()) else {
        return Err(if orgs.is_empty() {
            CliError::Usage("no practice is configured".into())
                .with_remedy(format!("{BIN} orgs add <NAME> --portal <URL>"))
        } else {
            CliError::Usage(format!("--org <NAME> is required; configured: {}", names()))
        });
    };
    match orgs.get(name) {
        Some(org) => Ok((name.to_string(), org)),
        None if orgs.is_empty() => Err(CliError::Usage(format!("no practice `{name}`: none is configured"))
            .with_remedy(format!("{BIN} orgs add {name} --portal <URL>"))),
        None => Err(CliError::Usage(format!(
            "no practice `{name}`; configured: {}",
            names()
        ))),
    }
}

/// What a portal's public sign-in page says about its practice.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct PageFacts {
    /// The practice's name, as the page shows it.
    pub practice_name: Option<String>,
    /// healow's practice code, as the page shows it ("Practice Code").
    pub practice_code: Option<String>,
}

/// Read the practice name and code from a sign-in page.
pub fn page_facts(html: &str) -> PageFacts {
    let practice_name = quoted_after(html, "strPracticeName = \"")
        .map(|v| percent_decode(&v))
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());
    let practice_code = html.find("Practice Code").and_then(|at| {
        let rest = &html[at..html.len().min(at + 200)];
        let after = rest.split('>').skip(1);
        after
            .map(|chunk| chunk.split('<').next().unwrap_or("").trim())
            .find(|t| is_practice_code(t))
            .map(str::to_string)
    });
    PageFacts {
        practice_name,
        practice_code,
    }
}

/// healow's practice codes are six capital letters (A to J).
pub fn is_practice_code(s: &str) -> bool {
    s.len() == 6 && s.bytes().all(|b| (b'A'..=b'J').contains(&b))
}

fn quoted_after(html: &str, marker: &str) -> Option<String> {
    let at = html.find(marker)? + marker.len();
    let rest = &html[at..];
    Some(rest[..rest.find('"')?].to_string())
}

/// `%20`-style escapes, as the page's `decodeURIComponent` reads them.
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Some(b) = s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Whether healow's endpoint list carries an Endpoint for `code`, and the
/// name it gives the practice. Reads the Bundle's `entry[].resource`.
pub fn in_healow_list(bundle: &serde_json::Value, code: &str) -> Option<Option<String>> {
    let entries = bundle.get("entry")?.as_array()?;
    let mut found = None;
    for e in entries {
        let r = &e["resource"];
        if r["id"].as_str() != Some(code) {
            continue;
        }
        let name = r["name"].as_str().map(str::to_string);
        match r["resourceType"].as_str() {
            Some("Organization") => return Some(name),
            Some("Endpoint") => found = Some(name),
            _ => {}
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_portal_is_its_root_on_an_ecw_host() {
        let p = Portal::parse("https://example.ecwcloud.com/portal12345/jsp/100mp/login_otp.jsp").unwrap();
        assert_eq!(p.as_str(), "https://example.ecwcloud.com/portal12345");
        assert_eq!(p.host(), "example.ecwcloud.com");
        assert_eq!(p.context(), "/portal12345");
        assert_eq!(
            p.login_page(),
            "https://example.ecwcloud.com/portal12345/jsp/100mp/login_otp.jsp"
        );
        assert_eq!(
            Portal::parse("https://EXAMPLE.ecwcloud.com/portal7").unwrap().host(),
            "example.ecwcloud.com"
        );
        for bad in [
            "http://example.ecwcloud.com/portal1/",
            "https://example.com/portal1/",
            "https://ecwcloud.com.example.org/portal1/",
            "https://evilecwcloud.com/portal1/",
            "https://example.ecwcloud.com/portalx/",
            "https://example.ecwcloud.com/other/portal1/",
            format!("https://user:pw{}example.ecwcloud.com/portal1/", "@").as_str(),
            "https://example.ecwcloud.com:8443/portal1/",
            "not a url",
        ] {
            let e = Portal::parse(bad).err().unwrap_or_else(|| panic!("{bad} accepted"));
            assert_eq!(e.exit_code(), 2, "{bad}");
        }
    }

    #[test]
    fn a_portal_owns_only_its_own_urls() {
        let p = Portal::parse("https://example.ecwcloud.com/portal12345/").unwrap();
        assert!(p.owns("https://example.ecwcloud.com/portal12345/jsp/x.jsp"));
        assert!(p.owns("https://example.ecwcloud.com/portal12345"));
        assert!(!p.owns("https://example.ecwcloud.com/portal123456/jsp/x.jsp"));
        assert!(!p.owns("https://other.ecwcloud.com/portal12345/jsp/x.jsp"));
        assert!(!p.owns("http://example.ecwcloud.com/portal12345/jsp/x.jsp"));
        assert!(!p.owns("https://example.ecwcloud.com:444/portal12345/x"));
    }

    #[test]
    fn names_and_resolution() {
        assert!(parse_name("clinic-1").is_ok());
        for bad in ["", "Clinic", "-a", "a b", &"a".repeat(33)] {
            assert!(parse_name(bad).is_err(), "{bad}");
        }
        let mut orgs = Orgs::new();
        assert!(resolve(None, &orgs)
            .err()
            .unwrap()
            .remedy()
            .unwrap()
            .contains("orgs add"));
        orgs.insert(
            "clinic".into(),
            Org {
                portal: Portal::parse("https://example.ecwcloud.com/portal1/").unwrap(),
            },
        );
        // A lone practice is never picked.
        assert_eq!(resolve(None, &orgs).err().unwrap().exit_code(), 2);
        assert_eq!(resolve(Some("clinic"), &orgs).unwrap().0, "clinic");
        let e = resolve(Some("other"), &orgs).err().unwrap();
        assert!(e.to_string().contains("clinic"), "{e}");
    }

    #[test]
    fn the_page_names_the_practice_and_its_code() {
        let html = r#"<script>var strPracticeName = "Example%20Clinic%20Group";</script>
            <div class="p-code">Practice Code<span class="code">ABCDEF</span></div>"#;
        assert_eq!(
            page_facts(html),
            PageFacts {
                practice_name: Some("Example Clinic Group".into()),
                practice_code: Some("ABCDEF".into()),
            }
        );
        assert_eq!(page_facts("<p>nothing</p>"), PageFacts::default());
        assert!(!is_practice_code("ABCDEK"));
        assert!(!is_practice_code("ABCDE"));
    }

    #[test]
    fn the_healow_list_is_searched_by_code() {
        let bundle = serde_json::json!({"resourceType": "Bundle", "entry": [
            {"resource": {"resourceType": "Endpoint", "id": "ABCDEF", "name": "Example Clinic"}},
            {"resource": {"resourceType": "Organization", "id": "ABCDEF", "name": "Example Clinic, LLC"}},
            {"resource": {"resourceType": "Endpoint", "id": "BCDEFG", "name": "Another Clinic"}}
        ]});
        assert_eq!(
            in_healow_list(&bundle, "ABCDEF"),
            Some(Some("Example Clinic, LLC".into()))
        );
        assert_eq!(in_healow_list(&bundle, "BCDEFG"), Some(Some("Another Clinic".into())));
        assert_eq!(in_healow_list(&bundle, "CDEFGH"), None);
    }
}

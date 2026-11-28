//! The patient's records on the portal: the health record as a C-CDA
//! document, and the documents the practice published to the portal. Each
//! becomes a FHIR `DocumentReference` with its `Binary` (health-records/v1,
//! method `portal`); `docs/api.md`, "Reading", has the requests.

use std::io::Write;

use base64::Engine;
use pk_cli_core::CliError;
use pk_med_records::dto::{kind, method, relationship};
use pk_med_records::{Finished, Header, Organization, PatientContext, RawResource, RecordsWriter, Skip, Source};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::auth::Reader;
use crate::cli::BIN;
use crate::orgs::Org;

/// The health record page: its script posts [`REQUEST`], then [`RENDER`],
/// then sends the browser to [`CCDA`].
pub const RECORD_PAGE: &str = "/jsp/jspnew/phrRequest.jsp?mainNav=MedRecords&ldpage=phrRequest";
/// Asks the server for the health record. Answers an id, `-999` (the
/// session timed out) or `corrupt` (no health record data).
pub const REQUEST: &str = "/jsp/jspnew/requestPHR.jsp";
/// The page script's own body: with no dates chosen, its variables are
/// undefined and go as the word.
const REQUEST_BODY: &str = "q=PHR&fromDate=undefined&toDate=undefined";
/// Builds the health record on the server for this session; [`CCDA`] is
/// empty until it has run.
pub const RENDER: &str = "/jsp/jspnew/renderPHR.jsp";
/// The health record as a C-CDA XML document ("Download CCDA").
pub const CCDA: &str = "/jsp/jspnew/downloadPHR.jsp";
/// The documents page; its grid posts [`DOCS_LIST`].
pub const DOCS_PAGE: &str = "/jsp/jspnew/dmportal.jsp?mainNav=dmportal&ldpage=dmportal";
pub const DOCS_LIST: &str = "/jsp/jspnew/dmportalJson.jsp";
/// One document's file: `?action=downloadDMPortal&…`.
pub const DOC_FILE: &str = "/ftpdataservlet";

/// Rows asked for per page of the documents grid (the page asks for 10).
const ROWS: u32 = 100;
/// Pages read at most. A grid with more is an error, not a short list.
const MAX_PAGES: u32 = 50;

/// The id of the health record's DocumentReference and Binary: one per
/// patient and practice, so a new export replaces the last.
pub const CCDA_ID: &str = "ccda";
/// The health record's name and category, in the stream and in
/// `documents list` alike.
pub const CCDA_NAME: &str = "Health record (C-CDA)";
pub const CCDA_CATEGORY: &str = "health record";
/// The category of a published document the portal gives no type.
pub const DOC_CATEGORY: &str = "document";
/// LOINC 34133-9, "Summary of episode note": the C-CDA CCD's document type.
const CCD_LOINC: &str = "34133-9";

/// `meta.source` and `meta.tag` on every resource ecw maps (health-records/v1
/// §1.4).
pub const META_SOURCE: &str = "ecw:portal";
pub const TAG_SYSTEM: &str = "https://github.com/own-your-health/ecw-cli/fhir/tag";
pub const TAG_MAPPED: &str = "mapped-from-patient-portal";
/// The portal's document id, as the DocumentReference's identifier.
pub const DOCID_SYSTEM: &str = "https://github.com/own-your-health/ecw-cli/fhir/portal-docid";

// ------------------------------------------------------------ the C-CDA

/// An empty health record download: the steps did not all run on one
/// session.
const EMPTY_RECORD: pk_cli_core::Reason = pk_cli_core::Reason::Provider("empty_health_record");

/// The health record: the page's three steps. They share state on the
/// session, so a session that ends partway runs all three again on the new
/// one, once.
pub fn fetch_ccda(reader: &mut Reader) -> Result<Vec<u8>, CliError> {
    let attempts_before = reader.sign_in_attempts();
    match ccda_steps(reader) {
        Err(e) if e.reason() == Some(EMPTY_RECORD) && reader.sign_in_attempts() > attempts_before => ccda_steps(reader),
        other => other,
    }
}

fn ccda_steps(reader: &mut Reader) -> Result<Vec<u8>, CliError> {
    let requested = reader.post_from(RECORD_PAGE, REQUEST, REQUEST_BODY)?;
    match requested.text().trim() {
        "-999" => {
            return Err(CliError::Auth(
                "the portal says the session timed out asking for the health record".into(),
            ))
        }
        "corrupt" => {
            return Err(CliError::NotFound(
                "the portal has no health record data for this patient".into(),
            ))
        }
        _ if requested.status != 200 => {
            return Err(CliError::Upstream(format!(
                "the portal answered {} asking for the health record",
                requested.status
            )))
        }
        _ => {}
    }
    let rendered = reader.post_from(RECORD_PAGE, RENDER, "fromDate=&toDate=")?;
    if rendered.status != 200 {
        return Err(CliError::Upstream(format!(
            "the portal answered {} building the health record",
            rendered.status
        )));
    }
    let doc = reader.get(CCDA)?;
    if doc.status != 200 {
        return Err(CliError::Upstream(format!(
            "the portal answered {} for the health record",
            doc.status
        )));
    }
    if doc.body.is_empty() {
        return Err(CliError::Upstream("the portal's health record download was empty".into())
            .because(EMPTY_RECORD)
            .with_remedy("docs/api.md, \"The health record\": the download is empty until the request and render steps ran on the same session"));
    }
    if !is_ccda(&doc.body) || pk_cli_documents::verify_download(&doc.body, Some("xml")).is_err() {
        return Err(CliError::Upstream(format!(
            "the portal's health record is not a C-CDA document ({} bytes)",
            doc.body.len()
        ))
        .with_remedy("docs/api.md, \"The health record\", has the answer this ecw expects"));
    }
    Ok(doc.body)
}

/// Whether `bytes` are an HL7 CDA document.
pub fn is_ccda(bytes: &[u8]) -> bool {
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(4096)]);
    head.contains("<ClinicalDocument")
}

/// The OID of US Social Security numbers.
const SSN_OID: &str = "2.16.840.1.113883.4.1";

/// The patient's identifier in the C-CDA: `recordTarget/patientRole`'s
/// first `id` with an `extension` that is not a Social Security number, as
/// `(root, extension)`.
pub fn ccda_patient_identifier(xml: &str) -> Option<(String, String)> {
    let role = xml.find("<patientRole")?;
    let rest = &xml[role..];
    let end = rest.find("</patientRole>").unwrap_or(rest.len());
    let rest = &rest[..end];
    let mut at = 0;
    while let Some(i) = rest[at..].find("<id ") {
        let tag_start = at + i;
        let tag_end = rest[tag_start..].find('>').map(|e| tag_start + e)?;
        let tag = &rest[tag_start..tag_end];
        let root = attr(tag, "root").unwrap_or_default().trim().to_string();
        let ext = attr(tag, "extension")
            .map(|e| e.trim().to_string())
            .filter(|e| !e.is_empty());
        // A Social Security number is not the practice's id for the person.
        if let (Some(ext), false) = (ext, root == SSN_OID) {
            return Some((root, ext));
        }
        at = tag_end;
    }
    None
}

/// The patient's id: `e` and the first 24 hex digits of SHA-256 over the
/// C-CDA's patient identifier, each part written with its length (health-
/// records/v1 §1.3). The identifier's `root` is the practice's own assigning
/// authority, so with it the id is unique across practices and survives a
/// move of the portal to another host. Without a `root`, the portal's path
/// (`/portal<N>`, the practice's portal number) stands in for it.
/// Persisted identity: never change it.
pub fn patient_id(portal_context: &str, root: &str, extension: &str) -> String {
    let scope = if root.is_empty() {
        ("portal", portal_context)
    } else {
        ("root", root)
    };
    let mut h = Sha256::new();
    for part in ["ecw-patient", scope.0, scope.1, extension] {
        h.update(format!("{}:", part.len()));
        h.update(part.as_bytes());
    }
    let digest = h.finalize();
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    format!("e{}", &hex[..24])
}

/// The C-CDA's `effectiveTime` as `YYYY-MM-DD`, when it has one.
pub fn ccda_date(xml: &str) -> Option<String> {
    let head = &xml[..floor_char_boundary(xml, 20_000)];
    let at = head.find("<effectiveTime")?;
    let tag_end = head[at..].find('>')? + at;
    hl7_date(&attr(&head[at..tag_end], "value")?)
}

/// The largest char boundary at or below `at`.
fn floor_char_boundary(s: &str, at: usize) -> usize {
    let mut end = s.len().min(at);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    end
}

fn attr(tag: &str, name: &str) -> Option<String> {
    for quote in ['"', '\''] {
        let marker = format!("{name}={quote}");
        let mut from = 0;
        while let Some(i) = tag[from..].find(&marker) {
            let start = from + i;
            let before = tag[..start].chars().last();
            if before.is_some_and(|c| c.is_whitespace()) {
                let v = start + marker.len();
                let end = tag[v..].find(quote)? + v;
                return Some(tag[v..end].to_string());
            }
            from = start + marker.len();
        }
    }
    None
}

/// An HL7 TS (`YYYYMMDD…`) as `YYYY-MM-DD`.
fn hl7_date(ts: &str) -> Option<String> {
    let d = ts.get(..8)?;
    d.bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| format!("{}-{}-{}", &d[..4], &d[4..6], &d[6..8]))
}

// ------------------------------------------------------------ documents

/// One row of the portal's documents grid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortalDoc {
    /// The portal's document id.
    pub docid: String,
    /// The name the portal shows.
    pub name: String,
    /// The stored file's name.
    pub docname: String,
    /// The published date as the portal shows it.
    pub published: String,
    /// The document's folder on the portal's file server.
    pub path: String,
    /// The portal's type label, when it has one.
    pub kind: Option<String>,
}

impl PortalDoc {
    /// The stable FHIR id: `doc-` and the portal's id when it is a FHIR id's
    /// characters, otherwise a hash of it (or, with no id, of the stored
    /// file's folder and name).
    pub fn id(&self) -> String {
        let ok = !self.docid.is_empty()
            && self.docid.len() <= 59
            && self
                .docid
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.');
        if ok {
            return format!("doc-{}", self.docid);
        }
        let key = if self.docid.is_empty() {
            format!("{}:{}/{}", self.path.len(), self.path, self.docname)
        } else {
            self.docid.clone()
        };
        let digest = Sha256::digest(key.as_bytes());
        let hex: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
        format!("doc-{hex}")
    }

    /// The published date as `YYYY-MM-DD`.
    pub fn date(&self) -> Option<String> {
        us_date(&self.published)
    }

    /// The category: the portal's type, or [`DOC_CATEGORY`].
    pub fn category(&self) -> String {
        self.kind.clone().unwrap_or_else(|| DOC_CATEGORY.into())
    }

    /// The type the stored file's name declares (its extension), for
    /// `verify_download`.
    pub fn declared_type(&self) -> Option<String> {
        extension(&self.docname)
    }

    /// The file's query on [`DOC_FILE`], as the page's `downloadMedFile`
    /// builds it.
    pub fn file_query(&self) -> String {
        let mut q = url::form_urlencoded::Serializer::new(String::new());
        q.append_pair("action", "downloadDMPortal")
            .append_pair("dirpath", &self.path)
            .append_pair("filename", &self.docname)
            .append_pair("publishdate", &self.published)
            .append_pair("docid", &self.docid)
            .append_pair("customName", &self.name);
        q.finish()
    }
}

/// A file name's extension, lowercase, when it looks like one.
pub fn extension(name: &str) -> Option<String> {
    name.rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .filter(|e| !e.is_empty() && e.len() <= 5 && e.bytes().all(|b| b.is_ascii_alphanumeric()))
}

/// The documents grid's columns, in the page's `colModel` order, for an
/// answer that sends each row as `cell: [...]`.
const COLUMNS: [&str; 11] = [
    "docid",
    "customname",
    "filename",
    "docname",
    "publishDate",
    "preview",
    "download",
    "path",
    "type",
    "documentread",
    "mobileView",
];

/// Every document the portal lists.
pub fn list_documents(reader: &mut Reader) -> Result<Vec<PortalDoc>, CliError> {
    let mut all = Vec::new();
    let mut page = 1;
    loop {
        let body = format!(
            "_search=false&nd={}&rows={ROWS}&page={page}&sidx=&sord=desc",
            crate::time::now_millis()
        );
        let answer = reader.post_from(DOCS_PAGE, DOCS_LIST, &body)?;
        if answer.status != 200 {
            return Err(CliError::Upstream(format!(
                "the portal answered {} listing documents",
                answer.status
            )));
        }
        let grid = parse_grid(&answer.text())?;
        let n = grid.rows.len();
        all.extend(grid.rows);
        let more = match grid.total {
            Some(total) => page < total,
            None => n as u32 >= ROWS,
        };
        if n == 0 || !more {
            break;
        }
        if page >= MAX_PAGES {
            return Err(CliError::Upstream(format!(
                "the portal's document list runs past {MAX_PAGES} pages of {ROWS}; ecw stops rather than export part of it"
            )));
        }
        page += 1;
    }
    Ok(all)
}

/// One page of the documents grid.
#[derive(Debug)]
pub struct Grid {
    pub rows: Vec<PortalDoc>,
    /// The page count (`total`), when the answer says.
    pub total: Option<u32>,
}

/// A documents-grid answer. A row ecw cannot read is an error: a list with
/// rows left out would look complete.
pub fn parse_grid(text: &str) -> Result<Grid, CliError> {
    let v: Value = serde_json::from_str(text.trim()).map_err(|_| {
        CliError::Upstream("the portal's document list is not JSON".into())
            .with_remedy("docs/api.md, \"Documents\", has the answer this ecw expects")
    })?;
    let total = v.get("total").and_then(number).map(|n| n as u32);
    let rows = match v.get("rows") {
        Some(Value::Array(rows)) => rows,
        Some(Value::Null) | None if v.get("records").is_some() || v.get("total").is_some() => {
            return Ok(Grid {
                rows: Vec::new(),
                total,
            })
        }
        _ => {
            let keys: Vec<&str> = v
                .as_object()
                .map(|o| o.keys().map(String::as_str).collect())
                .unwrap_or_default();
            return Err(CliError::Upstream(format!(
                "the portal's document list has no rows (keys: {})",
                keys.join(", ")
            )));
        }
    };
    let mut docs = Vec::with_capacity(rows.len());
    for (i, row) in rows.iter().enumerate() {
        docs.push(row_doc(row).ok_or_else(|| {
            CliError::Upstream(format!(
                "row {} of the portal's document list has neither a document id nor a file name",
                i + 1
            ))
            .with_remedy("docs/api.md, \"Documents\", has the columns this ecw reads")
        })?);
    }
    Ok(Grid { rows: docs, total })
}

fn number(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_str()?.trim().parse().ok())
}

fn row_doc(row: &Value) -> Option<PortalDoc> {
    let field = |name: &str| -> String {
        let v = match row.get("cell") {
            Some(Value::Array(cells)) => COLUMNS.iter().position(|c| *c == name).and_then(|i| cells.get(i)),
            _ => row.get(name),
        };
        match v {
            Some(Value::String(s)) => s.trim().to_string(),
            Some(Value::Number(n)) => n.to_string(),
            _ => String::new(),
        }
    };
    let docid = field("docid");
    let docname = field("docname");
    if docid.is_empty() && docname.is_empty() {
        return None;
    }
    let name = strip_tags(&field("customname"));
    Some(PortalDoc {
        name: if name.is_empty() { docname.clone() } else { name },
        docid,
        docname,
        published: field("publishDate"),
        path: field("path"),
        kind: Some(strip_tags(&field("type"))).filter(|t| !t.is_empty()),
    })
}

/// Text without HTML tags: the grid may send a name wrapped in markup.
fn strip_tags(s: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in s.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            c if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.trim().to_string()
}

/// `MM/DD/YYYY` (with or without a time after it) as `YYYY-MM-DD`.
pub fn us_date(s: &str) -> Option<String> {
    let d = s.split_whitespace().next()?;
    let mut parts = d.split('/');
    let (m, day, y) = (parts.next()?, parts.next()?, parts.next()?);
    let (m, day, y): (u32, u32, u32) = (m.parse().ok()?, day.parse().ok()?, y.parse().ok()?);
    ((1..=12).contains(&m) && (1..=31).contains(&day) && (1900..=9999).contains(&y))
        .then(|| format!("{y:04}-{m:02}-{day:02}"))
}

/// Why a document did not download.
#[derive(Debug)]
pub enum FetchError {
    /// The bytes came but are not the file its name declares.
    Verify(CliError),
    /// The portal or the network failed, or the session did.
    Other(CliError),
}

impl FetchError {
    pub fn error(&self) -> &CliError {
        match self {
            FetchError::Verify(e) | FetchError::Other(e) => e,
        }
    }

    pub fn into_error(self) -> CliError {
        match self {
            FetchError::Verify(e) | FetchError::Other(e) => e,
        }
    }

    /// The documents/v1 skip code.
    pub fn code(&self) -> &'static str {
        match self {
            FetchError::Verify(_) => pk_cli_documents::SKIP_VERIFY_FAILED,
            FetchError::Other(_) => pk_cli_documents::SKIP_UPSTREAM,
        }
    }
}

/// One document's file and its type, checked against the type its name
/// declares (or, with none, the type its bytes show).
pub fn fetch_document(reader: &mut Reader, doc: &PortalDoc) -> Result<(Vec<u8>, String), FetchError> {
    let answer = reader
        .get(&format!("{DOC_FILE}?{}", doc.file_query()))
        .map_err(FetchError::Other)?;
    if answer.status != 200 {
        return Err(FetchError::Other(CliError::Upstream(format!(
            "the portal answered {} for a document",
            answer.status
        ))));
    }
    let declared = doc
        .declared_type()
        .or_else(|| pk_cli_documents::sniff(&answer.body).map(str::to_string));
    verify(&answer.body, declared.as_deref()).map_err(FetchError::Verify)?;
    let ct = content_type(answer.content_type.as_deref(), &answer.body, &doc.docname);
    Ok((answer.body, ct))
}

/// The binary formats a published document comes in that
/// `pk_cli_documents::verify_download` has no signature for, with theirs.
const MORE_MAGIC: &[(&[&str], &[&[u8]])] = &[
    (&["gif"], &[b"GIF87a", b"GIF89a"]),
    (&["bmp"], &[b"BM"]),
    (&["docx", "xlsx", "pptx", "zip"], &[b"PK\x03\x04"]),
    (&["doc", "xls", "ppt"], &[b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1"]),
];

/// The bytes checked against the type the file's name declares:
/// `verify_download` for what it knows, the signatures above for the rest.
/// A `.htm` file is checked as `html`.
pub fn verify(bytes: &[u8], declared: Option<&str>) -> Result<(), CliError> {
    let declared = declared.map(str::to_ascii_lowercase);
    if let Some(d) = declared.as_deref() {
        if let Some((_, magics)) = MORE_MAGIC.iter().find(|(names, _)| names.contains(&d)) {
            return if magics.iter().any(|m| bytes.starts_with(m)) {
                Ok(())
            } else {
                Err(CliError::Upstream(format!(
                    "the portal's answer is not the .{d} file it names ({} bytes)",
                    bytes.len()
                )))
            };
        }
    }
    let label = match declared.as_deref() {
        Some("htm") => Some("html"),
        other => other,
    };
    pk_cli_documents::verify_download(bytes, label)
}

/// The file's type: the bytes' own signature first, then the portal's
/// header, then the file name's extension.
pub fn content_type(header: Option<&str>, bytes: &[u8], name: &str) -> String {
    if let Some(t) = sniff(bytes) {
        return t.into();
    }
    let header = header.map(|h| h.split(';').next().unwrap_or("").trim().to_ascii_lowercase());
    if let Some(h) =
        header.filter(|h| !h.is_empty() && h != "application/octet-stream" && h != "application/force-download")
    {
        return h;
    }
    match extension(name).unwrap_or_default().as_str() {
        "pdf" => "application/pdf",
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "tif" | "tiff" => "image/tiff",
        "gif" => "image/gif",
        "heic" | "heif" => "image/heic",
        "xml" => "application/xml",
        "txt" => "text/plain",
        "csv" => "text/csv",
        "htm" | "html" => "text/html",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        _ => "application/octet-stream",
    }
    .into()
}

fn sniff(b: &[u8]) -> Option<&'static str> {
    if b.starts_with(b"%PDF") {
        Some("application/pdf")
    } else if b.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if b.starts_with(b"\x89PNG") {
        Some("image/png")
    } else if b.starts_with(b"II*\0") || b.starts_with(b"MM\0*") {
        Some("image/tiff")
    } else if b.starts_with(b"GIF8") {
        Some("image/gif")
    } else {
        None
    }
}

// ------------------------------------------------------------ FHIR

/// The Organization's id: the practice's name in the config.
pub fn organization_id(org_name: &str) -> String {
    format!("ecw-{org_name}")
}

pub fn organization(org_name: &str, org: &Org, practice_name: Option<&str>) -> Organization {
    Organization {
        id: organization_id(org_name),
        name: practice_name.unwrap_or(org_name).to_string(),
        fhir_base: org.portal.url("/"),
        vendor: Some("eclinicalworks".into()),
        location: None,
        aliases: Vec::new(),
    }
}

/// `meta` for a mapped resource current at `last_updated` (an instant).
fn meta(last_updated: &str) -> Value {
    json!({
        "lastUpdated": last_updated,
        "source": META_SOURCE,
        "tag": [{"system": TAG_SYSTEM, "code": TAG_MAPPED, "display": "Mapped by ecw from an eClinicalWorks patient portal"}],
    })
}

/// A calendar day as the instant §1.4 dates a document by: its start, UTC.
pub fn day_instant(day: &str) -> String {
    format!("{day}T00:00:00Z")
}

pub fn organization_resource(o: &Organization, pulled_at: &str) -> Value {
    json!({
        "resourceType": "Organization",
        "id": o.id,
        "meta": meta(pulled_at),
        "name": o.name,
        "telecom": [{"system": "url", "value": o.fhir_base}],
    })
}

pub fn context(patient_id: &str, org_id: &str) -> PatientContext {
    PatientContext {
        id: patient_id.to_string(),
        organization: org_id.to_string(),
        label: None,
        relationship: Some(relationship::SELF.into()),
        kind: Some(kind::PATIENT.into()),
        member_role: None,
        fhir_user: Some(format!("Patient/{patient_id}")),
        name: None,
        session: None,
    }
}

/// The Patient as the stream names it: its id only. The person's details
/// are in the C-CDA, which the store keeps whole.
pub fn patient_resource(patient_id: &str, org_id: &str, pulled_at: &str) -> Value {
    json!({
        "resourceType": "Patient",
        "id": patient_id,
        "meta": meta(pulled_at),
        "managingOrganization": {"reference": format!("Organization/{org_id}")},
    })
}

pub fn binary(id: &str, content_type: &str, bytes: &[u8], last_updated: &str) -> Value {
    json!({
        "resourceType": "Binary",
        "id": id,
        "meta": meta(last_updated),
        "contentType": content_type,
        "data": base64::engine::general_purpose::STANDARD.encode(bytes),
    })
}

/// When a document's content was current: its own date, or the pull's.
pub fn document_time(date: Option<&str>, pulled_at: &str) -> String {
    date.map(day_instant).unwrap_or_else(|| pulled_at.to_string())
}

/// The health record's DocumentReference.
pub fn ccda_reference(patient_id: &str, org_id: &str, date: Option<&str>, size: usize, pulled_at: &str) -> Value {
    let mut d = json!({
        "resourceType": "DocumentReference",
        "id": CCDA_ID,
        "meta": meta(&document_time(date, pulled_at)),
        "status": "current",
        "type": {
            "coding": [{"system": "http://loinc.org", "code": CCD_LOINC, "display": "Summary of episode note"}],
            "text": CCDA_NAME,
        },
        "category": [{
            "coding": [{
                "system": "http://hl7.org/fhir/us/core/CodeSystem/us-core-documentreference-category",
                "code": "clinical-note",
                "display": "Clinical Note",
            }],
            "text": CCDA_CATEGORY,
        }],
        "subject": {"reference": format!("Patient/{patient_id}")},
        "custodian": {"reference": format!("Organization/{org_id}")},
        "description": "Health record from the practice's patient portal",
        "content": [{
            "attachment": {
                "contentType": "application/xml",
                "url": format!("Binary/{CCDA_ID}"),
                "size": size,
                "title": CCDA_NAME,
            },
            "format": {
                "system": "http://ihe.net/fhir/ihe.formatcode.fhir/CodeSystem/formatcode",
                "code": "urn:hl7-org:sdwg:ccda-structuredBody:2.1",
            },
        }],
    });
    if let Some(day) = date {
        d["date"] = json!(day_instant(day));
        d["context"] = json!({"period": {"start": day}});
        d["content"][0]["attachment"]["creation"] = json!(day);
    }
    d
}

/// A published document's DocumentReference.
pub fn document_reference(
    doc: &PortalDoc,
    patient_id: &str,
    org_id: &str,
    content_type: &str,
    size: usize,
    pulled_at: &str,
) -> Value {
    let id = doc.id();
    let date = doc.date();
    let category = doc.category();
    let mut d = json!({
        "resourceType": "DocumentReference",
        "id": id,
        "meta": meta(&document_time(date.as_deref(), pulled_at)),
        "status": "current",
        "type": {"text": category},
        "category": [{"text": category}],
        "subject": {"reference": format!("Patient/{patient_id}")},
        "custodian": {"reference": format!("Organization/{org_id}")},
        "description": doc.name,
        "content": [{"attachment": {
            "contentType": content_type,
            "url": format!("Binary/{id}"),
            "size": size,
            "title": doc.name,
        }}],
    });
    if !doc.docid.is_empty() {
        d["identifier"] = json!([{"system": DOCID_SYSTEM, "value": doc.docid}]);
    }
    if let Some(day) = &date {
        d["date"] = json!(day_instant(day));
        d["context"] = json!({"period": {"start": day}});
        d["content"][0]["attachment"]["creation"] = json!(day);
    }
    d
}

// ------------------------------------------------------------ export

/// What `records export` reads before anything reaches the output: the
/// health record and the patient it names.
pub struct Pulled {
    pub ccda: Vec<u8>,
    pub patient_id: String,
    pub practice_name: Option<String>,
}

/// The health record, the patient's id from it, and the practice's name
/// from the dashboard. Nothing is written yet, so a failure here is an
/// ordinary error.
pub fn pull(reader: &mut Reader, org: &Org, home: Option<&str>) -> Result<Pulled, CliError> {
    let practice_name = match home {
        Some(h) => crate::orgs::page_facts(&reader.get(h)?.text()).practice_name,
        None => None,
    };
    let ccda = fetch_ccda(reader)?;
    let xml = String::from_utf8_lossy(&ccda);
    let (root, ext) = ccda_patient_identifier(&xml)
        .ok_or_else(|| CliError::Upstream("the portal's health record names no patient id".into()))?;
    Ok(Pulled {
        patient_id: patient_id(org.portal.context(), &root, &ext),
        ccda,
        practice_name,
    })
}

/// The stream header.
pub fn header(org: &Organization, patient_id: &str, since: Option<&str>, pulled_at: &str) -> Header {
    let mut h = Header::new(
        Source::new(BIN, env!("CARGO_PKG_VERSION")),
        org.clone(),
        context(patient_id, &org.id),
        pulled_at,
    );
    h.method = Some(method::PORTAL.into());
    if let Some(s) = since {
        h.since = Some(s.into());
        // The practice and the patient have no date; the health record is
        // the record as of today, so it is always written.
        h.since_unbounded = vec!["Organization".into(), "Patient".into()];
    }
    h
}

/// `records export`: the stream on `out`. The health record is read before
/// the header; once the header is out, a failure ends the stream with an
/// incomplete trailer, and one document that will not download is a skip.
/// `since` bounds the published documents by their published date.
pub fn export<W: Write>(
    reader: &mut Reader,
    org_name: &str,
    org: &Org,
    patient: Option<&str>,
    since: Option<&str>,
    out: W,
) -> Result<Finished, CliError> {
    let home = reader.home();
    let pulled = pull(reader, org, home.as_deref())?;
    if let Some(given) = patient.map(str::trim).filter(|p| !p.is_empty()) {
        if given != pulled.patient_id {
            return Err(CliError::NotFound(
                "`--patient` is not this login's patient: a portal login is one patient".into(),
            )
            .with_remedy(format!(
                "`{BIN} patients list --profile <NAME> --org <PRACTICE>` shows its id"
            )));
        }
    }
    let pulled_at = crate::time::now_rfc3339();
    let o = organization(org_name, org, pulled.practice_name.as_deref());
    let pid = pulled.patient_id.clone();
    let mut w = RecordsWriter::start(out, &header(&o, &pid, since, &pulled_at))?;
    let result = (|| -> Result<(), CliError> {
        w.resource(&RawResource::from_value(&organization_resource(&o, &pulled_at))?)?;
        w.resource(&RawResource::from_value(&patient_resource(&pid, &o.id, &pulled_at))?)?;
        let xml = String::from_utf8_lossy(&pulled.ccda);
        let date = ccda_date(&xml);
        let at = document_time(date.as_deref(), &pulled_at);
        w.resource(&RawResource::from_value(&ccda_reference(
            &pid,
            &o.id,
            date.as_deref(),
            pulled.ccda.len(),
            &pulled_at,
        ))?)?;
        w.resource(&RawResource::from_value(&binary(
            CCDA_ID,
            "application/xml",
            &pulled.ccda,
            &at,
        ))?)?;
        for doc in list_documents(reader)? {
            if let (Some(s), Some(d)) = (since, doc.date()) {
                if d.as_str() < s {
                    continue;
                }
            }
            match fetch_document(reader, &doc) {
                Ok((bytes, ct)) => {
                    let at = document_time(doc.date().as_deref(), &pulled_at);
                    w.resource(&RawResource::from_value(&document_reference(
                        &doc,
                        &pid,
                        &o.id,
                        &ct,
                        bytes.len(),
                        &pulled_at,
                    ))?)?;
                    w.resource(&RawResource::from_value(&binary(&doc.id(), &ct, &bytes, &at))?)?;
                }
                Err(e) if e.error().is_auth() => return Err(e.into_error()),
                Err(e) => {
                    let code = e.code();
                    w.skip(Skip::resource("DocumentReference", doc.id(), code, e.error().message()));
                }
            }
        }
        Ok(())
    })();
    let finished = w.finish(crate::time::now_rfc3339(), result.as_ref().err())?;
    Ok(finished)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_patient_identifier_is_the_patient_roles_first_extension() {
        let xml = r#"<ClinicalDocument><recordTarget><patientRole>
            <id root="2.16.840.1.113883.4.1" extension="000-00-0000"/>
            <id root="1.2.3" extension="E-0001"/>
            <id root="1.2.4" extension="E-0002"/>
            </patientRole></recordTarget></ClinicalDocument>"#;
        assert_eq!(ccda_patient_identifier(xml), Some(("1.2.3".into(), "E-0001".into())));
        assert_eq!(ccda_patient_identifier("<ClinicalDocument/>"), None);
    }

    #[test]
    fn the_patient_id_is_a_digest_of_the_portal_and_identifier() {
        let a = patient_id("/portal1", "1.2.3", "E-0001");
        assert!(a.starts_with('e') && a.len() == 25, "{a}");
        assert!(!a.contains("E-0001"));
        // The practice's root scopes it; the portal does not, when there is one.
        assert_eq!(a, patient_id("/portal2", "1.2.3", "E-0001"));
        assert_ne!(a, patient_id("/portal1", "1.2.4", "E-0001"));
        // Without a root, the portal number does.
        assert_ne!(
            patient_id("/portal1", "", "E-0001"),
            patient_id("/portal2", "", "E-0001")
        );
        // Lengths keep the parts from running together.
        assert_ne!(patient_id("p", "1.2", "3E"), patient_id("p", "1.23", "E"));
    }

    #[test]
    fn the_document_date_is_the_first_effective_time() {
        let xml = r#"<ClinicalDocument><effectiveTime value="11111111"/></ClinicalDocument>"#;
        assert_eq!(ccda_date(xml).as_deref(), Some("1111-11-11"));
    }

    #[test]
    fn a_long_record_with_wide_characters_does_not_split_one() {
        // "é" is two bytes: put one across byte 20,000.
        let mut xml = String::from("<ClinicalDocument><effectiveTime value=\"11111111\"/>");
        while xml.len() < 19_999 {
            xml.push('a');
        }
        xml.push_str("ééé</ClinicalDocument>");
        assert!(!xml.is_char_boundary(20_000));
        assert_eq!(ccda_date(&xml).as_deref(), Some("1111-11-11"));
    }

    #[test]
    fn grid_rows_read_as_cells_or_as_objects() {
        let cells = r#"{"page":"1","total":"2","records":"3","rows":[
            {"id":"1","cell":["11","<b>Example letter</b>","f.pdf","s-11.pdf","01/02/2020","","","/dir/a","Letter","1",""]}]}"#;
        let g = parse_grid(cells).unwrap();
        assert_eq!(g.total, Some(2));
        let r = &g.rows[0];
        assert_eq!(
            (r.docid.as_str(), r.name.as_str(), r.docname.as_str()),
            ("11", "Example letter", "s-11.pdf")
        );
        assert_eq!(r.path, "/dir/a");
        assert_eq!(r.category(), "Letter");
        assert_eq!(r.date().as_deref(), Some("2020-01-02"));

        let objects = r#"{"total":1,"rows":[{"docid":12,"customname":"","docname":"s-12.jpg","publishDate":"12/31/2019 10:00 AM","path":"/d"}]}"#;
        let g = parse_grid(objects).unwrap();
        assert_eq!(g.rows[0].docid, "12");
        assert_eq!(g.rows[0].name, "s-12.jpg");
        assert_eq!(g.rows[0].category(), DOC_CATEGORY);
        assert_eq!(g.rows[0].date().as_deref(), Some("2019-12-31"));

        assert!(parse_grid(r#"{"total":0,"records":0,"rows":null}"#)
            .unwrap()
            .rows
            .is_empty());
        assert!(parse_grid(r#"{"rows":[]}"#).unwrap().rows.is_empty());
        assert!(parse_grid("<html>").is_err());
    }

    #[test]
    fn a_row_ecw_cannot_read_is_an_error_not_a_shorter_list() {
        let renamed = r#"{"total":1,"rows":[{"documentId":"1","fileName":"a.pdf"}]}"#;
        assert!(parse_grid(renamed).is_err());
    }

    #[test]
    fn document_ids_are_fhir_ids() {
        let mut d = PortalDoc {
            docid: "123".into(),
            name: "n".into(),
            docname: "x.pdf".into(),
            published: String::new(),
            path: "/p".into(),
            kind: None,
        };
        assert_eq!(d.id(), "doc-123");
        d.docid = "a/b==".into();
        assert!(d.id().starts_with("doc-") && d.id().len() == 20);
        // With no portal id, the stored file names it, so two differ.
        d.docid = String::new();
        let one = d.id();
        d.docname = "y.pdf".into();
        assert_ne!(one, d.id());
    }

    #[test]
    fn binary_formats_verify_by_their_signatures() {
        assert!(verify(b"PK\x03\x04rest", Some("docx")).is_ok());
        assert!(verify(b"GIF89a\x01\x00", Some("GIF")).is_ok());
        assert!(verify(b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1..", Some("doc")).is_ok());
        assert!(verify(b"<html><body>Error</body></html>", Some("docx")).is_err());
        assert!(verify(b"<html><body>Error</body></html>", Some("gif")).is_err());
        assert!(verify(b"<html><body>A page</body></html>", Some("htm")).is_ok());
        assert!(verify(b"<html><body>Error</body></html>", Some("pdf")).is_err());
        assert!(verify(b"%PDF-1.4", Some("pdf")).is_ok());
    }

    #[test]
    fn a_files_type_comes_from_its_bytes_first() {
        assert_eq!(
            content_type(Some("application/octet-stream"), b"%PDF-1.4", "x"),
            "application/pdf"
        );
        assert_eq!(content_type(Some("image/png; x"), b"????", "x"), "image/png");
        assert_eq!(content_type(None, b"????", "a.TIF"), "image/tiff");
    }

    #[test]
    fn the_file_query_carries_the_grids_fields() {
        let d = PortalDoc {
            docid: "7".into(),
            name: "A b".into(),
            docname: "s.pdf".into(),
            published: "01/02/2020".into(),
            path: "/x y".into(),
            kind: None,
        };
        assert_eq!(
            d.file_query(),
            "action=downloadDMPortal&dirpath=%2Fx+y&filename=s.pdf&publishdate=01%2F02%2F2020&docid=7&customName=A+b"
        );
    }
}

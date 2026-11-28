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
/// Pages read at most, so a grid that never says it is done still ends.
const MAX_PAGES: u32 = 50;

/// The id of the health record's DocumentReference and Binary: one per
/// patient and practice, so a new export replaces the last.
pub const CCDA_ID: &str = "ccda";
/// LOINC 34133-9, "Summary of episode note": the C-CDA CCD's document type.
const CCD_LOINC: &str = "34133-9";

// ------------------------------------------------------------ the C-CDA

/// The health record: the render step, then the document.
pub fn fetch_ccda(reader: &mut Reader) -> Result<Vec<u8>, CliError> {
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
    if !is_ccda(&doc.body) {
        return Err(CliError::Upstream(format!(
            "the portal's health record is not a C-CDA document ({} bytes)",
            doc.body.len()
        ))
        .with_remedy("docs/api.md, \"Reading\"; the portal may need its health record page opened first"));
    }
    Ok(doc.body)
}

/// Whether `bytes` are an HL7 CDA document.
pub fn is_ccda(bytes: &[u8]) -> bool {
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(4096)]);
    head.contains("<ClinicalDocument")
}

/// The patient's id in the C-CDA: `recordTarget/patientRole/id`'s first
/// `extension`, the practice's own id for the patient.
pub fn ccda_patient_id(xml: &str) -> Option<String> {
    let role = xml.find("<patientRole")?;
    let rest = &xml[role..];
    let end = rest.find("</patientRole>").unwrap_or(rest.len());
    let rest = &rest[..end];
    let mut at = 0;
    while let Some(i) = rest[at..].find("<id ") {
        let tag_start = at + i;
        let tag_end = rest[tag_start..].find('>').map(|e| tag_start + e)?;
        let tag = &rest[tag_start..tag_end];
        if let Some(ext) = attr(tag, "extension") {
            let ext = ext.trim();
            if !ext.is_empty() {
                return Some(ext.to_string());
            }
        }
        at = tag_end;
    }
    None
}

/// The C-CDA's `effectiveTime` as `YYYY-MM-DD`, when it has one.
pub fn ccda_date(xml: &str) -> Option<String> {
    let head = &xml[..xml.len().min(20_000)];
    let at = head.find("<effectiveTime")?;
    let tag_end = head[at..].find('>')? + at;
    hl7_date(&attr(&head[at..tag_end], "value")?)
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
    /// characters, otherwise a hash of it.
    pub fn id(&self) -> String {
        let ok = !self.docid.is_empty()
            && self.docid.len() <= 59
            && self
                .docid
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.');
        if ok {
            format!("doc-{}", self.docid)
        } else {
            format!("doc-{:016x}", fnv1a(self.docid.as_bytes()))
        }
    }

    /// The published date as `YYYY-MM-DD`.
    pub fn date(&self) -> Option<String> {
        us_date(&self.published)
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

/// Every document the portal lists, newest first as the portal sorts them.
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
        let (rows, total) = parse_grid(&answer.text())?;
        let n = rows.len();
        all.extend(rows);
        if n == 0 || page >= total.unwrap_or(1) || page >= MAX_PAGES {
            break;
        }
        page += 1;
    }
    Ok(all)
}

/// A documents-grid answer: its rows and its page count (`total`).
pub fn parse_grid(text: &str) -> Result<(Vec<PortalDoc>, Option<u32>), CliError> {
    let v: Value = serde_json::from_str(text.trim()).map_err(|_| {
        CliError::Upstream("the portal's document list is not JSON".into())
            .with_remedy("docs/api.md, \"Reading\", has the answer this ecw expects")
    })?;
    let rows = match v.get("rows") {
        Some(Value::Array(rows)) => rows,
        Some(Value::Null) | None if v.get("records").is_some() || v.get("total").is_some() => {
            return Ok((Vec::new(), Some(0)))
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
    let total = v.get("total").and_then(number).map(|n| n as u32);
    let docs = rows.iter().filter_map(row_doc).collect();
    Ok((docs, total))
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

/// One document's file and its type.
pub fn fetch_document(reader: &mut Reader, doc: &PortalDoc) -> Result<(Vec<u8>, String), CliError> {
    let answer = reader.get(&format!("{DOC_FILE}?{}", doc.file_query()))?;
    if answer.status != 200 {
        return Err(CliError::Upstream(format!(
            "the portal answered {} for a document",
            answer.status
        )));
    }
    if answer.body.is_empty() {
        return Err(CliError::Upstream(
            "the portal sent an empty file for a document".into(),
        ));
    }
    let ct = content_type(answer.content_type.as_deref(), &answer.body, &doc.docname);
    if ct == "text/html" {
        return Err(CliError::Upstream(
            "the portal answered a document with a web page, not its file".into(),
        ));
    }
    Ok((answer.body, ct))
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
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "pdf" => "application/pdf",
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "tif" | "tiff" => "image/tiff",
        "gif" => "image/gif",
        "xml" => "application/xml",
        "txt" => "text/plain",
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
        let head = String::from_utf8_lossy(&b[..b.len().min(512)]).to_ascii_lowercase();
        let head = head.trim_start();
        if head.starts_with("<!doctype html") || head.starts_with("<html") {
            Some("text/html")
        } else {
            None
        }
    }
}

fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3)
    })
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

pub fn organization_resource(o: &Organization) -> Value {
    json!({
        "resourceType": "Organization",
        "id": o.id,
        "name": o.name,
        "endpoint": [],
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
pub fn patient_resource(patient_id: &str, org_id: &str) -> Value {
    json!({
        "resourceType": "Patient",
        "id": patient_id,
        "managingOrganization": {"reference": format!("Organization/{org_id}")},
    })
}

pub fn binary(id: &str, content_type: &str, bytes: &[u8]) -> Value {
    json!({
        "resourceType": "Binary",
        "id": id,
        "contentType": content_type,
        "data": base64::engine::general_purpose::STANDARD.encode(bytes),
    })
}

/// The health record's DocumentReference.
pub fn ccda_reference(patient_id: &str, org_id: &str, date: Option<&str>, size: usize) -> Value {
    let mut d = json!({
        "resourceType": "DocumentReference",
        "id": CCDA_ID,
        "status": "current",
        "type": {
            "coding": [{"system": "http://loinc.org", "code": CCD_LOINC, "display": "Summary of episode note"}],
            "text": "Health record (C-CDA)",
        },
        "category": [{"coding": [{
            "system": "http://hl7.org/fhir/us/core/CodeSystem/us-core-documentreference-category",
            "code": "clinical-note",
            "display": "Clinical Note",
        }]}],
        "subject": {"reference": format!("Patient/{patient_id}")},
        "custodian": {"reference": format!("Organization/{org_id}")},
        "description": "Health record from the practice's patient portal",
        "content": [{
            "attachment": {
                "contentType": "application/xml",
                "url": format!("Binary/{CCDA_ID}"),
                "size": size,
                "title": "Health record (C-CDA)",
            },
            "format": {
                "system": "http://ihe.net/fhir/ihe.formatcode.fhir/CodeSystem/formatcode",
                "code": "urn:hl7-org:sdwg:ccda-structuredBody:2.1",
            },
        }],
    });
    if let Some(day) = date {
        d["context"] = json!({"period": {"start": day}});
        d["content"][0]["attachment"]["creation"] = json!(day);
    }
    d
}

/// A published document's DocumentReference.
pub fn document_reference(doc: &PortalDoc, patient_id: &str, org_id: &str, content_type: &str, size: usize) -> Value {
    let id = doc.id();
    let type_text = doc.kind.clone().unwrap_or_else(|| "Document".into());
    let mut d = json!({
        "resourceType": "DocumentReference",
        "id": id,
        "identifier": [{"system": "urn:ecw:portal:docid", "value": doc.docid}],
        "status": "current",
        "type": {"text": type_text},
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
    if let Some(day) = doc.date() {
        d["context"] = json!({"period": {"start": day}});
        d["content"][0]["attachment"]["creation"] = json!(day);
    }
    d
}

// ------------------------------------------------------------ export

/// What `records export` reads, before anything reaches the output: the
/// health record and the patient it names.
pub struct Pulled {
    pub ccda: Vec<u8>,
    pub patient_id: String,
    pub practice_name: Option<String>,
}

/// The health record, the patient's id from it, and the practice's name
/// from the dashboard. Nothing is written yet, so a failure here is an
/// ordinary error.
pub fn pull(reader: &mut Reader, home: Option<&str>) -> Result<Pulled, CliError> {
    let practice_name = match home {
        Some(h) => crate::orgs::page_facts(&reader.get(h)?.text()).practice_name,
        None => None,
    };
    let ccda = fetch_ccda(reader)?;
    let xml = String::from_utf8_lossy(&ccda);
    let patient_id = ccda_patient_id(&xml)
        .map(|id| fhir_id(&id))
        .ok_or_else(|| CliError::Upstream("the portal's health record names no patient id".into()))?;
    Ok(Pulled {
        ccda,
        patient_id,
        practice_name,
    })
}

/// A FHIR id from the portal's patient id: kept when it is one, otherwise a
/// hash of it.
pub fn fhir_id(raw: &str) -> String {
    let ok =
        !raw.is_empty() && raw.len() <= 64 && raw.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.');
    if ok {
        raw.to_string()
    } else {
        format!("p{:016x}", fnv1a(raw.as_bytes()))
    }
}

/// The stream header.
pub fn header(org: &Organization, patient_id: &str) -> Header {
    let mut h = Header::new(
        Source::new(BIN, env!("CARGO_PKG_VERSION")),
        org.clone(),
        context(patient_id, &org.id),
        crate::time::now_rfc3339(),
    );
    h.method = Some(method::PORTAL.into());
    h
}

/// `records export --ndjson`: the stream on `out`. The health record is
/// read before the header; once the header is out, a failure ends the
/// stream with an incomplete trailer, and one document that will not
/// download is a skip.
pub fn export<W: Write>(
    reader: &mut Reader,
    org_name: &str,
    org: &Org,
    home: Option<&str>,
    patient: Option<&str>,
    out: W,
) -> Result<Finished, CliError> {
    let pulled = pull(reader, home)?;
    if let Some(given) = patient.map(str::trim).filter(|p| !p.is_empty()) {
        if given != pulled.patient_id {
            return Err(CliError::NotFound(format!(
                "no patient `{given}` at this login: a portal login is one patient"
            ))
            .with_remedy(format!(
                "`{BIN} patients list --profile <NAME> --org <PRACTICE>` shows its id"
            )));
        }
    }
    let o = organization(org_name, org, pulled.practice_name.as_deref());
    let pid = pulled.patient_id.clone();
    let mut w = RecordsWriter::start(out, &header(&o, &pid))?;
    let result = (|| -> Result<(), CliError> {
        w.resource(&RawResource::from_value(&organization_resource(&o))?)?;
        w.resource(&RawResource::from_value(&patient_resource(&pid, &o.id))?)?;
        let xml = String::from_utf8_lossy(&pulled.ccda);
        let date = ccda_date(&xml);
        w.resource(&RawResource::from_value(&ccda_reference(
            &pid,
            &o.id,
            date.as_deref(),
            pulled.ccda.len(),
        ))?)?;
        w.resource(&RawResource::from_value(&binary(
            CCDA_ID,
            "application/xml",
            &pulled.ccda,
        ))?)?;
        for doc in list_documents(reader)? {
            match fetch_document(reader, &doc) {
                Ok((bytes, ct)) => {
                    w.resource(&RawResource::from_value(&document_reference(
                        &doc,
                        &pid,
                        &o.id,
                        &ct,
                        bytes.len(),
                    ))?)?;
                    w.resource(&RawResource::from_value(&binary(&doc.id(), &ct, &bytes))?)?;
                }
                Err(e) if e.is_auth() => return Err(e),
                Err(e) => w.skip(Skip::from_error("DocumentReference", &doc.id(), &e)),
            }
        }
        Ok(())
    })();
    let finished = w.finish(crate::time::now_rfc3339(), result.as_ref().err())?;
    result.map(|_| finished)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_patient_id_is_the_patient_roles_first_extension() {
        let xml = r#"<ClinicalDocument><recordTarget><patientRole>
            <id root="2.16.840.1.113883.4.1" nullFlavor="UNK"/>
            <id root="1.2.3" extension="E-0001"/>
            <id root="1.2.4" extension="E-0002"/>
            </patientRole></recordTarget></ClinicalDocument>"#;
        assert_eq!(ccda_patient_id(xml).as_deref(), Some("E-0001"));
        assert_eq!(ccda_patient_id("<ClinicalDocument/>"), None);
    }

    #[test]
    fn the_document_date_is_the_first_effective_time() {
        let xml = r#"<ClinicalDocument><effectiveTime value="20200102030405-0000"/></ClinicalDocument>"#;
        assert_eq!(ccda_date(xml).as_deref(), Some("2020-01-02"));
    }

    #[test]
    fn grid_rows_read_as_cells_or_as_objects() {
        let cells = r#"{"page":"1","total":"2","records":"3","rows":[
            {"id":"1","cell":["11","<b>Example letter</b>","f.pdf","s-11.pdf","01/02/2020","","","/dir/a","Letter","1",""]}]}"#;
        let (rows, total) = parse_grid(cells).unwrap();
        assert_eq!(total, Some(2));
        assert_eq!(rows[0].docid, "11");
        assert_eq!(rows[0].name, "Example letter");
        assert_eq!(rows[0].docname, "s-11.pdf");
        assert_eq!(rows[0].path, "/dir/a");
        assert_eq!(rows[0].kind.as_deref(), Some("Letter"));
        assert_eq!(rows[0].date().as_deref(), Some("2020-01-02"));

        let objects = r#"{"total":1,"rows":[{"docid":12,"customname":"","docname":"s-12.jpg","publishDate":"12/31/2019 10:00 AM","path":"/d"}]}"#;
        let (rows, _) = parse_grid(objects).unwrap();
        assert_eq!(rows[0].docid, "12");
        assert_eq!(rows[0].name, "s-12.jpg");
        assert_eq!(rows[0].date().as_deref(), Some("2019-12-31"));

        let (rows, _) = parse_grid(r#"{"total":0,"records":0,"rows":null}"#).unwrap();
        assert!(rows.is_empty());
        assert!(parse_grid("<html>").is_err());
    }

    #[test]
    fn document_ids_are_fhir_ids() {
        let mut d = PortalDoc {
            docid: "123".into(),
            name: "n".into(),
            docname: "x.pdf".into(),
            published: String::new(),
            path: String::new(),
            kind: None,
        };
        assert_eq!(d.id(), "doc-123");
        d.docid = "a/b==".into();
        assert!(d.id().starts_with("doc-") && d.id().len() == 20);
        assert_eq!(fhir_id("E-1"), "E-1");
        assert!(fhir_id("a b").starts_with('p'));
    }

    #[test]
    fn a_files_type_comes_from_its_bytes_first() {
        assert_eq!(
            content_type(Some("application/octet-stream"), b"%PDF-1.4", "x"),
            "application/pdf"
        );
        assert_eq!(content_type(Some("image/png; x"), b"????", "x"), "image/png");
        assert_eq!(content_type(None, b"????", "a.TIF"), "image/tiff");
        assert_eq!(content_type(None, b"<!DOCTYPE html><html>", "a.pdf"), "text/html");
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

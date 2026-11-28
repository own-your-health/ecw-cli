//! `patients list`, `records export` and `documents list|download`: the
//! commands that read the patient's records (`records` has the requests).

use std::path::Path;

use pk_cli_core::{output, CliError};
use pk_cli_documents::{fs_safe, Document, DownloadBatch, Paged, RangeArgs, SavedDocument, SkippedDocument};

use crate::auth::Reader;
use crate::cli::{Command, DocumentsCmd, PatientsCmd, RecordsCmd};
use crate::orgs::Org;
use crate::records::{self, PortalDoc, CCDA_ID};

pub fn run(
    cmd: &Command,
    reader: &mut Reader,
    org_name: &str,
    org: &Org,
    json: bool,
    quiet: bool,
) -> Result<(), CliError> {
    match cmd {
        Command::Patients(PatientsCmd::List(_)) => patients(reader, org_name, org, json),
        Command::Records(RecordsCmd::Export(args)) => {
            let home = reader.home();
            let stdout = std::io::stdout();
            let finished = records::export(
                reader,
                org_name,
                org,
                home.as_deref(),
                args.patient.as_deref(),
                stdout.lock(),
            )?;
            if !quiet {
                let counts: Vec<String> = finished_counts(&finished);
                eprintln!("exported {}", counts.join(", "));
            }
            Ok(())
        }
        Command::Documents(DocumentsCmd::List { range, .. }) => {
            let docs = listed(reader, range)?;
            let mut page = Paged::new("document", docs.into_iter().map(|(d, _)| d).collect());
            page.total = Some(page.items.len() as u64);
            page.emit(json);
            Ok(())
        }
        Command::Documents(DocumentsCmd::Download { id, all, output, .. }) => {
            if *all {
                download_all(reader, output, json)
            } else {
                let id = id.as_deref().unwrap_or_default().trim();
                if id.is_empty() {
                    return Err(CliError::Usage("give a document id from `documents list`".into()));
                }
                download_one(reader, id, output, json)
            }
        }
        _ => unreachable!("app dispatches only the reading commands here"),
    }
}

fn finished_counts(f: &pk_med_records::Finished) -> Vec<String> {
    let mut out: Vec<String> = f.trailer.counts.iter().map(|(k, n)| format!("{n} {k}")).collect();
    if !f.trailer.skipped.is_empty() {
        out.push(format!("{} skipped", f.trailer.skipped.len()));
    }
    if out.is_empty() {
        out.push("the stream".into());
    }
    out
}

/// `patients list`: the one patient a login is.
fn patients(reader: &mut Reader, org_name: &str, org: &Org, json: bool) -> Result<(), CliError> {
    let home = reader.home();
    let pulled = records::pull(reader, home.as_deref())?;
    let o = records::organization(org_name, org, pulled.practice_name.as_deref());
    let list = pk_med_records::patient_list(vec![records::context(&pulled.patient_id, &o.id)]);
    if json {
        output::json(&serde_json::to_value(&list).map_err(|e| CliError::Other(format!("serializing: {e}")))?);
    } else {
        println!("{}\t{}", pulled.patient_id, o.name);
    }
    Ok(())
}

/// What a listed document is: the health record, or a published document.
enum Source {
    Ccda,
    Portal(PortalDoc),
}

/// The health record first, then the published documents, newest first,
/// within `range`.
fn listed(reader: &mut Reader, range: &RangeArgs) -> Result<Vec<(Document, Source)>, CliError> {
    let mut out = Vec::new();
    let mut ccda = Document::new(CCDA_ID, "Health record (C-CDA)");
    ccda.category = Some("health record".into());
    ccda.file = Some("health-record.xml".into());
    if range.since.is_none() && range.until.is_none() {
        out.push((ccda, Source::Ccda));
    }
    let mut docs: Vec<(Document, Source)> = records::list_documents(reader)?
        .into_iter()
        .filter(|d| in_range(d.date().as_deref(), range))
        .map(|d| {
            let mut doc = Document::new(d.id(), d.name.clone());
            doc.date = d.date();
            doc.category = d.kind.clone();
            doc.file = Some(d.docname.clone()).filter(|f| !f.is_empty());
            (doc, Source::Portal(d))
        })
        .collect();
    docs.sort_by(|a, b| b.0.date.cmp(&a.0.date));
    out.extend(docs);
    if let Some(n) = range.limit {
        out.truncate(n as usize);
    }
    Ok(out)
}

fn in_range(date: Option<&str>, range: &RangeArgs) -> bool {
    match date {
        Some(d) => range.since.as_deref().is_none_or(|s| d >= s) && range.until.as_deref().is_none_or(|u| d <= u),
        None => range.since.is_none() && range.until.is_none(),
    }
}

fn fetch(reader: &mut Reader, source: &Source) -> Result<Vec<u8>, CliError> {
    match source {
        Source::Ccda => records::fetch_ccda(reader),
        Source::Portal(d) => records::fetch_document(reader, d).map(|(b, _)| b),
    }
}

fn download_one(reader: &mut Reader, id: &str, path: &Path, json: bool) -> Result<(), CliError> {
    if path.is_dir() {
        return Err(CliError::Usage(format!(
            "-o names the file to write; {} is a directory",
            path.display()
        )));
    }
    let all = listed(reader, &RangeArgs::default())?;
    let (doc, source) = all.into_iter().find(|(d, _)| d.id == id).ok_or_else(|| {
        CliError::NotFound(format!("no document `{id}`")).with_remedy("`ecw documents list` shows the ids")
    })?;
    let bytes = fetch(reader, &source)?;
    write_file(path, &bytes)?;
    pk_cli_documents::emit(
        &SavedDocument::from_document(&doc, path.display().to_string(), bytes.len() as u64),
        json,
    );
    Ok(())
}

fn download_all(reader: &mut Reader, dir: &Path, json: bool) -> Result<(), CliError> {
    if dir.exists() && !dir.is_dir() {
        return Err(CliError::Usage(format!(
            "--all saves into a directory; {} is a file",
            dir.display()
        )));
    }
    crate::fsutil::create_private_dir(dir)?;
    let mut saved = Vec::new();
    let mut skipped = Vec::new();
    for (doc, source) in listed(reader, &RangeArgs::default())? {
        match fetch(reader, &source) {
            Ok(bytes) => {
                let path = dir.join(file_name(&doc));
                write_file(&path, &bytes)?;
                saved.push(SavedDocument::from_document(
                    &doc,
                    path.display().to_string(),
                    bytes.len() as u64,
                ));
            }
            Err(e) if e.is_auth() => return Err(e),
            Err(e) => skipped
                .push(SkippedDocument::new(doc.id.clone(), e.message()).with_code(pk_cli_documents::SKIP_UPSTREAM)),
        }
    }
    pk_cli_documents::emit(
        &DownloadBatch::new(dir.display().to_string(), saved).with_skipped(skipped),
        json,
    );
    Ok(())
}

/// `<date>-<id>.<ext>`: unique by id, sorted by date.
fn file_name(doc: &Document) -> String {
    let ext = doc
        .file
        .as_deref()
        .and_then(|f| f.rsplit_once('.'))
        .map(|(_, e)| e.to_ascii_lowercase())
        .filter(|e| !e.is_empty() && e.len() <= 5 && e.bytes().all(|b| b.is_ascii_alphanumeric()))
        .unwrap_or_else(|| "bin".into());
    let stem = match &doc.date {
        Some(d) => format!("{d}-{}", doc.id),
        None => doc.id.clone(),
    };
    format!("{}.{ext}", fs_safe(&stem))
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<(), CliError> {
    crate::fsutil::write_private(path, bytes)
}

//! CSV, HTML and JSON reports written next to the recovered files.

use super::naming::utc_datetime;
use super::{FileStatus, RecoveredFile, RecoveryReport};
use crate::session::Session;
use crate::Result;
use salvage_io::{EntryState, SalvageError};
use std::fmt::Write as _;
use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) fn write_all(report: &RecoveryReport, session: &Session) -> Result<()> {
    let write = |path: &std::path::Path, body: String| {
        fs::write(path, body).map_err(|e| {
            SalvageError::Other(format!("cannot write report {}: {e}", path.display()))
        })
    };
    write(
        &report.dest_dir.join("DriveSalvage report.csv"),
        csv(report),
    )?;
    write(
        &report.dest_dir.join("DriveSalvage report.html"),
        html(report, session),
    )?;
    let json = serde_json::to_string_pretty(report)
        .map_err(|e| SalvageError::Other(format!("cannot serialise report: {e}")))?;
    write(&report.dest_dir.join(super::REPORT_JSON), json)?;
    Ok(())
}

fn condition(status: &FileStatus) -> &'static str {
    match status {
        FileStatus::Intact => "Intact",
        FileStatus::Damaged { .. } => "Damaged",
        FileStatus::Unconfirmed(_) => "Check",
        FileStatus::Failed { .. } => "Failed",
    }
}

fn note(f: &RecoveredFile) -> String {
    let problem = f.status.problem(|n| format!("{n} bytes"));
    let state = state_note(f.state);
    match (state.is_empty(), problem.is_empty()) {
        (_, true) => state.to_string(),
        (true, false) => problem,
        (false, false) => format!("{state}. {problem}"),
    }
}

fn state_note(state: Option<EntryState>) -> &'static str {
    match state {
        Some(EntryState::Active) => "",
        Some(EntryState::Deleted) => "Deleted file",
        Some(EntryState::Orphaned) => "Original folder was lost; placed in Orphaned files",
        None => "Found by deep scan: original name and folder are unknown",
    }
}

fn csv_field(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

fn csv(report: &RecoveryReport) -> String {
    let mut out = String::from("source,destination,size_bytes,sha256,condition,bad_bytes,note\r\n");
    for f in &report.files {
        let bad = match f.status {
            FileStatus::Damaged {
                unreadable,
                overwritten,
                missing,
            } => unreadable + overwritten + missing,
            _ => 0,
        };
        let dest = f
            .dest
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        let _ = write!(
            out,
            "{},{},{},{},{},{},{}\r\n",
            csv_field(&f.source),
            csv_field(&dest),
            f.size,
            f.sha256.as_deref().unwrap_or(""),
            condition(&f.status),
            bad,
            csv_field(&note(f))
        );
    }
    out
}

fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

fn html(report: &RecoveryReport, session: &Session) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let info = session.info();
    let source = match &info.device {
        Some(d) => format!("{} ({})", d.model, d.path),
        None => info.description.clone(),
    };
    let status = match &report.aborted_reason {
        None => "Completed".to_string(),
        Some(r) => format!("Stopped early: {r}"),
    };
    let mut rows = String::new();
    for f in &report.files {
        let cond = condition(&f.status);
        let dest = f
            .dest
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        let _ = writeln!(
            rows,
            "<tr class=\"{}\"><td>{}</td><td>{}</td><td class=\"num\">{}</td><td>{}</td><td>{}</td><td class=\"hash\">{}</td></tr>",
            cond.to_lowercase(),
            esc(&f.source),
            esc(&dest),
            f.size,
            cond,
            esc(&note(f)),
            f.sha256.as_deref().unwrap_or("")
        );
    }
    format!(
        r#"<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"><title>DriveSalvage recovery report</title>
<style>
body{{font:14px/1.45 -apple-system,"Segoe UI",sans-serif;margin:32px;color:#1d2430}}
h1{{font-size:22px;margin:0 0 4px}} .meta{{color:#5b6576;margin-bottom:20px}}
.cards{{display:flex;gap:12px;margin-bottom:24px}} .card{{border-radius:10px;padding:12px 18px;background:#f3f5f8}}
.card b{{display:block;font-size:22px}} .ok b{{color:#1a7f4b}} .warn b{{color:#a35d00}} .bad b{{color:#b42318}}
table{{border-collapse:collapse;width:100%}} th,td{{text-align:left;padding:6px 8px;border-bottom:1px solid #e4e7ec;vertical-align:top}}
th{{background:#f8f9fb;position:sticky;top:0}} .num{{text-align:right;white-space:nowrap}} .hash{{font-family:monospace;font-size:11px;color:#5b6576;word-break:break-all}}
tr.damaged td:nth-child(4),tr.check td:nth-child(4){{color:#a35d00;font-weight:600}} tr.failed td:nth-child(4){{color:#b42318;font-weight:600}} tr.intact td:nth-child(4){{color:#1a7f4b}}
</style></head><body>
<h1>DriveSalvage recovery report</h1>
<div class="meta">Source: {source}<br>Created: {created} UTC<br>Status: {status}<br>The source drive was only read, never written.</div>
<div class="cards"><div class="card ok"><b>{intact}</b>Intact</div><div class="card warn"><b>{damaged}</b>Damaged or to check</div><div class="card bad"><b>{failed}</b>Failed</div><div class="card"><b>{bytes}</b>Bytes recovered</div></div>
<p><b>Intact</b>: every byte was read from healthy sectors and the copy was verified with SHA-256. <b>Damaged</b>: recovered, but part of it was unreadable or already overwritten; the notes say how much. <b>Check</b>: recovered, but open it to make sure it is whole and the right file.</p>
<table><thead><tr><th>Original location</th><th>Recovered to</th><th class="num">Size (bytes)</th><th>Condition</th><th>Notes</th><th>SHA-256</th></tr></thead>
<tbody>
{rows}</tbody></table></body></html>
"#,
        source = esc(&source),
        created = utc_datetime(now),
        status = esc(&status),
        intact = report.intact,
        damaged = report.damaged,
        failed = report.failed,
        bytes = report.bytes_written,
        rows = rows
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_quotes_only_when_needed() {
        assert_eq!(csv_field("plain"), "plain");
        assert_eq!(csv_field("a,b"), "\"a,b\"");
        assert_eq!(csv_field("say \"hi\""), "\"say \"\"hi\"\"\"");
    }

    #[test]
    fn html_escapes_names() {
        assert_eq!(esc("<script>&\"'"), "&lt;script&gt;&amp;&quot;&#39;");
    }
}

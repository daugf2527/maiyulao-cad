//! Read-only replay of request events from the runtime's opt-in JSONL sink.
//! Never dispatch a command or open a document named by the input.
use crate::cad_trace::{JOURNAL_VERSION, MAX_JOURNAL_BYTES, MAX_RECORD_BYTES};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;

// Independent bounds for the request index and returned JSON. A limit in
// events alone cannot bound the response size for deeply nested placements.
const MAX_TRACES: usize = 100_000;
const MAX_PAGE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Deserialize, Serialize)]
struct Record {
    ts_ms: u64,
    tid: String,
    node: String,
    data: Value,
    version: Option<u32>,
    trace_id: Option<String>,
    seq: Option<u64>,
}

#[derive(Default)]
struct Request {
    last_seq: u64,
    outcome: Option<bool>,
    selected: bool,
    /// `trace.entity` events this request counted but did not write, by stage.
    suppressed: BTreeMap<String, u64>,
}

fn invalid(why: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why.into())
}

fn is_id(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn matches_source(data: &Value, selector: &str) -> bool {
    let same = |v: &Value| v.as_str().is_some_and(|s| s.eq_ignore_ascii_case(selector));
    let detail = &data["detail"];
    same(&data["source"])
        || [
            "handle",
            "lineage_id",
            "source_ref",
            "instance",
            "parent",
            "child",
        ]
        .iter()
        .any(|&k| same(&detail[k]))
        || same(&detail["pdf_origin"]["instance"])
        || detail["placements"].as_array().is_some_and(|chain| {
            chain.iter().any(|p| same(&p["lineage_id"]) || same(&p["handle"]))
        })
        || detail["insert_handle_path"]
            .as_array()
            .is_some_and(|p| p.iter().any(same))
}

#[derive(Default)]
struct Replay {
    by_id: HashMap<String, Request>,
    events: Vec<Record>,
    total: usize,
    diagnostics_skipped: usize,
    page_bytes: usize,
}

struct Filter<'a> {
    trace: Option<&'a str>,
    source: Option<&'a str>,
    offset: usize,
    limit: usize,
}

impl Replay {
    fn accept(&mut self, event: Record, size: usize, filter: &Filter<'_>) -> io::Result<()> {
        if !event.data.is_object() {
            return Err(invalid("expected an object in data"));
        }
        if event.version.is_none()
            && event.trace_id.is_none()
            && event.seq.is_none()
            && !event.node.starts_with("trace.")
        {
            // Existing diagnostics outside request scopes, including pre-journal logs.
            self.diagnostics_skipped += 1;
            return Ok(());
        }
        let id = event
            .trace_id
            .as_deref()
            .filter(|s| is_id(s))
            .ok_or_else(|| invalid("missing or invalid trace_id"))?;
        if event.version != Some(JOURNAL_VERSION) {
            return Err(invalid("unsupported trace version"));
        }
        if event.node == "trace.begin" && self.by_id.len() >= MAX_TRACES {
            return Err(invalid("too many requests in this log"));
        }
        let request = self.by_id.entry(id.to_owned()).or_default();
        if request.outcome.is_some()
            || (request.last_seq == 0) != (event.node == "trace.begin")
            || event.seq != Some(request.last_seq + 1)
        {
            return Err(invalid("missing, repeated or out-of-order trace event"));
        }
        request.last_seq += 1;
        let d = &event.data;
        match event.node.as_str() {
            "trace.begin"
                if d["verb"].is_string()
                    && d["transport"].is_string()
                    && d["build"].is_string() =>
            {
                ()
            }
            "trace.entity"
                if d["stage"].is_string() && d["source"].is_string() && d["detail"].is_object() =>
            {
                ()
            }
            "trace.step" if d["stage"].is_string() => (),
            "trace.end" if d["ok"].is_boolean() => {
                request.outcome = d["ok"].as_bool();
                if let Some(stages) = d["trace_entity_suppressed_by_stage"].as_object() {
                    for (stage, count) in stages {
                        let count = count
                            .as_u64()
                            .ok_or_else(|| invalid("malformed suppressed entity count"))?;
                        let total = request.suppressed.entry(stage.clone()).or_insert(0);
                        *total = total.saturating_add(count);
                    }
                }
            }
            name if name.starts_with("trace.") => {
                return Err(invalid("unsupported or malformed trace event"))
            }
            _ => {
                // Validate sequence continuity for legacy nodes but never echo their fields.
                self.diagnostics_skipped += 1;
                return Ok(());
            }
        }
        if filter
            .trace
            .is_some_and(|trace| !id.eq_ignore_ascii_case(trace))
            || filter
                .source
                .is_some_and(|s| event.node != "trace.entity" || !matches_source(d, s))
        {
            return Ok(());
        }
        request.selected = true;
        if self.total >= filter.offset
            && self.events.len() < filter.limit
            && self.page_bytes <= MAX_PAGE_BYTES
        {
            self.page_bytes += size;
            // Once exceeded, stop collecting entirely. A later small record
            // must never jump over the row that belongs on the next page.
            if self.page_bytes <= MAX_PAGE_BYTES {
                self.events.push(event);
            }
        }
        self.total += 1;
        Ok(())
    }

    fn result(self, filter: &Filter<'_>) -> io::Result<Value> {
        if self.by_id.is_empty() {
            return Err(invalid("no versioned request events in this log"));
        }
        let selected = self.by_id.values().filter(|r| r.selected);
        let incomplete = selected.clone().filter(|r| r.outcome.is_none()).count();
        let total_traces = selected.clone().count();
        // Request completion and record completeness are separate facts: a finished request
        // may still have dropped entity events under the production cap.
        let mut suppressed: BTreeMap<String, u64> = BTreeMap::new();
        for request in selected {
            for (stage, count) in &request.suppressed {
                let total = suppressed.entry(stage.clone()).or_insert(0);
                *total = total.saturating_add(*count);
            }
        }
        let suppressed_total = suppressed.values().fold(0u64, |a, b| a.saturating_add(*b));
        let mut events = Vec::with_capacity(self.events.len());
        for record in self.events {
            let outcome = record
                .trace_id
                .as_deref()
                .and_then(|id| self.by_id.get(id))
                .and_then(|r| r.outcome);
            let mut value = serde_json::to_value(record)?;
            value["outcome"] = json!(outcome);
            events.push(value);
        }
        Ok(json!({
            "ok": true, "version": JOURNAL_VERSION, "total": self.total,
            "offset": filter.offset, "limit": filter.limit,
            "truncated": filter.offset.saturating_add(events.len()) < self.total,
            "traces": total_traces, "incomplete_traces": incomplete,
            "complete": total_traces != 0 && incomplete == 0,
            "entity_events_suppressed": suppressed_total,
            "entity_events_suppressed_by_stage": suppressed,
            "diagnostics_skipped": self.diagnostics_skipped, "events": events,
        }))
    }
}

/// Validate the whole snapshot, including records after the selected page.
/// A final whole event without a matching trace.end is reported as incomplete.
/// A partial JSON line, a sequence gap or a duplicate is a hard error.
pub fn replay(
    path: &Path,
    trace_id: Option<&str>,
    source: Option<&str>,
    offset: usize,
    limit: usize,
) -> io::Result<Value> {
    let source = source.map(|s| s.strip_prefix("instance:").unwrap_or(s));
    if trace_id.is_some_and(|s| !is_id(s))
        || source.is_some_and(str::is_empty)
        || !(1..=1000).contains(&limit)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a 32-digit hexadecimal trace ID, nonempty source and limit 1..1000",
        ));
    }
    let filter = Filter {
        trace: trace_id,
        source,
        offset,
        limit,
    };
    // Opening a FIFO for reading alone could block before the handle check.
    if !path.metadata()?.is_file() {
        return Err(invalid("expected a regular log file"));
    }
    let file = File::open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > MAX_JOURNAL_BYTES {
        return Err(invalid("expected a regular log file up to 1 GiB"));
    }
    // Fix the snapshot boundary before reading a file that other requests can append to.
    let mut input = BufReader::new(file.take(metadata.len().min(MAX_JOURNAL_BYTES + 1)));
    let mut state = Replay::default();
    let mut line = Vec::new();
    let mut line_number: u64 = 0;
    loop {
        line.clear();
        let len = input
            .by_ref()
            .take(MAX_RECORD_BYTES + 1)
            .read_until(b'\n', &mut line)?;
        if len == 0 {
            break;
        }
        line_number += 1;
        if len as u64 > MAX_RECORD_BYTES || line.last() != Some(&b'\n') {
            return Err(invalid(format!(
                "line {line_number}: oversized or incomplete JSONL record"
            )));
        }
        let record = serde_json::from_slice(&line)
            .map_err(|_| invalid(format!("line {line_number}: invalid trace record")))?;
        state
            .accept(record, len, &filter)
            .map_err(|e| invalid(format!("line {line_number}: {e}")))?;
    }
    if input.into_inner().limit() != 0 {
        return Err(invalid("log shrank during replay"));
    }
    state.result(&filter)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::NamedTempFile;

    const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn row(id: &str, seq: usize, node: &str, data: Value) -> String {
        format!(
            "{}\n",
            json!({
                "ts_ms": 1, "tid":"t", "trace_id": id, "seq":seq,
                "node":node, "data":data, "version": JOURNAL_VERSION
            })
        )
    }

    fn begin(id: &str) -> String {
        row(
            id,
            1,
            "trace.begin",
            json!({"verb":"query","transport":"cli","build":"test"}),
        )
    }

    #[test]
    fn interleaved_requests_filter_by_instance_and_show_terminal_status() -> io::Result<()> {
        let mut f = NamedTempFile::new()?;
        let entity = json!({"stage":"render.placement","source":A,"detail":{
            "insert_handle_path":["2A", "BC[1,2]"], "lineage_id":B
        }});
        let log = [
            begin(A),
            begin(B),
            row(B, 2, "trace.entity", entity.clone()),
            row(A, 2, "doc.load", json!({"comment":"sensitive"})),
            row(A, 3, "trace.entity", entity),
            row(B, 3, "trace.end", json!({"ok":false})),
        ]
        .concat();
        f.write_all(log.as_bytes())?;
        let page = replay(f.path(), None, Some("2a"), 0, 1)?;
        assert_eq!(page["total"], 2);
        assert_eq!(page["incomplete_traces"], 1);
        assert_eq!(page["truncated"], true);
        assert_eq!(page["events"][0]["outcome"], false);
        assert_eq!(page["events"][0]["trace_id"], B);
        let page = replay(f.path(), None, Some(B), 1, 1)?;
        assert!(page["events"][0]["outcome"].is_null());
        assert_eq!(page["events"][0]["seq"], 3);
        assert_eq!(page["truncated"], false);
        let selected = replay(f.path(), Some(B), Some(&format!("instance:{A}")), 0, 1)?;
        assert_eq!(selected["total"], 1);
        assert_eq!(selected["complete"], true);
        assert_eq!(replay(f.path(), None, Some("2"), 0, 1)?["total"], 0);
        let all = replay(f.path(), None, None, 0, 10)?;
        assert!(!all.to_string().contains("sensitive"));
        assert_eq!(all["diagnostics_skipped"], 1);
        assert_eq!(std::fs::read_to_string(f.path())?, log);
        Ok(())
    }

    #[test]
    fn finished_requests_still_report_dropped_entity_events() -> io::Result<()> {
        let entity = json!({"stage":"pdf.import","source":A,"detail":{}});
        let log = [
            begin(A),
            row(A, 2, "trace.entity", entity),
            row(
                A,
                3,
                "trace.end",
                json!({"ok":true,"trace_entity_suppressed":1,
                       "trace_entity_suppressed_by_stage":{"pdf.import":1}}),
            ),
            begin(B),
            row(
                B,
                2,
                "trace.end",
                json!({"ok":true,"trace_entity_suppressed":0,
                       "trace_entity_suppressed_by_stage":{}}),
            ),
        ]
        .concat();
        let mut f = NamedTempFile::new()?;
        f.write_all(log.as_bytes())?;
        let all = replay(f.path(), None, None, 0, 10)?;
        assert_eq!(all["complete"], true);
        assert_eq!(all["entity_events_suppressed"], 1);
        assert_eq!(all["entity_events_suppressed_by_stage"]["pdf.import"], 1);
        let clean = replay(f.path(), Some(B), None, 0, 10)?;
        assert_eq!(clean["complete"], true);
        assert_eq!(clean["entity_events_suppressed"], 0);
        assert_eq!(clean["entity_events_suppressed_by_stage"], json!({}));

        let mut bad = NamedTempFile::new()?;
        let end = json!({"ok":true,"trace_entity_suppressed_by_stage":{"pdf.import":-1}});
        write!(bad, "{}{}", begin(A), row(A, 2, "trace.end", end))?;
        let err = replay(bad.path(), None, None, 0, 1).expect_err("negative count");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        Ok(())
    }

    #[test]
    fn corrupted_tail_is_visible_even_when_first_page_is_full() -> io::Result<()> {
        let end = row(A, 2, "trace.end", json!({"ok":true}));
        let bad = [
            begin(A),
            row(A, 3, "trace.step", json!({"stage":"op"})),
            row(A, 2, "trace.entity", json!({})),
            format!("{end}{end}"),
            end.trim_end().to_owned(),
            "{}\n".into(),
            "a".repeat(MAX_RECORD_BYTES as usize + 1),
        ];
        for tail in bad {
            let mut file = NamedTempFile::new()?;
            write!(file, "{}{}", begin(A), tail)?;
            let err = replay(file.path(), None, None, 0, 1).expect_err("invalid suffix");
            assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        }
        Ok(())
    }
}

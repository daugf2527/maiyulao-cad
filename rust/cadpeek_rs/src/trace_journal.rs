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

#[derive(Clone, Copy, PartialEq, Eq)]
enum TraceOutcome {
    Ok,
    Err,
    /// `trace.end` arrived with `ok: null` (OTel `Unset`, e.g. HTTP 4xx client error).
    Unset,
}

impl TraceOutcome {
    fn from_json(value: &Value) -> Option<Self> {
        if value.is_null() {
            Some(Self::Unset)
        } else {
            value.as_bool().map(|ok| if ok { Self::Ok } else { Self::Err })
        }
    }

    fn as_json(self) -> Value {
        match self {
            Self::Ok => json!(true),
            Self::Err => json!(false),
            Self::Unset => Value::Null,
        }
    }
}

#[derive(Default)]
struct Request {
    last_seq: u64,
    /// `None` strictly means no `trace.end` has been seen yet (incomplete trace).
    outcome: Option<TraceOutcome>,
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

/// A `--source` filter keeps the kind of identity it names.
///
/// A lineage ID, a handle, a parent and the placement chain are shared by every
/// placement of one block entity, while `instance:ID` names exactly one placement.
/// Folding the prefix into a bare ID would let `instance:L` return the
/// successful events of every placement whose lineage happens to be `L`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Selector<'a> {
    /// A bare ID matches any identity field, as `doctor --replay --source ID` documents.
    Any(&'a str),
    /// `instance:ID` matches only fields that identify one placement.
    Instance(&'a str),
}

impl<'a> Selector<'a> {
    /// Same prefix rule as the selector the request itself received.
    fn parse(text: &'a str) -> Self {
        match text.strip_prefix(INSTANCE_PREFIX) {
            Some(id) => Self::Instance(id),
            None => Self::Any(text),
        }
    }

    fn id(self) -> &'a str {
        match self {
            Self::Any(id) | Self::Instance(id) => id,
        }
    }

    fn matches(self, data: &Value) -> bool {
        match self {
            Self::Any(id) => matches_any(data, id),
            Self::Instance(id) => matches_instance(data, id),
        }
    }
}

const INSTANCE_PREFIX: &str = "instance:";

/// Stages whose event `source` is, by construction, the instance ID of one
/// placement: origin index rows, PDF marks, and returned PDF identities.
/// Every other stage keys `source` by lineage ID, source_ref or selector text.
const INSTANCE_STAGES: [&str; 5] = [
    "query.placement",
    "render.placement",
    "pdf.mark",
    "pdf.import",
    "query.returned",
];

fn same_id(v: &Value, id: &str) -> bool {
    v.as_str().is_some_and(|s| s.eq_ignore_ascii_case(id))
}

fn matches_any(data: &Value, selector: &str) -> bool {
    let same = |v: &Value| same_id(v, selector);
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

/// Only instance fields count. A request selected by `instance:ID` records the
/// selector kind, so its failure stays findable even though nothing resolved.
fn matches_instance(data: &Value, id: &str) -> bool {
    let detail = &data["detail"];
    let keyed_by_instance = data["stage"]
        .as_str()
        .is_some_and(|stage| INSTANCE_STAGES.contains(&stage))
        || detail["selector"].as_str() == Some("instance");
    (keyed_by_instance && same_id(&data["source"], id))
        || same_id(&detail["instance"], id)
        || same_id(&detail["pdf_origin"]["instance"], id)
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
    source: Option<Selector<'a>>,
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
            "trace.end" if d.get("ok").is_some_and(|v| v.is_boolean() || v.is_null()) => {
                request.outcome = d.get("ok").and_then(TraceOutcome::from_json);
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
                .is_some_and(|s| event.node != "trace.entity" || !s.matches(d))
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
                .and_then(|r| r.outcome)
                .map_or(Value::Null, TraceOutcome::as_json);
            let mut value = serde_json::to_value(record)?;
            value["outcome"] = outcome;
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
    let source = source.map(Selector::parse);
    if trace_id.is_some_and(|s| !is_id(s))
        || source.is_some_and(|s| s.id().is_empty())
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

    /// Two placements I1 and I2 of one block entity share lineage L, handle
    /// 27AFE and parent P. Issue #886: `instance:L` returned I1's success.
    #[test]
    fn instance_selector_keeps_its_kind_across_shared_lineage() -> io::Result<()> {
        const I1: &str = "9820c6ec468d4826f6230b1fdf8afc61";
        const I2: &str = "11111111111111111111111111111112";
        const L: &str = "234a2702b24c0612160a52a0124e7e97";
        const P: &str = "cccccccccccccccccccccccccccccccc";
        const T: [&str; 6] = [
            "00000000000000000000000000000001",
            "00000000000000000000000000000002",
            "00000000000000000000000000000003",
            "00000000000000000000000000000004",
            "00000000000000000000000000000005",
            "00000000000000000000000000000006",
        ];
        let placement = |instance: &str, insert: &str| {
            json!({"stage":"query.placement","source":instance,"detail":{
                "handle":"27AFE","lineage_id":L,"parent":P,"kind":"ARC",
                "insert_handle_path":[insert],
                "placements":[{"handle":insert,"lineage_id":P}]
            }})
        };
        let measured = |selector: &str,
                        source: &str,
                        instance: Option<&str>,
                        lineage: Option<&str>| {
            let ok = lineage.is_some();
            let (handle, error) = if ok {
                (json!("27AFE"), Value::Null)
            } else {
                (Value::Null, json!("STALE_SOURCE"))
            };
            json!({"stage":"measure.source","source":source,"detail":{
                "ok":ok,"selector":selector,"handle":handle,"error_code":error,
                "lineage_id":lineage,"instance":instance
            }})
        };
        let end = |id: &str, ok: bool| row(id, 3, "trace.end", json!({"ok":ok}));
        let mut f = NamedTempFile::new()?;
        let log = [
            // query --origin-index lists both placements in one request.
            begin(T[0]),
            row(T[0], 2, "trace.entity", placement(I1, "13431")),
            row(T[0], 3, "trace.entity", placement(I2, "13432")),
            row(T[0], 4, "trace.end", json!({"ok":true})),
            // measure --source instance:I1 succeeds and resolves lineage L.
            begin(T[1]),
            row(T[1], 2, "trace.entity", measured("instance", I1, Some(I1), Some(L))),
            end(T[1], true),
            // measure --source instance:L names no placement and fails.
            begin(T[2]),
            row(T[2], 2, "trace.entity", measured("instance", L, None, None)),
            end(T[2], false),
            // measure --source L selects the same object by lineage.
            begin(T[3]),
            row(T[3], 2, "trace.entity", measured("native", L, None, Some(L))),
            end(T[3], true),
            // measure --source instance:27AFE gives a short handle as an instance.
            begin(T[4]),
            row(T[4], 2, "trace.entity", measured("instance", "27AFE", None, None)),
            end(T[4], false),
            // A whole-model length row whose PDF origin is placement I2.
            begin(T[5]),
            row(
                T[5],
                2,
                "trace.entity",
                json!({"stage":"measure.contribution","source":"v1.ab","detail":{
                    "handle":"27AFE","lineage_id":L,
                    "pdf_origin":{"kind":"ARC","instance":I2,"part":0}
                }}),
            ),
            end(T[5], true),
        ]
        .concat();
        f.write_all(log.as_bytes())?;
        let picked = |source: &str| -> io::Result<Vec<(String, String, Value)>> {
            let page = replay(f.path(), None, Some(source), 0, 100)?;
            assert_eq!(page["truncated"], false);
            assert_eq!(page["complete"], page["traces"] != 0);
            Ok(page["events"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| {
                    let stage = e["data"]["stage"].as_str().unwrap().to_owned();
                    (e["trace_id"].as_str().unwrap().to_owned(), stage, e["outcome"].clone())
                })
                .collect())
        };
        let ev = |t: &str, stage: &str, ok: bool| (t.to_owned(), stage.to_owned(), json!(ok));

        // Wrong instance: only the failed request, never I1's successful lineage match.
        assert_eq!(
            picked(&format!("instance:{L}"))?,
            [ev(T[2], "measure.source", false)]
        );
        // The real instance still finds its index row and its own measurement, in any case.
        let one = [ev(T[0], "query.placement", true), ev(T[1], "measure.source", true)];
        assert_eq!(picked(&format!("instance:{I1}"))?, one);
        assert_eq!(picked(&format!("instance:{}", I1.to_ascii_uppercase()))?, one);
        // A second placement of the same lineage stays separate from I1's measurement.
        assert_eq!(
            picked(&format!("instance:{I2}"))?,
            [ev(T[0], "query.placement", true), ev(T[5], "measure.contribution", true)]
        );
        // A short handle given as an instance is not a handle search.
        assert_eq!(
            picked("instance:27afe")?,
            [ev(T[4], "measure.source", false)]
        );
        // The shared parent is never an instance.
        assert!(picked(&format!("instance:{P}"))?.is_empty());

        // Bare selectors keep the documented wide search.
        let lineage = picked(L)?;
        assert_eq!(
            lineage,
            [
                ev(T[0], "query.placement", true),
                ev(T[0], "query.placement", true),
                ev(T[1], "measure.source", true),
                ev(T[2], "measure.source", false),
                ev(T[3], "measure.source", true),
                ev(T[5], "measure.contribution", true),
            ]
        );
        assert_eq!(picked("27afe")?.len(), 6);
        assert_eq!(picked(P)?.len(), 2);

        // The prefix is matched as the request matched it, and an empty instance is refused.
        assert!(picked(&format!("INSTANCE:{I1}"))?.is_empty());
        let err = replay(f.path(), None, Some("instance:"), 0, 1).expect_err("empty instance");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        Ok(())
    }

    #[test]
    fn selector_parse_keeps_kind() {
        assert_eq!(Selector::parse("instance:AB"), Selector::Instance("AB"));
        assert_eq!(Selector::parse("AB"), Selector::Any("AB"));
        assert_eq!(Selector::parse("instance:"), Selector::Instance(""));
        // A source event logged before the selector kind existed only matches by
        // its resolved instance, never by the selector text it failed on.
        let legacy_failure = json!({"stage":"measure.source","source":"ab","detail":{"ok":false}});
        assert!(!Selector::Instance("AB").matches(&legacy_failure));
        assert!(Selector::Any("AB").matches(&legacy_failure));
        let legacy_success = json!({"stage":"measure.source","source":"ab","detail":{
            "ok":true,"instance":"ab","lineage_id":"cd"
        }});
        assert!(Selector::Instance("AB").matches(&legacy_success));
        assert!(!Selector::Instance("CD").matches(&legacy_success));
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

    #[test]
    fn unset_trace_end_counts_as_complete_while_missing_end_is_incomplete() -> io::Result<()> {
        let mut f = NamedTempFile::new()?;
        let log = [
            begin(A),
            row(A, 2, "trace.end", json!({"ok": null, "error_code": "NOT_FOUND"})),
            begin(B),
        ]
        .concat();
        f.write_all(log.as_bytes())?;
        let unset_only = replay(f.path(), Some(A), None, 0, 10)?;
        assert_eq!(unset_only["complete"], true);
        assert_eq!(unset_only["incomplete_traces"], 0);
        assert!(unset_only["events"][1]["outcome"].is_null());

        let all = replay(f.path(), None, None, 0, 10)?;
        assert_eq!(all["complete"], false);
        assert_eq!(all["incomplete_traces"], 1);

        // Missing `ok` key must be rejected as malformed, never silently coerced to Unset.
        let mut missing_ok = NamedTempFile::new()?;
        write!(
            missing_ok,
            "{}{}",
            begin(A),
            row(A, 2, "trace.end", json!({"error_code": "RUNTIME_ERROR"}))
        )?;
        let err = replay(missing_ok.path(), None, None, 0, 10).expect_err("missing ok key");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        Ok(())
    }
}

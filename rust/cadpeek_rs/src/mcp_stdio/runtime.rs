//! One reader, a bounded worker queue and one writer. No transport I/O under the state lock.
use super::*;
#[cfg(unix)]
use cad_sidecar::stroke_ocr::InterruptiblePipe;
use std::collections::{HashMap, VecDeque};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Condvar, Mutex, MutexGuard,
};
use std::time::{Duration, Instant};

const MAX_JOBS: usize = 64;
const MAX_REPLIES: usize = 128;
const MAX_CONTROL: usize = 256;
const MAX_CONTROL_BYTES: usize = 4 << 20;
const DRAIN: Duration = Duration::from_secs(10);
#[cfg(unix)]
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);

pub(super) fn valid_id(id: &Value) -> bool {
    id.is_i64() || id.is_u64() || id.as_str().is_some_and(|s| s.len() <= 4096)
}

#[derive(Clone)]
struct Ticket {
    id: Value,
    flag: CancelFlag,
}

impl Ticket {
    fn cancelled(&self) -> bool {
        self.flag.load(Ordering::Acquire)
    }
}

struct Job {
    ticket: Ticket,
    request: Value,
    framing: WireFraming,
    bytes: usize,
    /// Session revision at admission; a later `initialize` does not change it.
    protocol: McpProtocol,
}

struct Reply {
    body: String,
    _permit: Option<output::Permit>,
    framing: WireFraming,
    ticket: Option<Ticket>,
}

#[derive(Default)]
struct Queue {
    frames: VecDeque<Reply>,
    bytes: usize,
}

impl Queue {
    fn push(&mut self, frame: Reply, count: usize, bytes: usize) -> Result<(), Reply> {
        if self.frames.len() >= count || frame.body.len() > bytes - self.bytes {
            return Err(frame);
        }
        self.bytes += frame.body.len();
        self.frames.push_back(frame);
        Ok(())
    }
    fn pop(&mut self) -> Option<Reply> {
        let frame = self.frames.pop_front()?;
        self.bytes -= frame.body.len();
        Some(frame)
    }

    fn remove(&mut self, flag: &CancelFlag) -> Option<Reply> {
        let i = self.frames.iter().position(|frame| {
            frame
                .ticket
                .as_ref()
                .is_some_and(|t| Arc::ptr_eq(&t.flag, flag))
        })?;
        let frame = self.frames.remove(i)?;
        self.bytes -= frame.body.len();
        Some(frame)
    }
}

struct InputLimit(usize);

impl Default for InputLimit {
    fn default() -> Self {
        Self(cad_runtime::runtime_config::RuntimeConfig::from_env().mcp_input_bytes())
    }
}

/// Account for owned data instead of assuming that a small wire value, e.g.
/// a dense array of numbers, occupies the same number of bytes after parsing.
fn heap_bytes(value: &Value) -> usize {
    match value {
        Value::String(s) => s.capacity(),
        Value::Array(a) => a.iter().fold(
            a.capacity().saturating_mul(size_of::<Value>()),
            |bytes, v| bytes.saturating_add(heap_bytes(v)),
        ),
        Value::Object(m) => m.iter().fold(0usize, |bytes, (k, v)| {
            bytes
                .saturating_add(size_of::<(String, Value)>())
                .saturating_add(k.capacity())
                .saturating_add(heap_bytes(v))
        }),
        _ => 0,
    }
}

#[derive(Default)]
struct State {
    active: HashMap<Value, CancelFlag>,
    jobs: VecDeque<Job>,
    job_bytes: usize,
    input_limit: InputLimit,
    replies: Queue,
    control: Queue,
    eof: bool,
    error: Option<String>,
    /// Revision saved by the latest `initialize` request; the default until one arrives.
    protocol: McpProtocol,
    fatal_frame_error: Option<String>,
}

impl State {
    fn stop(&mut self, reason: String) {
        self.error.get_or_insert(reason);
        for (_, flag) in self.active.drain() {
            flag.store(true, Ordering::Release);
        }
        self.jobs.clear();
        self.replies = Queue::default();
        self.control = Queue::default();
    }

    fn finish(&mut self, ticket: &Ticket) {
        if self
            .active
            .get(&ticket.id)
            .is_some_and(|f| Arc::ptr_eq(f, &ticket.flag))
        {
            self.active.remove(&ticket.id);
        }
    }

    // Detach large request/response buffers under the mutex and free them
    // after unlocking. Already-popped frames are checked by the writer.
    fn cancel(&mut self, id: &Value) -> (Option<Job>, Option<Reply>) {
        let Some(flag) = self.active.remove(id) else {
            return (None, None);
        };
        flag.store(true, Ordering::Release);
        if let Some(index) = self
            .jobs
            .iter()
            .position(|j| Arc::ptr_eq(&j.ticket.flag, &flag))
        {
            if let Some(job) = self.jobs.remove(index) {
                self.job_bytes -= job.bytes;
                return (Some(job), None);
            }
        }
        (
            None,
            self.replies
                .remove(&flag)
                .or_else(|| self.control.remove(&flag)),
        )
    }

    fn try_send(
        &mut self,
        id: Value,
        request: Value,
        framing: WireFraming,
        bytes: usize,
    ) -> Option<String> {
        if self.error.is_some() {
            return None;
        }
        if self.active.contains_key(&id) {
            return Some(jsonrpc_error(id, -32600, "Duplicate in-flight request id"));
        }
        if bytes > self.input_limit.0 {
            return Some(
                json!({"jsonrpc":"2.0","id":id,"error":{
                    "code":-32003,"message":"Request exceeds input capacity",
                    "data":{"retryable":false,"executed":false}
                }})
                .to_string(),
            );
        }
        if self.jobs.len() >= MAX_JOBS || bytes > self.input_limit.0 - self.job_bytes {
            return Some(busy(id));
        }
        // Admission and registration form a single transaction under the mutex.
        let flag = Arc::new(AtomicBool::new(false));
        self.job_bytes += bytes;
        self.active.insert(id.clone(), flag.clone());
        self.jobs.push_back(Job {
            ticket: Ticket { id, flag },
            request,
            framing,
            bytes,
            protocol: self.protocol,
        });
        None
    }

    /// Queues a reader-side reply. A single frame over [`MAX_CONTROL_BYTES`] could never be
    /// queued, so it is replaced by a small -32603 error for the same id; only a queue that
    /// is full stops the session.
    fn control(&mut self, mut frame: Reply) {
        if frame.body.len() > MAX_CONTROL_BYTES {
            let id = match &frame.ticket {
                Some(ticket) => ticket.id.clone(),
                None => reply_id(&frame.body),
            };
            frame.body = jsonrpc_error(
                id,
                -32603,
                "Internal error: response exceeds the 4 MiB reply limit",
            );
        }
        if self
            .control
            .push(frame, MAX_CONTROL, MAX_CONTROL_BYTES)
            .is_err()
        {
            self.stop("MCP stdout control queue saturated".into());
        }
    }

    fn reply(
        &mut self,
        ticket: Ticket,
        body: Option<(String, Option<output::Permit>)>,
        framing: WireFraming,
        resource: bool,
    ) {
        if let Some((body, permit)) = body {
            let frame = Reply {
                body,
                _permit: permit,
                framing,
                ticket: Some(ticket.clone()),
            };
            if self.replies.push(frame, MAX_REPLIES, usize::MAX).is_ok() {
                return;
            }
        }
        // A resource read has no effects, so it is safe to retry.
        let body = if resource {
            busy(ticket.id.clone())
        } else {
            output_exceeded(&ticket.id)
        };
        self.control(Reply {
            body,
            _permit: None,
            framing,
            ticket: Some(ticket),
        });
    }
}

/// The `id` of a serialized JSON-RPC response, null when it has none.
fn reply_id(body: &str) -> Value {
    #[derive(serde::Deserialize)]
    struct Id {
        #[serde(default)]
        id: Value,
    }
    serde_json::from_str::<Id>(body).map_or(Value::Null, |reply| reply.id)
}

// Execution may have changed files. Only queue admission errors are safe to retry.
pub(super) fn output_exceeded(id: &Value) -> String {
    json!({"jsonrpc":"2.0","id":id,"error":{
        "code":-32002,"message":"Tool ran but response exceeded output capacity",
        "data":{"retryable":false,"executed":true}
    }})
    .to_string()
}

pub(super) fn busy(id: Value) -> String {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":-32001,"message":"Server busy",
        "data":{"retryable":true}}})
    .to_string()
}

#[derive(Default)]
pub(super) struct Server {
    state: Mutex<State>,
    ready: Condvar,
    output: Arc<output::Budget>,
    pub(super) config: policy::McpServerConfig,
}

impl Server {
    pub(super) fn with_config(config: policy::McpServerConfig) -> Self {
        Self {
            config,
            ..Self::default()
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn stop(&self, reason: String) {
        self.state().stop(reason);
        self.ready.notify_all();
    }

    fn wait<'a>(&self, state: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        self.ready.wait(state).unwrap_or_else(|e| e.into_inner())
    }

    fn route(&self, msg: String, framing: WireFraming, profile: &str) -> Option<String> {
        let cleaned = strip_optional_utf8_bom(msg.trim_start());
        let req: Value = match serde_json::from_str(cleaned) {
            Ok(v) => v,
            Err(e) => {
                return Some(jsonrpc_error(
                    Value::Null,
                    -32700,
                    &format!("Parse error: {e}"),
                ))
            }
        };
        match req.get("method").and_then(Value::as_str) {
            Some("notifications/cancelled") => {
                if let Some(id) = req.pointer("/params/requestId").filter(|id| valid_id(id)) {
                    let discarded = self.state().cancel(id);
                    drop(discarded);
                }
                None
            }
            Some(method @ ("tools/call" | "resources/read")) => {
                let id = req.get("id")?;
                if !valid_id(id) {
                    return Some(jsonrpc_error(
                        Value::Null,
                        -32600,
                        "Invalid Request: invalid id",
                    ));
                }
                if method == "tools/call" {
                    if let Err(message) = check_call(req.get("params")) {
                        return Some(jsonrpc_error(id.clone(), -32602, message));
                    }
                } else {
                    // Only the URI is checked here; the worker checks the target on disk.
                    let uri = match resource_uri(req.get("params")) {
                        Ok(uri) => uri,
                        Err(message) => return Some(jsonrpc_error(id.clone(), -32602, message)),
                    };
                    if resources::parse_uri(uri).is_none() {
                        let not_found = output::resource_not_found(id, &json!(uri));
                        return Some(not_found.to_string());
                    }
                }
                let bytes = heap_bytes(&req)
                    .saturating_add(size_of::<Job>())
                    .saturating_add(heap_bytes(id).saturating_mul(2))
                    .max(msg.len());
                self.state().try_send(id.clone(), req, framing, bytes)
            }
            Some("initialize") => {
                let protocol = McpProtocol::negotiate(
                    req.pointer("/params/protocolVersion")
                        .and_then(Value::as_str),
                );
                // Only a request with a valid id gets the negotiated version back, so
                // notifications and invalid ids leave the session revision unchanged.
                if req.get("id").is_some_and(valid_id) {
                    self.state().protocol = protocol;
                }
                handle_request_with_config(&req, profile, &self.config, protocol)
            }
            _ => {
                let protocol = self.state().protocol;
                handle_request_with_config(&req, profile, &self.config, protocol)
            }
        }
    }

    fn read(&self, reader: &mut impl BufRead, profile: &str) {
        while self.state().error.is_none() {
            let (body, framing, fatal_reason) = match read_next_mcp_message_ex(reader) {
                Ok(None) => break,
                Ok(Some((msg, framing))) => (self.route(msg, framing, profile), framing, None),
                Err(e) => {
                    let fatal = (!e.recoverable).then(|| e.message.clone());
                    (
                        Some(jsonrpc_error(Value::Null, e.code, &e.message)),
                        e.framing,
                        fatal,
                    )
                }
            };
            let mut state = self.state();
            if state.error.is_some() {
                break;
            }
            let fatal = fatal_reason.is_some();
            if let Some(reason) = fatal_reason {
                state.fatal_frame_error.get_or_insert(reason);
                for (_, flag) in state.active.drain() {
                    flag.store(true, Ordering::Release);
                }
                state.jobs.clear();
            }
            if let Some(body) = body {
                state.control(Reply {
                    body,
                    _permit: None,
                    framing,
                    ticket: None,
                });
            }
            self.ready.notify_all();
            if fatal {
                break;
            }
        }
        self.state().eof = true;
        self.ready.notify_all();
    }

    fn work(&self) {
        loop {
            let job = {
                let mut state = self.state();
                while state.jobs.is_empty() && !state.eof && state.error.is_none() {
                    state = self.wait(state);
                }
                let Some(job) = state.jobs.pop_front() else {
                    return;
                };
                job
            };
            let Job {
                ticket,
                request,
                framing,
                bytes,
                protocol,
            } = job;
            let resource = request.get("method").and_then(Value::as_str) == Some("resources/read");
            let body = with_request(Some(ticket.flag.clone()), || {
                debug_assert!(current_request().is_some());
                if request_cancelled() {
                    return None;
                }
                let params = request.get("params");
                if resource {
                    handle_resources_read(&ticket.id, params, &self.output, protocol, &self.config)
                } else {
                    handle_tools_call(&ticket.id, params, &self.output, protocol, &self.config)
                }
            });
            drop(request);
            let mut state = self.state();
            state.job_bytes -= bytes;
            if !ticket.cancelled() && state.error.is_none() {
                state.reply(ticket, body, framing, resource);
            } else {
                state.finish(&ticket);
            }
            self.ready.notify_all();
        }
    }

    fn write(&self, writer: &mut impl Write) {
        loop {
            let frame = {
                let mut state = self.state();
                loop {
                    if state.error.is_some() {
                        return;
                    }
                    if let Some(frame) = state.control.pop().or_else(|| state.replies.pop()) {
                        break frame;
                    }
                    if state.eof && state.active.is_empty() {
                        return;
                    }
                    state = self.wait(state);
                }
            };
            if !frame.ticket.as_ref().is_some_and(Ticket::cancelled) {
                if let Err(e) = write_mcp_response(writer, &frame.body, frame.framing) {
                    self.stop(e);
                    return;
                }
            }
            if let Some(ticket) = frame.ticket {
                self.state().finish(&ticket);
            }
        }
    }
}

pub(super) fn serve<R: BufRead, W: Write + Send>(
    reader: &mut R,
    writer: &mut W,
    profile: &str,
    server: Arc<Server>,
) -> Result<(), String> {
    let mut workers = Vec::new();
    for index in 0..mcp_worker_count() {
        let service = server.clone();
        let inherited = RequestContext::capture();
        let worker = std::thread::Builder::new()
            .name(format!("cadpeek-mcp-{index}"))
            .stack_size(8 * 1024 * 1024)
            .spawn(move || {
                if catch_unwind(AssertUnwindSafe(|| inherited.run(|| service.work()))).is_err() {
                    service.stop("MCP worker panicked".into());
                }
            });
        match worker {
            Ok(worker) => workers.push(worker),
            Err(e) => {
                server.stop(format!("MCP worker initialization failed: {e}"));
                for worker in workers {
                    let _ = worker.join();
                }
                return Err(format!("MCP worker initialization failed: {e}"));
            }
        }
    }
    std::thread::scope(|scope| {
        let service = server.clone();
        let output = scope.spawn(move || {
            if catch_unwind(AssertUnwindSafe(|| service.write(writer))).is_err() {
                service.stop("MCP writer panicked".into());
            }
        });
        server.read(reader, profile);
        let start = Instant::now();
        while !output.is_finished() || workers.iter().any(|w| !w.is_finished()) {
            if server.state().error.is_some() || start.elapsed() >= DRAIN {
                server.stop("MCP shutdown deadline exceeded".into());
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        // Owned workers cannot borrow the caller's transport. A stuck third-party
        // decoder must not hold the CLI open after cancellation.
        let grace = Instant::now();
        while workers.iter().any(|w| !w.is_finished())
            && grace.elapsed() < Duration::from_millis(150)
        {
            std::thread::sleep(Duration::from_millis(2));
        }
        for worker in workers {
            if worker.is_finished() {
                let _ = worker.join();
            }
        }
    });
    let st = server.state();
    let error = st.error.clone().or_else(|| st.fatal_frame_error.clone());
    drop(st);
    error.map_or(Ok(()), Err)
}

#[cfg(unix)]
pub(super) fn stdio_with_config(config: policy::McpServerConfig) -> Result<(), String> {
    let profile = config.profile.clone();
    let server = Arc::new(Server::with_config(config));
    let stopped = || {
        let signal = server.clone();
        move || signal.state().error.is_some()
    };
    let input = InterruptiblePipe::new(io::stdin(), stopped(), None)
        .map_err(|e| format!("MCP stdin setup failed: {e}"))?;
    let mut output = InterruptiblePipe::new(io::stdout(), stopped(), Some(WRITE_TIMEOUT))
        .map_err(|e| format!("MCP stdout setup failed: {e}"))?;
    serve(&mut io::BufReader::new(input), &mut output, &profile, server)
}

#[cfg(not(unix))]
pub(super) fn stdio_with_config(config: policy::McpServerConfig) -> Result<(), String> {
    let profile = config.profile.clone();
    let server = Arc::new(Server::with_config(config));
    let mut reader = io::BufReader::new(io::stdin());
    let mut writer = io::stdout();
    serve(&mut reader, &mut writer, &profile, server)
}

pub(super) fn stdio(profile: &str) -> Result<(), String> {
    stdio_with_config(policy::McpServerConfig::with_profile(profile))
}

#[cfg(test)]
mod tests {
    use super::*;
    use WireFraming::{ContentLength, Newline};

    #[test]
    fn rayon_context_masks_outer_scope_and_restores_on_panic() {
        let empty = RequestContext::capture();
        let _xrefs = crate::fidelity_ext::enter_allow_external_xrefs(true);
        let flag = Arc::new(AtomicBool::new(false));
        let active = with_request(Some(flag.clone()), RequestContext::capture);
        flag.store(true, Ordering::Release);
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .unwrap();
        pool.install(|| {
            active.run(|| {
                assert!(request_cancelled());
                assert!(crate::fidelity_ext::allow_external_xrefs_enabled());
                let panic = catch_unwind(AssertUnwindSafe(|| {
                    empty.run(|| {
                        assert!(!request_cancelled());
                        assert!(!crate::fidelity_ext::allow_external_xrefs_enabled());
                        panic!("unwind nested task");
                    })
                }))
                .unwrap_err();
                assert_eq!(panic.downcast_ref::<&str>(), Some(&"unwind nested task"));
                assert!(request_cancelled());
                assert!(crate::fidelity_ext::allow_external_xrefs_enabled());
            });
            assert!(current_request().is_none());
            assert!(!crate::fidelity_ext::allow_external_xrefs_enabled());
        });
    }

    #[test]
    fn admission_cancellation_and_generation_are_atomic() {
        let mut state = State::default();
        let id = json!(7);
        assert!(state
            .try_send(id.clone(), Value::Null, Newline, state.input_limit.0)
            .is_none());
        let stale = state.jobs.front().unwrap().ticket.clone();
        let duplicate: Value =
            serde_json::from_str(&state.try_send(id.clone(), Value::Null, Newline, 1).unwrap())
                .unwrap();
        assert_eq!(duplicate["error"]["code"], -32600);
        let busy: Value =
            serde_json::from_str(&state.try_send(json!("7"), Value::Null, Newline, 1).unwrap())
                .unwrap();
        assert_eq!(busy["error"]["code"], -32001);
        assert_eq!(busy["error"]["data"]["retryable"], true);
        assert_eq!(state.active.len(), 1);
        drop(state.cancel(&id));
        assert!(stale.cancelled());
        assert_eq!(state.job_bytes, 0);
        assert!(state
            .try_send(id.clone(), Value::Null, Newline, 1)
            .is_none());
        state.finish(&stale);
        assert!(state.active.contains_key(&id));
        assert!(!state.jobs.front().unwrap().ticket.cancelled());
    }

    #[test]
    fn admission_snapshots_protocol_into_job() {
        let mut state = State::default();
        state.protocol = McpProtocol::V2025_06_18;
        assert!(state.try_send(json!(1), Value::Null, Newline, 1).is_none());
        state.protocol = McpProtocol::V2024_11_05;
        assert_eq!(state.jobs[0].protocol, McpProtocol::V2025_06_18);
        assert!(state.try_send(json!(2), Value::Null, Newline, 1).is_none());
        assert_eq!(state.jobs[1].protocol, McpProtocol::V2024_11_05);
    }

    #[test]
    fn cancellation_reclaims_queued_frame_before_writer_resumes() {
        let budget = Arc::new(output::Budget::new(1024));
        let mut state = State::default();
        let id = json!(42);
        let flag = Arc::new(AtomicBool::new(false));
        state.active.insert(id.clone(), flag.clone());
        let ticket = Ticket {
            id: id.clone(),
            flag,
        };
        let call = output::Call {
            tool: "cad_query",
            ..output::Call::default()
        };
        let encode = || output::encode(&budget, &id, &call, Ok((json!({"text":"hello"}), None)));
        let (body, permit) = encode().unwrap();
        state.reply(ticket, Some((body, Some(permit))), Newline, false);
        assert!(encode().is_none());
        drop(state.cancel(&id));
        assert_eq!(state.replies.bytes, 0);
        assert!(state.replies.frames.is_empty());
        assert!(encode().is_some());
    }

    #[test]
    fn full_job_queue_still_accepts_ping_and_cancel() {
        let service = Server::default();
        for i in 0..=MAX_JOBS {
            let msg =
                json!({"jsonrpc":"2.0","method":"tools/call","params":{"name":"cad_query"},"id":i});
            let response = service.route(msg.to_string(), Newline, "core");
            assert_eq!(response.is_some(), i == MAX_JOBS);
        }
        let ping = service
            .route(
                r#"{"jsonrpc":"2.0","method":"ping","id":99}"#.into(),
                ContentLength,
                "core",
            )
            .unwrap();
        assert_eq!(serde_json::from_str::<Value>(&ping).unwrap()["id"], 99);
        service.route(
            r#"{"method":"notifications/cancelled","params":{"requestId":3}}"#.into(),
            Newline,
            "core",
        );
        assert_eq!(service.state().jobs.len(), MAX_JOBS - 1);
    }

    #[test]
    fn writer_drops_cancelled_frames_and_preserves_framing() {
        let service = Server::default();
        let mut state = service.state();
        let stale = Ticket {
            id: json!(1),
            flag: Arc::new(AtomicBool::new(true)),
        };
        state.eof = true;
        let reply = Reply {
            body: "stale".into(),
            _permit: None,
            framing: Newline,
            ticket: Some(stale),
        };
        assert!(state.replies.push(reply, 1, 5).is_ok());
        state.control(Reply {
            body: "{}".into(),
            _permit: None,
            framing: ContentLength,
            ticket: None,
        });
        drop(state);
        let mut out = vec![];
        service.write(&mut out);
        assert_eq!(out, b"Content-Length: 2\r\n\r\n{}");
        assert_eq!(service.state().replies.bytes, 0);
    }

    #[test]
    fn invalid_call_never_reaches_worker_and_only_tested_versions_negotiate() {
        let service = Server::default();
        for (id, args, code) in [
            (Value::Null, json!({}), -32600),
            (json!(1), json!([]), -32602),
        ] {
            let msg = json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"cad_query","arguments":args}});
            let result = service.route(msg.to_string(), Newline, "core").unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&result).unwrap()["error"]["code"],
                code
            );
        }
        assert!(service.state().active.is_empty());
        for (request, expected, protocol) in [
            ("2025-11-25", "2025-11-25", McpProtocol::V2025_11_25),
            ("2026-99-99", MCP_PROTOCOL_VERSION, McpProtocol::V2024_11_05),
            ("2026-06-30", "2025-11-25", McpProtocol::V2025_11_25),
        ] {
            let msg = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":request}});
            let result = service.route(msg.to_string(), Newline, "core").unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(&result).unwrap()["result"]["protocolVersion"],
                expected
            );
            assert_eq!(service.state().protocol, protocol, "{request}");
        }
    }

    #[test]
    fn initialize_notification_keeps_protocol() {
        let service = Server::default();
        let notification = json!({"jsonrpc":"2.0","method":"initialize","params":{"protocolVersion":"2025-06-18"}});
        assert!(service
            .route(notification.to_string(), Newline, "core")
            .is_none());
        assert_eq!(service.state().protocol, McpProtocol::default());

        let invalid = json!({"jsonrpc":"2.0","id":null,"method":"initialize","params":{"protocolVersion":"2025-06-18"}});
        let result = service.route(invalid.to_string(), Newline, "core").unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&result).unwrap()["error"]["code"],
            -32600
        );
        assert_eq!(service.state().protocol, McpProtocol::default());
    }

    #[test]
    fn tools_list_reads_negotiated_protocol() {
        let service = Server::default();
        let tools_list = || {
            service
                .route(
                    r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#.into(),
                    Newline,
                    "core",
                )
                .unwrap()
        };
        assert!(!tools_list().contains("\"outputSchema\""));

        let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}});
        service.route(init.to_string(), Newline, "core").unwrap();
        assert_eq!(service.state().protocol, McpProtocol::V2025_06_18);
        // CADPEEK_MCP_STRUCTURED is only read here; its effect is covered by subprocess tests.
        assert_eq!(
            tools_list().contains("\"outputSchema\""),
            structured_output_enabled()
        );
    }

    #[test]
    fn saturated_reply_queue_does_not_recommend_replaying_effects() {
        let mut state = State::default();
        let ticket = Ticket {
            id: json!(42),
            flag: Arc::new(AtomicBool::new(false)),
        };
        state.reply(ticket, None, ContentLength, false);
        let frame = state.control.pop().unwrap();
        let result: Value = serde_json::from_str(&frame.body).unwrap();
        assert_eq!(result["id"], 42);
        assert_eq!(result["error"]["code"], -32002);
        assert_eq!(
            result["error"]["data"],
            json!({"executed":true,"retryable":false})
        );
        assert_eq!(frame.framing, ContentLength);
    }

    #[test]
    fn saturated_reply_queue_answers_resource_read_busy() {
        let mut state = State::default();
        let ticket = Ticket {
            id: json!(42),
            flag: Arc::new(AtomicBool::new(false)),
        };
        state.reply(ticket, None, ContentLength, true);
        let frame = state.control.pop().unwrap();
        let result: Value = serde_json::from_str(&frame.body).unwrap();
        assert_eq!(result["id"], 42);
        assert_eq!(result["error"]["code"], -32001);
        assert_eq!(result["error"]["data"], json!({"retryable":true}));
        assert_eq!(frame.framing, ContentLength);
    }

    #[test]
    fn resources_read_is_admitted_like_tools_call() {
        let service = Server::default();
        let read = |id: Value, uri: Value| {
            let msg = json!({"jsonrpc":"2.0","id":id,"method":"resources/read","params":{"uri":uri}});
            service.route(msg.to_string(), Newline, "core")
        };
        assert!(read(json!(1), json!("maiyulao-cad://measure//tmp/a.dwg")).is_none());
        assert_eq!(service.state().jobs.len(), 1);
        assert!(service.state().active.contains_key(&json!(1)));
        let duplicate: Value =
            serde_json::from_str(&read(json!(1), json!("maiyulao-cad://measure//tmp/a.dwg")).unwrap())
                .unwrap();
        assert_eq!(duplicate["error"]["code"], -32600);

        // An unknown or malformed URI is answered by the reader and never queued.
        for (id, uri) in [
            (2, json!("maiyulao-cad://measure/a.dwg")),
            (3, json!("maiyulao-cad://render//tmp/a.dwg")),
        ] {
            let frame: Value = serde_json::from_str(&read(json!(id), uri.clone()).unwrap()).unwrap();
            assert_eq!(
                frame,
                json!({"jsonrpc":"2.0","id":id,"error":{
                    "code":-32002,"message":"Resource not found","data":{"uri":uri}
                }})
            );
        }
        // So are invalid params: a URI that is missing, null or not a string.
        let invalid_params = |id: u64, message: &str| {
            json!({"jsonrpc":"2.0","id":id,"error":{"code":-32602,"message":message}})
        };
        let frame: Value = serde_json::from_str(&read(json!(4), json!(5)).unwrap()).unwrap();
        assert_eq!(frame, invalid_params(4, "Invalid params: resource 'uri' must be a string"));
        let frame: Value = serde_json::from_str(&read(json!(5), Value::Null).unwrap()).unwrap();
        assert_eq!(frame, invalid_params(5, "Invalid params: missing resource 'uri'"));
        let msg = json!({"jsonrpc":"2.0","id":6,"method":"resources/read","params":{}});
        let frame: Value =
            serde_json::from_str(&service.route(msg.to_string(), Newline, "core").unwrap()).unwrap();
        assert_eq!(frame, invalid_params(6, "Invalid params: missing resource 'uri'"));
        let invalid: Value =
            serde_json::from_str(&read(Value::Null, json!("maiyulao-cad://measure//tmp/a.dwg")).unwrap())
                .unwrap();
        assert_eq!(invalid["error"]["code"], -32600);
        assert_eq!(service.state().jobs.len(), 1);
        assert_eq!(service.state().active.len(), 1);
    }

    #[test]
    fn oversized_control_frame_is_answered_without_stopping() {
        // One reader-side reply over the 4 MiB limit used to stop the session: every
        // in-flight request was cancelled and later requests got no answer.
        let service = Server::default();
        let mut state = service.state();
        state.try_send(json!(1), Value::Null, Newline, 1);
        let flag = state.active[&json!(1)].clone();
        let text = "x".repeat(MAX_CONTROL_BYTES);
        let body = json!({"jsonrpc": "2.0", "id": 7, "result": {"text": text}}).to_string();
        state.control(Reply {
            body,
            _permit: None,
            framing: Newline,
            ticket: None,
        });
        assert!(state.error.is_none());
        assert!(!flag.load(Ordering::Acquire));
        let reply: Value = serde_json::from_str(&state.control.frames[0].body).unwrap();
        assert_eq!(reply["id"], json!(7));
        assert_eq!(reply["error"]["code"], json!(-32603));
    }

    #[test]
    fn writer_failure_cancels_pending_requests() {
        struct Broken;
        impl Write for Broken {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let service = Server::default();
        let mut state = service.state();
        state.try_send(json!(1), Value::Null, Newline, 1);
        let flag = state.active[&json!(1)].clone();
        state.control(Reply {
            body: "{}".into(),
            _permit: None,
            framing: Newline,
            ticket: None,
        });
        drop(state);
        service.write(&mut Broken);
        assert!(service.state().error.is_some());
        assert!(flag.load(Ordering::Acquire));
        assert!(service.state().jobs.is_empty());
    }
}

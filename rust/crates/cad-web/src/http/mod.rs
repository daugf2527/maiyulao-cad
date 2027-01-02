//! Bounded-thread-pool synchronous HTTP/1.1 server on `std::net::TcpListener`,
//! with Slowloris timeouts, streaming 300 MiB uploads, and TCP-disconnect `CancelFlag`.

pub mod codec;
pub mod response;

#[cfg(test)]
mod tests;

use self::codec::{
    read_bounded_body, read_request_head, write_http_response, ChunkedReader, HttpReadError,
    HttpResponse, ParsedHead, PrefixReader, HEADER_READ_TIMEOUT,
};
use crate::backend::WebError;
use crate::guard::CallerMeta;
use crate::jobs::CancelToken;
use crate::routes::{self, is_api_path, parse_query_pairs, AppState};
use crate::store::check_file_name;
use crate::WebServerConfig;
use cad_runtime::error_classify::CadError;
use std::collections::VecDeque;
use std::io::{ErrorKind, Read};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

const UPLOAD_READ_TIMEOUT: Duration = Duration::from_secs(60);
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);
const PEEK_INTERVAL: Duration = Duration::from_millis(20);

/// Cloneable trigger to stop the HTTP listener from signal handlers or external coordinators.
#[derive(Clone)]
pub struct ShutdownTrigger {
    flag: Arc<AtomicBool>,
    addr: SocketAddr,
}

impl ShutdownTrigger {
    pub fn trigger(&self) {
        if !self.flag.swap(true, Ordering::AcqRel) {
            if let Ok(stream) = TcpStream::connect_timeout(&self.addr, Duration::from_millis(200)) {
                drop(stream.shutdown(Shutdown::Both));
            }
        }
    }

    pub fn is_triggered(&self) -> bool {
        self.flag.load(Ordering::Acquire)
    }
}

struct QueueState {
    queue: VecDeque<TcpStream>,
    closed: bool,
}

struct BoundedPool {
    max_queued: usize,
    state: Mutex<QueueState>,
    cv: Condvar,
}

impl BoundedPool {
    fn new(max_queued: usize) -> Self {
        Self {
            max_queued,
            state: Mutex::new(QueueState {
                queue: VecDeque::new(),
                closed: false,
            }),
            cv: Condvar::new(),
        }
    }

    fn try_push(&self, stream: TcpStream) -> Result<(), TcpStream> {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if guard.closed || guard.queue.len() >= self.max_queued {
            return Err(stream);
        }
        guard.queue.push_back(stream);
        self.cv.notify_one();
        Ok(())
    }

    fn pop(&self) -> Option<TcpStream> {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(stream) = guard.queue.pop_front() {
                return Some(stream);
            }
            if guard.closed {
                return None;
            }
            guard = self.cv.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn close(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.closed = true;
        self.cv.notify_all();
    }
}

pub struct ServerRuntime {
    pub bound_addr: SocketAddr,
    pub shutdown: ShutdownTrigger,
    pub app: Arc<AppState>,
    pool: Arc<BoundedPool>,
    acceptor: Option<JoinHandle<()>>,
    workers: Vec<JoinHandle<()>>,
}

impl ServerRuntime {
    pub fn join_and_cleanup(&mut self) {
        if let Some(h) = self.acceptor.take() {
            drop(h.join());
        }
        self.pool.close();
        for h in self.workers.drain(..) {
            drop(h.join());
        }
        self.app.store.clean_up();
        self.app.backend.on_clear_docs();
    }

    pub fn shutdown_and_join(&mut self) {
        self.shutdown.trigger();
        self.join_and_cleanup();
    }
}

struct ServerConfigLimits {
    max_upload_bytes: u64,
    max_json_body_bytes: usize,
}

struct ConnCtx<'a> {
    stream: &'a mut TcpStream,
    carry: &'a mut Vec<u8>,
    peer_addr: SocketAddr,
    app: &'a AppState,
    limits: &'a ServerConfigLimits,
}

/// Bind and launch the synchronous worker-pool HTTP server.
pub fn spawn_http_server(
    listener: TcpListener,
    config: &WebServerConfig,
    app: Arc<AppState>,
) -> Result<ServerRuntime, CadError> {
    let bound_addr = listener
        .local_addr()
        .map_err(|err| CadError::runtime(format!("ServerError: failed reading bound addr: {err}")))?;
    let worker_count = config.worker_threads.clamp(1, 64);
    let pool = Arc::new(BoundedPool::new(worker_count.saturating_mul(8).max(32)));
    let shutdown_flag = Arc::new(AtomicBool::new(false));
    let shutdown = ShutdownTrigger {
        flag: Arc::clone(&shutdown_flag),
        addr: bound_addr,
    };
    let limits = Arc::new(ServerConfigLimits {
        max_upload_bytes: config.max_upload_bytes,
        max_json_body_bytes: config.max_json_body_bytes,
    });

    let mut workers = Vec::with_capacity(worker_count);
    for idx in 0..worker_count {
        let pool_ref = Arc::clone(&pool);
        let app_ref = Arc::clone(&app);
        let flag_ref = Arc::clone(&shutdown_flag);
        let limits_ref = Arc::clone(&limits);
        let handle = thread::Builder::new()
            .name(format!("cad-web-worker-{idx}"))
            .spawn(move || {
                while let Some(stream) = pool_ref.pop() {
                    serve_connection(stream, &app_ref, &flag_ref, &limits_ref);
                }
            })
            .map_err(|err| CadError::runtime(format!("ServerError: failed spawning worker: {err}")))?;
        workers.push(handle);
    }

    let pool_acc = Arc::clone(&pool);
    let flag_acc = Arc::clone(&shutdown_flag);
    let acceptor = thread::Builder::new()
        .name("cad-web-accept".to_string())
        .spawn(move || accept_loop(listener, pool_acc, flag_acc))
        .map_err(|err| CadError::runtime(format!("ServerError: failed spawning acceptor: {err}")))?;

    Ok(ServerRuntime {
        bound_addr,
        shutdown,
        app,
        pool,
        acceptor: Some(acceptor),
        workers,
    })
}

fn accept_loop(listener: TcpListener, pool: Arc<BoundedPool>, shutdown_flag: Arc<AtomicBool>) {
    loop {
        if shutdown_flag.load(Ordering::Acquire) {
            break;
        }
        match listener.accept() {
            Ok((stream, _)) => {
                if shutdown_flag.load(Ordering::Acquire) {
                    drop(stream.shutdown(Shutdown::Both));
                    break;
                }
                if let Err(mut rejected) = pool.try_push(stream) {
                    let err = WebError::service_unavailable(
                        "SERVER_BUSY",
                        "The local server is busy. Please retry.",
                    );
                    let resp = HttpResponse::error(&err, true);
                    drop(write_http_response(&mut rejected, &resp));
                    drop(rejected.shutdown(Shutdown::Both));
                }
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    pool.close();
}

fn serve_connection(
    mut stream: TcpStream,
    app: &AppState,
    shutdown_flag: &AtomicBool,
    limits: &ServerConfigLimits,
) {
    if let Err(_e) = stream.set_read_timeout(Some(HEADER_READ_TIMEOUT)) {}
    if let Err(_e) = stream.set_write_timeout(Some(WRITE_TIMEOUT)) {}
    if let Err(_e) = stream.set_nodelay(true) {}

    let Ok(peer_addr) = stream.peer_addr() else {
        return;
    };
    let mut carry = Vec::new();
    loop {
        if shutdown_flag.load(Ordering::Acquire) {
            break;
        }
        let head = match read_request_head(&mut stream, &mut carry) {
            Ok(Some(head)) => head,
            Ok(None) => break,
            Err(read_err) => {
                let err = map_read_error(read_err);
                drop(write_http_response(&mut stream, &HttpResponse::error(&err, true)));
                break;
            }
        };

        let mut ctx = ConnCtx {
            stream: &mut stream,
            carry: &mut carry,
            peer_addr,
            app,
            limits,
        };
        // `process_single_request` begins the request span only after authorization passes,
        // and returns it so the span stays open through `write_http_response` to capture
        // disconnects and write failures as failed server outcomes.
        let (resp, trace) = process_single_request(&mut ctx, &head);
        let close = resp.close_connection || head.wants_close() || shutdown_flag.load(Ordering::Acquire);
        let final_resp = HttpResponse {
            close_connection: close,
            ..resp
        };
        if write_http_response(ctx.stream, &final_resp).is_err() {
            if trace.is_some() {
                cad_runtime::cad_trace::mark_outcome(false, "HTTP_WRITE_ERROR");
            }
            let fallback = WebError::internal("Failed writing response headers.");
            drop(write_http_response(ctx.stream, &HttpResponse::error(&fallback, true)));
            drop(trace);
            break;
        }
        drop(trace);
        if close {
            break;
        }
        if let Err(_e) = ctx.stream.set_read_timeout(Some(HEADER_READ_TIMEOUT)) {}
    }
    drop(stream.shutdown(Shutdown::Both));
}

fn process_single_request(
    ctx: &mut ConnCtx<'_>,
    head: &ParsedHead,
) -> (HttpResponse, Option<cad_runtime::cad_trace::IdentityTrace>) {
    let (path, _) = head.path_and_query();
    let is_api = is_api_path(path);
    let caller = CallerMeta {
        peer_ip: ctx.peer_addr.ip(),
        host: head.header("host"),
        origin: head.header("origin"),
        sec_fetch_site: head.header("sec-fetch-site"),
        authorization: head.header("authorization"),
        client_header: head.header("x-maiyulao-client"),
    };
    let guard_ok = if is_api {
        ctx.app.guard.is_api_allowed(caller)
    } else {
        ctx.app.guard.is_asset_allowed(caller)
    };
    if !guard_ok {
        return (
            HttpResponse::error(
                &WebError::forbidden("Only the local page can use this server."),
                true,
            ),
            None,
        );
    }

    let trace = if is_api && cad_runtime::cad_trace::is_enabled() {
        cad_runtime::cad_trace::IdentityTrace::begin("web", routes::trace_verb(path))
    } else {
        None
    };
    let response = dispatch_authorized(ctx, head, is_api);
    if trace.is_some() && response.status >= 400 {
        // Legacy `ok: true` is kept for 2xx/3xx wire compatibility. For failures, 5xx (and
        // response write errors in `serve_connection`) record `ok=false`, while authorized 4xx
        // records `ok=null` (OTel server span `Unset`) with the stable error code.
        let code = response_error_code(&response);
        let code = code.as_deref().unwrap_or("HTTP_ERROR");
        if response.status >= 500 {
            cad_runtime::cad_trace::mark_outcome(false, code);
        } else {
            cad_runtime::cad_trace::mark_outcome_unset(code);
        }
    }
    (response, trace)
}

/// Stable `code` of a JSON error body, such as `NOT_FOUND` or `SERVER_ERROR`. Anything else
/// (no JSON, no code, or free text that could carry request data) yields `None`.
fn response_error_code(response: &HttpResponse) -> Option<String> {
    let body: serde_json::Value = serde_json::from_slice(&response.body).ok()?;
    let code = body.get("code").or_else(|| body.get("error_code"))?.as_str()?;
    let stable = !code.is_empty()
        && code.len() <= 64
        && code.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
    stable.then(|| code.to_owned())
}

fn dispatch_authorized(ctx: &mut ConnCtx<'_>, head: &ParsedHead, is_api: bool) -> HttpResponse {
    let (path, raw_query) = head.path_and_query();
    if is_api && head.method.eq_ignore_ascii_case("POST") && path == "/api/docs" {
        return handle_streaming_upload(ctx, head, raw_query);
    }

    let body = match read_request_body(
        ctx.stream,
        ctx.carry,
        head,
        ctx.limits.max_json_body_bytes,
    ) {
        Ok(b) => b,
        Err(err) => return HttpResponse::error(&err, true),
    };

    let cancel = CancelToken::new();
    let watcher = if is_api {
        DisconnectWatcher::start(ctx.stream, &cancel)
    } else {
        None
    };
    let resp = routes::dispatch(ctx.app, head, &body, &cancel);
    drop(watcher);
    resp
}

fn handle_streaming_upload(
    ctx: &mut ConnCtx<'_>,
    head: &ParsedHead,
    raw_query: &str,
) -> HttpResponse {
    let pairs = match parse_query_pairs(raw_query) {
        Ok(p) => p,
        Err(err) => return HttpResponse::error(&err, true),
    };
    let name = pairs
        .iter()
        .find(|(k, _)| k == "name")
        .map(|(_, v)| v.as_str())
        .unwrap_or("");
    if let Err(err) = check_file_name(name) {
        return HttpResponse::error(&err, true);
    }
    let chunked = match head.is_chunked() {
        Ok(c) => c,
        Err(err) => return HttpResponse::error(&err, true),
    };
    let content_len = match head.content_length() {
        Ok(l) => l,
        Err(err) => return HttpResponse::error(&err, true),
    };
    let max_bytes = ctx.limits.max_upload_bytes;
    let planned = content_len.unwrap_or(max_bytes);
    if planned > max_bytes {
        return HttpResponse::error(
            &WebError::unprocessable("FILE_TOO_BIG", "This file is larger than 300 MB."),
            true,
        );
    }
    if let Err(_e) = ctx.stream.set_read_timeout(Some(UPLOAD_READ_TIMEOUT)) {}

    let doc_res = if chunked {
        let mut reader = ChunkedReader::new(PrefixReader::new(ctx.carry, ctx.stream));
        let res = ctx.app.store.add_upload_streaming(name, planned, max_bytes, &mut reader);
        if res.is_ok() {
            reader.into_carry();
        }
        res
    } else if let Some(len) = content_len {
        let prefix = PrefixReader::new(ctx.carry, ctx.stream);
        let mut limited = prefix.take(len);
        let res = ctx.app.store.add_upload_streaming(name, len, max_bytes, &mut limited);
        match res {
            Ok(doc) if doc.bytes < len => {
                ctx.app.store.remove_doc(&doc.id);
                ctx.app.backend.on_doc_removed(&doc.file);
                Err(WebError::bad_request("BAD_REQUEST", "Incomplete upload body."))
            }
            other => other,
        }
    } else {
        ctx.app
            .store
            .add_upload_streaming(name, 0, max_bytes, std::io::empty())
    };

    match doc_res {
        Ok(doc) => match serde_json::to_value(doc.summary()) {
            Ok(val) => HttpResponse::json(200, &val).unwrap_or_else(|e| HttpResponse::error(&e, true)),
            Err(err) => HttpResponse::error(&WebError::internal(err.to_string()), true),
        },
        Err(err) => HttpResponse::error(&err, true),
    }
}

fn read_request_body(
    stream: &mut TcpStream,
    carry: &mut Vec<u8>,
    head: &ParsedHead,
    max_json_bytes: usize,
) -> Result<Vec<u8>, WebError> {
    let chunked = head.is_chunked()?;
    let content_len = head.content_length()?;
    if chunked {
        let mut reader = ChunkedReader::new(PrefixReader::new(carry, stream));
        let bytes = read_bounded_body(&mut reader, None, max_json_bytes)?;
        reader.into_carry();
        return Ok(bytes);
    }
    let Some(len) = content_len else {
        return Ok(Vec::new());
    };
    if len > max_json_bytes as u64 {
        return Err(WebError::unprocessable(
            "REQUEST_TOO_BIG",
            "That is too much for one request.",
        ));
    }
    let mut reader = PrefixReader::new(carry, stream).take(len);
    read_bounded_body(&mut reader, Some(len), max_json_bytes)
}

fn map_read_error(err: HttpReadError) -> WebError {
    match err {
        HttpReadError::Timeout => WebError {
            status: 408,
            code: "TIMEOUT".to_string(),
            message: "Timed out waiting for HTTP request headers.".to_string(),
            hint: None,
        },
        HttpReadError::HeaderTooLarge => WebError {
            status: 431,
            code: "BAD_REQUEST".to_string(),
            message: "HTTP headers exceed size limit.".to_string(),
            hint: None,
        },
        HttpReadError::Malformed | HttpReadError::Io(_) => {
            WebError::bad_request("BAD_REQUEST", "Malformed HTTP request.")
        }
    }
}

struct DisconnectWatcher {
    done: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl DisconnectWatcher {
    fn start(stream: &TcpStream, cancel: &CancelToken) -> Option<Self> {
        let clone = stream.try_clone().ok()?;
        if clone.set_read_timeout(Some(PEEK_INTERVAL)).is_err() {
            return None;
        }
        let done = Arc::new(AtomicBool::new(false));
        let done_ref = Arc::clone(&done);
        let cancel_ref = cancel.clone();
        let handle = thread::Builder::new()
            .name("cad-web-disconnect".to_string())
            .spawn(move || {
                let mut byte = [0u8; 1];
                while !done_ref.load(Ordering::Acquire) {
                    match clone.peek(&mut byte) {
                        Ok(0) => {
                            cancel_ref.cancel();
                            break;
                        }
                        Ok(_) => thread::sleep(PEEK_INTERVAL),
                        Err(err)
                            if matches!(
                                err.kind(),
                                ErrorKind::TimedOut | ErrorKind::WouldBlock | ErrorKind::Interrupted
                            ) => {}
                        Err(_) => {
                            cancel_ref.cancel();
                            break;
                        }
                    }
                }
            })
            .ok()?;
        Some(Self {
            done,
            handle: Some(handle),
        })
    }
}

impl Drop for DisconnectWatcher {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Release);
        if let Some(h) = self.handle.take() {
            drop(h.join());
        }
    }
}

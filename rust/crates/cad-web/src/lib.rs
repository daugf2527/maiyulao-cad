//! `cad-web` (Layer 5): Pure-Rust local HTTP/1.1 server, security guard, asset bundle,
//! disk-budgeted document store, job deduplication, and CAD web API router.

pub mod assets;
pub mod backend;
pub mod edit_ops;
pub mod frame;
pub mod guard;
pub mod http;
pub mod jobs;
pub mod routes;
pub mod store;

pub use backend::{
    map_cad_error, WebBinaryFile, WebCadBackend, WebDrawingSvg, WebError, WebExportKind,
    WebExportRequest, WebNoteText, WebPickQuery,
};
pub use edit_ops::{is_handle, is_name, EditOutcome};
pub use frame::picture_box;
pub use guard::{constant_time_eq, generate_session_token, SessionGuard};
pub use http::codec::{HttpBody, SharedBytes};
pub use http::ShutdownTrigger;
pub use store::{DocStore, DocSummary, FORGOTTEN_DURATION, MAX_STORED_BYTES};

use crate::http::{spawn_http_server, ServerRuntime};
use crate::routes::AppState;
use cad_runtime::error_classify::CadError;
use cad_runtime::runtime_config::RuntimeConfig;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

pub const DEFAULT_MAX_UPLOAD_BYTES: u64 = 300 * 1024 * 1024;
pub const DEFAULT_MAX_JSON_BODY_BYTES: usize = 8 * 1024 * 1024;
pub const DEFAULT_WORKER_THREADS: usize = 12;

/// Strongly-typed configuration for [`start_server`] (zero `std::env::var` reads).
#[derive(Debug, Clone)]
pub struct WebServerConfig {
    pub bind_addr: SocketAddr,
    pub ui_dir: Option<PathBuf>,
    pub samples_dir: Option<PathBuf>,
    pub preloaded_file: Option<PathBuf>,
    pub work_root: Option<PathBuf>,
    pub dev_proxy: bool,
    pub dev_allowed_origins: Vec<String>,
    pub worker_threads: usize,
    pub max_stored_bytes: u64,
    pub max_upload_bytes: u64,
    pub max_json_body_bytes: usize,
    pub forgotten_after: Duration,
}

impl Default for WebServerConfig {
    fn default() -> Self {
        Self {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            ui_dir: None,
            samples_dir: None,
            preloaded_file: None,
            work_root: None,
            dev_proxy: false,
            dev_allowed_origins: vec![
                "http://localhost:5173".to_string(),
                "http://127.0.0.1:5173".to_string(),
            ],
            worker_threads: DEFAULT_WORKER_THREADS,
            max_stored_bytes: MAX_STORED_BYTES,
            max_upload_bytes: DEFAULT_MAX_UPLOAD_BYTES,
            max_json_body_bytes: DEFAULT_MAX_JSON_BODY_BYTES,
            forgotten_after: FORGOTTEN_DURATION,
        }
    }
}

impl WebServerConfig {
    /// Construct a loopback server config from an explicit bind address and [`RuntimeConfig`].
    pub fn from_runtime_config(bind_addr: SocketAddr, runtime: &RuntimeConfig) -> Self {
        let mut cfg = Self {
            bind_addr,
            ui_dir: runtime.web_ui_dir.as_deref().map(PathBuf::from),
            samples_dir: runtime.web_samples_dir.as_deref().map(PathBuf::from),
            work_root: runtime.web_work_dir.as_deref().map(PathBuf::from),
            dev_proxy: runtime.web_dev_proxy,
            ..Self::default()
        };
        if runtime.web_max_stored_mb > 0 {
            cfg.max_stored_bytes = u64::try_from(runtime.web_max_stored_mb)
                .unwrap_or(u64::MAX)
                .saturating_mul(1024 * 1024);
        }
        cfg
    }
}

/// Running `cad-web` HTTP server handle with lifecycle & cleanup controls.
pub struct WebServerHandle {
    bound_addr: SocketAddr,
    token: String,
    preloaded_doc: Option<DocSummary>,
    runtime: Option<ServerRuntime>,
}

impl WebServerHandle {
    pub fn bound_addr(&self) -> SocketAddr {
        self.bound_addr
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    pub fn url(&self) -> String {
        match self.bound_addr.ip() {
            IpAddr::V6(_) => format!("http://[::1]:{}", self.bound_addr.port()),
            IpAddr::V4(_) => format!("http://127.0.0.1:{}", self.bound_addr.port()),
        }
    }

    pub fn launch_url(&self) -> String {
        format!("{}/#token={}", self.url(), self.token)
    }

    pub fn preloaded_doc(&self) -> Option<&DocSummary> {
        self.preloaded_doc.as_ref()
    }

    pub fn shutdown_trigger(&self) -> Option<ShutdownTrigger> {
        self.runtime.as_ref().map(|r| r.shutdown.clone())
    }

    pub fn shutdown(&mut self) {
        if let Some(mut rt) = self.runtime.take() {
            rt.shutdown_and_join();
        }
    }

    /// Block until an external [`ShutdownTrigger`] (or listener close) stops the server,
    /// then join all worker threads and remove the temporary work directory.
    pub fn wait(mut self) {
        if let Some(mut rt) = self.runtime.take() {
            rt.join_and_cleanup();
        }
    }
}

impl Drop for WebServerHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Start the embedded local web server bound to a loopback address (`127.0.0.1` or `::1`).
pub fn start_server(
    config: WebServerConfig,
    backend: Arc<dyn WebCadBackend>,
) -> Result<WebServerHandle, CadError> {
    if !guard::is_loopback_ip(config.bind_addr.ip()) {
        return Err(CadError::invalid_args(
            "web server bind address must be loopback (127.0.0.1 or ::1)",
        ));
    }
    let listener = TcpListener::bind(config.bind_addr)
        .map_err(|err| CadError::io(format!("Failed binding web server on {}: {err}", config.bind_addr), &err))?;
    let bound_addr = listener
        .local_addr()
        .map_err(|err| CadError::runtime(format!("ServerError: failed reading bound port: {err}")))?;

    let guard = Arc::new(SessionGuard::new(
        bound_addr,
        config.dev_proxy,
        config.dev_allowed_origins.clone(),
    )?);
    let token = guard.token().to_string();
    let work_root = config
        .work_root
        .clone()
        .unwrap_or_else(store::work_dir::default_work_root);
    let store = Arc::new(DocStore::new(
        work_root,
        config.samples_dir.clone(),
        config.max_stored_bytes,
        config.forgotten_after,
    ));

    let preloaded_doc = match &config.preloaded_file {
        Some(path) => match store.preload_file(path) {
            Ok(doc) => Some(doc),
            Err(err) => {
                store.clean_up();
                return Err(CadError::from(err.message));
            }
        },
        None => None,
    };

    let app = Arc::new(AppState {
        backend,
        store,
        guard,
        ui_dir: config.ui_dir.clone(),
        dev_proxy: config.dev_proxy,
    });
    let runtime = spawn_http_server(listener, &config, app)?;
    Ok(WebServerHandle {
        bound_addr,
        token,
        preloaded_doc,
        runtime: Some(runtime),
    })
}

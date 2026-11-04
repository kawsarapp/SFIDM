pub mod routes;
pub mod updater;
pub mod ws;

use crate::config::AppConfig;
use crate::engine::manager::TaskManager;
use crate::server::updater::UpdateChecker;
use axum::extract::FromRef;
use axum::http::Method;
use axum::routing::{delete, get, post};
use axum::Router;
use std::sync::Arc;
use tower_http::cors::CorsLayer;

#[derive(Clone)]
pub struct AppState {
    pub manager: Arc<TaskManager>,
    pub updater: Arc<UpdateChecker>,
}

impl FromRef<AppState> for Arc<TaskManager> {
    fn from_ref(state: &AppState) -> Self {
        state.manager.clone()
    }
}

impl FromRef<AppState> for Arc<UpdateChecker> {
    fn from_ref(state: &AppState) -> Self {
        state.updater.clone()
    }
}

pub fn create_router(manager: Arc<TaskManager>, updater: Arc<UpdateChecker>) -> Router {
    // Permissive CORS for local bridge communication with browser extensions
    let cors = CorsLayer::new()
        .allow_origin(tower_http::cors::Any)
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers(tower_http::cors::Any);

    let state = AppState { manager, updater };

    Router::new()
        .route("/", get(routes::serve_dashboard))
        .route("/dashboard", get(routes::serve_dashboard))
        .route("/health", get(routes::health_check))
        .route("/api/downloads", get(routes::list_downloads))
        .route("/api/downloads", post(routes::create_download))
        .route("/api/downloads/batch", post(routes::create_batch_downloads))
        .route("/api/downloads/:id", get(routes::get_download))
        .route("/api/inspect", post(routes::inspect_media))
        .route("/api/playlist/inspect", post(routes::inspect_playlist))
        .route("/api/license", get(routes::get_license))
        .route("/api/license/activate", post(routes::activate_license))
        .route("/api/downloads/:id/pause", post(routes::pause_download))
        .route("/api/downloads/:id/resume", post(routes::resume_download))
        .route("/api/downloads/:id/open-folder", post(routes::open_download_folder))
        .route("/api/downloads/:id/open-file", post(routes::open_download_file))
        .route("/api/open-folder", post(routes::open_default_folder))
        .route("/api/config", get(routes::get_config))
        .route("/api/config", post(routes::update_config))
        .route("/api/config/choose-folder", post(routes::choose_folder))
        .route("/api/launch-browser-extension", post(routes::launch_browser_extension))
        .route("/api/extension-info", get(routes::get_extension_info))
        .route("/api/downloads/:id", delete(routes::cancel_download))
        .route("/api/system/update", get(routes::get_update_status))
        .route("/api/system/check-update", post(routes::force_check_update))
        .route("/api/system/diagnostics", get(routes::get_diagnostics))
        .route("/ws", get(ws::ws_handler))
        .layer(cors)
        .with_state(state)
}

#[cfg(windows)]
fn terminate_stale_instances() {
    use std::os::windows::process::CommandExt;
    let my_pid = std::process::id();
    let filter = format!("PID ne {}", my_pid);
    let _ = std::process::Command::new("taskkill")
        .args(["/F", "/FI", &filter, "/IM", "sidm-core.exe"])
        .creation_flags(0x08000000)
        .output();
}

/// Self-healing Windows startup registration: ensures `HKCU\...\Run\SIDM` points to the
/// currently running installed `sidm-core.exe` so Windows restarts NEVER leave SIDM offline.
#[cfg(windows)]
fn ensure_windows_autostart_registered() {
    use std::os::windows::process::CommandExt;
    if let Ok(exe) = std::env::current_exe() {
        let clean = crate::engine::media::clean_path(&exe)
            .to_string_lossy()
            .to_string();
        let lower = clean.to_lowercase();
        // Skip registering temporary dev/test binaries
        if lower.contains("\\target\\debug\\") || lower.contains("\\deps\\") {
            return;
        }
        let val = format!("\"{}\" server", clean);
        let _ = std::process::Command::new("reg")
            .args([
                "add",
                r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
                "/v",
                "SIDM",
                "/t",
                "REG_SZ",
                "/d",
                &val,
                "/f",
            ])
            .creation_flags(0x08000000)
            .output();
    }
}

fn open_dashboard_in_browser(addr: &str) {
    let url = format!("http://{}", addr);
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("cmd")
            .args(["/C", "start", "", &url])
            .creation_flags(0x08000000)
            .spawn();
    }
    #[cfg(target_os = "linux")]
    {
        let _ = std::process::Command::new("xdg-open").arg(&url).spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(&url).spawn();
    }
}

/// Checks if an instance of the exact same SIDM version is already healthy and serving on `addr`.
async fn is_same_version_already_running(addr: &str) -> bool {
    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_millis(900))
        .build()
    {
        Ok(c) => c,
        Err(_) => return false,
    };

    let url = format!("http://{}/health", addr);
    if let Ok(resp) = client.get(&url).send().await {
        if resp.status().is_success() {
            if let Ok(json) = resp.json::<serde_json::Value>().await {
                let running_ver = json.get("version").and_then(|v| v.as_str()).unwrap_or("");
                if running_ver == env!("CARGO_PKG_VERSION") {
                    return true;
                }
            }
        }
    }
    false
}

pub async fn start_server(
    config: AppConfig,
    manager: Arc<TaskManager>,
    open_dashboard: bool,
) -> anyhow::Result<()> {
    let addr = format!("{}:{}", config.server_host, config.server_port);

    // 1. Single-instance check: if the exact same version is already healthy & online,
    //    do NOT kill it (prevents multi-trigger boot races between Registry Run / Startup / Task Scheduler).
    if is_same_version_already_running(&addr).await {
        tracing::info!(
            "✅ SIDM v{} is already online at http://{} — reusing running instance.",
            env!("CARGO_PKG_VERSION"),
            addr
        );
        if open_dashboard {
            open_dashboard_in_browser(&addr);
        }
        return Ok(());
    }

    #[cfg(windows)]
    {
        ensure_windows_autostart_registered();
        terminate_stale_instances();
    }

    let updater = Arc::new(UpdateChecker::new());
    updater.clone().start_background_loop();
    let app = create_router(manager, updater);

    // 2. Resilient boot-time bind loop (retries up to 30s on Windows while TCP loopback / port settles after reboot)
    let max_attempts = if cfg!(windows) { 30 } else { 5 };
    let mut listener_opt = None;
    let mut last_err = None;

    for attempt in 0..max_attempts {
        match tokio::net::TcpListener::bind(&addr).await {
            Ok(l) => {
                listener_opt = Some(l);
                break;
            }
            Err(e) => {
                last_err = Some(e);
                // Another same-version startup trigger may have just won the port
                if is_same_version_already_running(&addr).await {
                    tracing::info!("✅ Another SIDM v{} instance won port {} — exiting cleanly.", env!("CARGO_PKG_VERSION"), addr);
                    if open_dashboard {
                        open_dashboard_in_browser(&addr);
                    }
                    return Ok(());
                }
                #[cfg(windows)]
                if attempt == 2 || attempt == 6 {
                    terminate_stale_instances();
                }
                tokio::time::sleep(tokio::time::Duration::from_millis(
                    if attempt < 3 { 400 } else { 1000 },
                ))
                .await;
            }
        }
    }

    let listener = match listener_opt {
        Some(l) => l,
        None => return Err(last_err.unwrap().into()),
    };

    tracing::info!(
        "🚀 SIDM v{} Bridge Server running at http://{}",
        env!("CARGO_PKG_VERSION"),
        addr
    );

    if open_dashboard {
        let addr_clone = addr.clone();
        tokio::spawn(async move {
            tokio::time::sleep(tokio::time::Duration::from_millis(300)).await;
            open_dashboard_in_browser(&addr_clone);
        });
    }

    axum::serve(listener, app).await?;
    Ok(())
}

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
        .args(&["/F", "/FI", &filter, "/IM", "sidm-core.exe"])
        .creation_flags(0x08000000)
        .output();
}

pub async fn start_server(config: AppConfig, manager: Arc<TaskManager>) -> anyhow::Result<()> {
    let addr = format!("{}:{}", config.server_host, config.server_port);
    let updater = Arc::new(UpdateChecker::new());
    updater.clone().start_background_loop();
    let app = create_router(manager, updater);

    #[cfg(windows)]
    terminate_stale_instances();

    let listener = {
        #[cfg(windows)]
        {
            let mut bound = None;
            let mut last_err = None;
            for attempt in 0..6 {
                match tokio::net::TcpListener::bind(&addr).await {
                    Ok(l) => {
                        bound = Some(l);
                        break;
                    }
                    Err(e) => {
                        last_err = Some(e);
                        if attempt == 0 {
                            terminate_stale_instances();
                        }
                        tokio::time::sleep(tokio::time::Duration::from_millis(350)).await;
                    }
                }
            }
            match bound {
                Some(l) => l,
                None => return Err(last_err.unwrap().into()),
            }
        }
        #[cfg(not(windows))]
        {
            tokio::net::TcpListener::bind(&addr).await?
        }
    };
    tracing::info!("🚀 SIDM Bridge Server running at http://{}", addr);

    axum::serve(listener, app).await?;
    Ok(())
}

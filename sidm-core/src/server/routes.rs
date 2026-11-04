use crate::engine::manager::TaskManager;
use crate::engine::media::MediaEngine;
use crate::model::{
    BatchDownloadRequest, CreateDownloadRequest, InspectRequest, PlaylistInspectRequest,
};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse};
use axum::Json;
use serde_json::json;
use std::sync::Arc;
use uuid::Uuid;

pub async fn serve_dashboard() -> impl IntoResponse {
    Html(include_str!("../../static/index.html"))
}

pub async fn health_check(
    State(updater): State<Arc<crate::server::updater::UpdateChecker>>,
) -> impl IntoResponse {
    let update = updater.get_status().await;
    let ffmpeg = crate::engine::media::get_ffmpeg_bin();
    let ffprobe = crate::engine::media::get_ffprobe_bin();
    let deno = crate::engine::media::get_deno_bin();
    let ytdlp = crate::engine::media::get_ytdlp_bin();
    Json(json!({
        "status": "ok",
        "app": "SIDM",
        "version": env!("CARGO_PKG_VERSION"),
        "ffmpeg_ready": ffmpeg.is_some(),
        "ffprobe_ready": ffprobe.is_some(),
        "deno_ready": deno.is_some(),
        "ytdlp_path": ytdlp,
        "update_available": update.update_available,
        "latest_version": update.latest_version,
        "timestamp": chrono::Utc::now().to_rfc3339()
    }))
}

pub async fn list_downloads(State(manager): State<Arc<TaskManager>>) -> impl IntoResponse {
    let tasks = manager.list_tasks().await;
    Json(tasks)
}

pub async fn get_download(
    State(manager): State<Arc<TaskManager>>,
    Path(id): Path<Uuid>,
) -> impl IntoResponse {
    match manager.get_task(id).await {
        Some(task) => (StatusCode::OK, Json(json!({ "success": true, "task": task }))),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "success": false, "error": "Task not found" })),
        ),
    }
}

pub async fn create_download(
    State(manager): State<Arc<TaskManager>>,
    Json(payload): Json<CreateDownloadRequest>,
) -> impl IntoResponse {
    match manager.add_task(payload).await {
        Ok(task) => (StatusCode::CREATED, Json(json!({ "success": true, "task": task }))),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "success": false, "error": e.to_string() })),
        ),
    }
}

pub async fn inspect_media(Json(payload): Json<InspectRequest>) -> impl IntoResponse {
    match MediaEngine::inspect(&payload.url, payload.cookies.as_deref()).await {
        Ok(result) => (StatusCode::OK, Json(json!({ "success": true, "data": result }))),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "success": false, "error": e.to_string() })),
        ),
    }
}

pub async fn inspect_playlist(Json(payload): Json<PlaylistInspectRequest>) -> impl IntoResponse {
    match MediaEngine::inspect_playlist(&payload.url, payload.cookies.as_deref()).await {
        Ok(result) => (StatusCode::OK, Json(json!({ "success": true, "data": result }))),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "success": false, "error": e.to_string() })),
        ),
    }
}

pub async fn create_batch_downloads(
    State(manager): State<Arc<TaskManager>>,
    Json(payload): Json<BatchDownloadRequest>,
) -> impl IntoResponse {
    let mut added = Vec::new();
    let mut errors = Vec::new();

    for item in payload.items {
        match manager.add_task(item).await {
            Ok(task) => added.push(task),
            Err(e) => errors.push(e.to_string()),
        }
    }

    (
        StatusCode::CREATED,
        Json(json!({
            "success": true,
            "count": added.len(),
            "tasks": added,
            "errors": errors
        })),
    )
}

pub async fn pause_download(
    State(manager): State<Arc<TaskManager>>,
    Path(id): Path<Uuid>,
) -> impl IntoResponse {
    match manager.pause_task(id).await {
        Ok(_) => Json(json!({ "success": true })),
        Err(e) => Json(json!({ "success": false, "error": e.to_string() })),
    }
}

pub async fn resume_download(
    State(manager): State<Arc<TaskManager>>,
    Path(id): Path<Uuid>,
) -> impl IntoResponse {
    match manager.resume_task(id).await {
        Ok(_) => Json(json!({ "success": true })),
        Err(e) => Json(json!({ "success": false, "error": e.to_string() })),
    }
}

pub async fn cancel_download(
    State(manager): State<Arc<TaskManager>>,
    Path(id): Path<Uuid>,
) -> impl IntoResponse {
    match manager.cancel_task(id).await {
        Ok(_) => Json(json!({ "success": true })),
        Err(e) => Json(json!({ "success": false, "error": e.to_string() })),
    }
}

pub async fn get_license(State(manager): State<Arc<TaskManager>>) -> impl IntoResponse {
    let info = manager.license.check_license();
    Json(json!({ "success": true, "data": info }))
}

pub async fn open_download_folder(
    State(manager): State<Arc<TaskManager>>,
    Path(id): Path<Uuid>,
) -> impl IntoResponse {
    match manager.open_task_folder(id).await {
        Ok(_) => (StatusCode::OK, Json(json!({ "success": true }))),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "success": false, "error": e.to_string() })),
        ),
    }
}

pub async fn open_download_file(
    State(manager): State<Arc<TaskManager>>,
    Path(id): Path<Uuid>,
) -> impl IntoResponse {
    match manager.open_task_file(id).await {
        Ok(_) => (StatusCode::OK, Json(json!({ "success": true }))),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "success": false, "error": e.to_string() })),
        ),
    }
}

pub async fn open_default_folder(
    State(manager): State<Arc<TaskManager>>,
) -> impl IntoResponse {
    match manager.open_default_folder().await {
        Ok(_) => (StatusCode::OK, Json(json!({ "success": true }))),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "success": false, "error": e.to_string() })),
        ),
    }
}

pub async fn get_config(State(manager): State<Arc<TaskManager>>) -> impl IntoResponse {
    let cfg = manager.get_config().await;
    Json(json!({
        "success": true,
        "default_download_dir": cfg.default_download_dir.to_string_lossy(),
        "default_connections": cfg.default_connections,
        "max_connections": cfg.max_connections,
    }))
}

#[derive(serde::Deserialize)]
pub struct UpdateConfigRequest {
    pub default_download_dir: Option<String>,
}

pub async fn update_config(
    State(manager): State<Arc<TaskManager>>,
    Json(payload): Json<UpdateConfigRequest>,
) -> impl IntoResponse {
    if let Some(dir) = payload.default_download_dir {
        let p = std::path::PathBuf::from(dir);
        match manager.update_download_dir(p).await {
            Ok(updated) => (
                StatusCode::OK,
                Json(json!({ "success": true, "path": updated.to_string_lossy() })),
            ),
            Err(e) => (
                StatusCode::BAD_REQUEST,
                Json(json!({ "success": false, "error": e.to_string() })),
            ),
        }
    } else {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "success": false, "error": "No directory provided" })),
        )
    }
}

pub async fn choose_folder(State(manager): State<Arc<TaskManager>>) -> impl IntoResponse {
    match manager.choose_folder_dialog().await {
        Ok(path) => (
            StatusCode::OK,
            Json(json!({ "success": true, "path": path.to_string_lossy() })),
        ),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "success": false, "error": e.to_string() })),
        ),
    }
}

pub async fn launch_browser_extension(
    State(manager): State<Arc<TaskManager>>,
) -> impl IntoResponse {
    match manager.launch_browser_extension().await {
        Ok(_) => (StatusCode::OK, Json(json!({ "success": true }))),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "success": false, "error": e.to_string() })),
        ),
    }
}

pub async fn get_extension_info() -> impl IntoResponse {
    let ext_dir = TaskManager::get_extension_dir();
    Json(json!({
        "success": true,
        "path": ext_dir.to_string_lossy(),
        "id": "gadhilaplipaklonafepmbegnhoafice"
    }))
}

pub async fn activate_license(
    State(manager): State<Arc<TaskManager>>,
    Json(payload): Json<crate::licensing::ActivateRequest>,
) -> impl IntoResponse {
    match manager.license.activate(&payload.license_key, payload.customer_email) {
        Ok(info) => (
            StatusCode::OK,
            Json(json!({ "success": true, "data": info })),
        ),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "success": false, "error": e })),
        ),
    }
}

pub async fn get_update_status(
    State(updater): State<Arc<crate::server::updater::UpdateChecker>>,
) -> impl IntoResponse {
    let status = updater.get_status().await;
    Json(status)
}

pub async fn force_check_update(
    State(updater): State<Arc<crate::server::updater::UpdateChecker>>,
) -> impl IntoResponse {
    let status = updater.check_for_updates().await;
    Json(status)
}

pub async fn get_diagnostics() -> impl IntoResponse {
    let exe = std::env::current_exe()
        .ok()
        .map(|p| crate::engine::media::clean_path(&p).to_string_lossy().to_string());
    let ffmpeg = crate::engine::media::get_ffmpeg_bin();
    let ffprobe = crate::engine::media::get_ffprobe_bin();
    let deno = crate::engine::media::get_deno_bin();
    let ytdlp = crate::engine::media::get_ytdlp_bin();
    let log_path = crate::config::get_config_path()
        .parent()
        .map(|d| d.join("sidm.log").to_string_lossy().to_string());

    Json(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "exe_path": exe,
        "ytdlp_path": ytdlp,
        "ffmpeg_ready": ffmpeg.is_some(),
        "ffmpeg_path": ffmpeg,
        "ffprobe_ready": ffprobe.is_some(),
        "ffprobe_path": ffprobe,
        "deno_ready": deno.is_some(),
        "deno_path": deno,
        "log_path": log_path
    }))
}

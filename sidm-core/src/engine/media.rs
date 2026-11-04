use crate::model::{
    ChunkInfo, MediaFormatOption, MediaInspectResult, PlaylistInspectResult, PlaylistItem,
};
use anyhow::{anyhow, Result};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

pub struct MediaEngine;

/// RAII guard that guarantees the temporary per-download work directory is ALWAYS
/// deleted on every exit path (with retries to survive brief Windows Defender locks),
/// so unmerged tracks can NEVER pollute the user's download folder.
struct WorkDirGuard(PathBuf);

impl Drop for WorkDirGuard {
    fn drop(&mut self) {
        if !self.0.exists() {
            return;
        }
        for _ in 0..4 {
            if std::fs::remove_dir_all(&self.0).is_ok() || !self.0.exists() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(120));
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct MediaProbeInfo {
    pub has_video: bool,
    pub has_audio: bool,
    pub vcodec: Option<String>,
    pub acodec: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct ExtractedMetadata {
    title: Option<String>,
    source_has_audio: Option<bool>,
}

pub fn clean_path(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    let stripped = if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{}", rest)
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        s.to_string()
    };
    if cfg!(windows) {
        PathBuf::from(stripped.replace('/', "\\"))
    } else {
        PathBuf::from(stripped)
    }
}

#[allow(dead_code)]
pub fn strip_unc_prefix(path_str: &str) -> String {
    if let Some(s) = path_str.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{}", s)
    } else if let Some(s) = path_str.strip_prefix(r"\\?\") {
        s.to_string()
    } else {
        path_str.to_string()
    }
}

/// Returns true if `p` is a real, non-empty binary file (and >= 10 KB for Windows `.exe`
/// so 0-byte or truncated error-page downloads are ignored).
fn is_valid_binary(p: &Path) -> bool {
    if !p.is_file() {
        return false;
    }
    let min_size = if p
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("exe"))
        .unwrap_or(false)
    {
        10_000
    } else {
        1
    };
    std::fs::metadata(p)
        .map(|m| m.len() >= min_size)
        .unwrap_or(false)
}

pub fn get_ytdlp_bin() -> String {
    let names: &[&str] = if cfg!(windows) {
        &["yt-dlp.exe", "yt-dlp"]
    } else {
        &["yt-dlp", "yt-dlp.exe"]
    };

    // 1. Check relative to current exe
    if let Ok(exe) = std::env::current_exe() {
        let clean_exe = clean_path(&exe);
        if let Some(parent) = clean_exe.parent() {
            let dirs = [
                parent.to_path_buf(),
                parent.join("bin"),
                parent.join("..").join("bin"),
                parent.join("..").join("..").join("bin"),
                parent.join("..").join("..").join("..").join("bin"),
            ];
            for dir in &dirs {
                for name in names {
                    let p = dir.join(name);
                    if is_valid_binary(&p) {
                        return clean_path(&p).to_string_lossy().to_string();
                    }
                }
            }
        }
    }

    // 2. Check local relative paths from CWD
    for dir_sub in &["", "bin", "sidm-core/bin"] {
        for name in names {
            let p = if dir_sub.is_empty() {
                PathBuf::from(name)
            } else {
                Path::new(dir_sub).join(name)
            };
            if is_valid_binary(&p) {
                if let Ok(abs) = std::fs::canonicalize(&p) {
                    return clean_path(&abs).to_string_lossy().to_string();
                }
                return clean_path(&p).to_string_lossy().to_string();
            }
        }
    }

    // 3. Search system PATH
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            for name in names {
                let p = dir.join(name);
                if is_valid_binary(&p) {
                    return clean_path(&p).to_string_lossy().to_string();
                }
            }
        }
    }

    // 4. Standard platform paths
    let standard = if cfg!(windows) {
        let mut list = vec![
            r"C:\Program Files\SIDM\bin\yt-dlp.exe".to_string(),
            r"C:\Program Files\SIDM\yt-dlp.exe".to_string(),
            r"C:\Program Files (x86)\SIDM\bin\yt-dlp.exe".to_string(),
            r"C:\Program Files (x86)\SIDM\yt-dlp.exe".to_string(),
            r"C:\Program Files\yt-dlp\yt-dlp.exe".to_string(),
            r"C:\yt-dlp\yt-dlp.exe".to_string(),
            r"C:\ProgramData\chocolatey\bin\yt-dlp.exe".to_string(),
        ];
        if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
            list.push(format!(r"{}\Programs\SIDM\bin\yt-dlp.exe", local_app_data));
            list.push(format!(r"{}\Programs\SIDM\yt-dlp.exe", local_app_data));
        }
        if let Ok(app_data) = std::env::var("APPDATA") {
            list.push(format!(r"{}\SIDM\bin\yt-dlp.exe", app_data));
            list.push(format!(r"{}\SIDM\yt-dlp.exe", app_data));
        }
        if let Ok(user_profile) = std::env::var("USERPROFILE") {
            list.push(format!(r"{}\scoop\shims\yt-dlp.exe", user_profile));
            list.push(format!(r"{}\Downloads\SIDM\bin\yt-dlp.exe", user_profile));
            list.push(format!(r"{}\Downloads\SIDM\yt-dlp.exe", user_profile));
        }
        list
    } else {
        vec![
            "/usr/bin/yt-dlp".to_string(),
            "/usr/local/bin/yt-dlp".to_string(),
            "/snap/bin/yt-dlp".to_string(),
            "/opt/homebrew/bin/yt-dlp".to_string(),
        ]
    };
    for s in standard {
        let p = Path::new(&s);
        if is_valid_binary(p) {
            return s;
        }
    }

    if cfg!(target_os = "windows") {
        "yt-dlp.exe".to_string()
    } else {
        "yt-dlp".to_string()
    }
}

pub fn get_ffmpeg_bin() -> Option<String> {
    find_bundled_tool(if cfg!(windows) {
        &["ffmpeg.exe", "ffmpeg.cmd", "ffmpeg"]
    } else {
        &["ffmpeg", "ffmpeg.exe"]
    })
}

pub fn get_deno_bin() -> Option<String> {
    find_bundled_tool(if cfg!(windows) {
        &["deno.exe", "deno"]
    } else {
        &["deno", "deno.exe"]
    })
}

pub fn get_ffprobe_bin() -> Option<String> {
    let names: &[&str] = if cfg!(windows) {
        &["ffprobe.exe", "ffprobe.cmd", "ffprobe"]
    } else {
        &["ffprobe", "ffprobe.exe"]
    };

    // First check right next to ffmpeg
    if let Some(ffmpeg) = get_ffmpeg_bin() {
        if let Some(parent) = Path::new(&ffmpeg).parent() {
            for name in names {
                let p = parent.join(name);
                if is_valid_binary(&p) {
                    return Some(clean_path(&p).to_string_lossy().to_string());
                }
            }
        }
    }

    find_bundled_tool(names)
}

fn find_bundled_tool(names: &[&str]) -> Option<String> {
    // 1. Check relative to current exe
    if let Ok(exe) = std::env::current_exe() {
        let clean_exe = clean_path(&exe);
        if let Some(parent) = clean_exe.parent() {
            let dirs = [
                parent.to_path_buf(),
                parent.join("bin"),
                parent.join("..").join("bin"),
                parent.join("..").join("..").join("bin"),
                parent.join("..").join("..").join("..").join("bin"),
            ];
            for dir in &dirs {
                for name in names {
                    let p = dir.join(name);
                    if is_valid_binary(&p) {
                        return Some(clean_path(&p).to_string_lossy().to_string());
                    }
                }
            }
        }
    }

    // 2. Check beside yt-dlp binary if discovered
    let yt_bin = get_ytdlp_bin();
    let yt_path = clean_path(Path::new(&yt_bin));
    if let Some(yt_parent) = yt_path.parent() {
        if !yt_parent.as_os_str().is_empty() {
            let dirs = [yt_parent.to_path_buf(), yt_parent.join("bin")];
            for dir in &dirs {
                for name in names {
                    let p = dir.join(name);
                    if is_valid_binary(&p) {
                        return Some(clean_path(&p).to_string_lossy().to_string());
                    }
                }
            }
        }
    }

    // 3. Check local relative paths from CWD
    for dir_sub in &["", "bin", "sidm-core/bin", "../bin"] {
        for name in names {
            let p = if dir_sub.is_empty() {
                PathBuf::from(name)
            } else {
                Path::new(dir_sub).join(name)
            };
            if is_valid_binary(&p) {
                if let Ok(abs) = std::fs::canonicalize(&p) {
                    return Some(clean_path(&abs).to_string_lossy().to_string());
                }
                return Some(clean_path(&p).to_string_lossy().to_string());
            }
        }
    }

    // 4. Search system PATH
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            for name in names {
                let p = dir.join(name);
                if is_valid_binary(&p) {
                    return Some(clean_path(&p).to_string_lossy().to_string());
                }
            }
        }
    }

    // 5. Standard platform directories
    let base_dirs: Vec<String> = if cfg!(windows) {
        let mut list = vec![
            r"C:\Program Files\SIDM\bin".to_string(),
            r"C:\Program Files\SIDM".to_string(),
            r"C:\Program Files (x86)\SIDM\bin".to_string(),
            r"C:\Program Files (x86)\SIDM".to_string(),
            r"C:\Program Files\ffmpeg\bin".to_string(),
            r"C:\ffmpeg\bin".to_string(),
            r"C:\ProgramData\chocolatey\bin".to_string(),
        ];
        if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
            list.push(format!(r"{}\Programs\SIDM\bin", local_app_data));
            list.push(format!(r"{}\Programs\SIDM", local_app_data));
        }
        if let Ok(app_data) = std::env::var("APPDATA") {
            list.push(format!(r"{}\SIDM\bin", app_data));
            list.push(format!(r"{}\SIDM", app_data));
        }
        if let Ok(user_profile) = std::env::var("USERPROFILE") {
            list.push(format!(r"{}\scoop\shims", user_profile));
            list.push(format!(r"{}\Downloads\SIDM\bin", user_profile));
            list.push(format!(r"{}\Downloads\SIDM", user_profile));
        }
        list
    } else {
        vec![
            "/usr/bin".to_string(),
            "/usr/local/bin".to_string(),
            "/snap/bin".to_string(),
            "/opt/homebrew/bin".to_string(),
        ]
    };

    for dir in base_dirs {
        for name in names {
            let p = Path::new(&dir).join(name);
            if is_valid_binary(&p) {
                return Some(clean_path(&p).to_string_lossy().to_string());
            }
        }
    }

    None
}

pub fn get_ffmpeg_dir() -> Option<String> {
    if let Some(bin_path) = get_ffmpeg_bin() {
        let p = Path::new(&bin_path);
        if let Some(parent) = p.parent() {
            let dir_str = clean_path(parent).to_string_lossy().to_string();
            if !dir_str.is_empty() {
                return Some(dir_str);
            }
        }
    }
    None
}

/// Returns the directory containing ffmpeg+ffprobe (preferred by `yt-dlp --ffmpeg-location`
/// so yt-dlp locates BOTH `ffmpeg.exe` and `ffprobe.exe`), falling back to the binary path.
fn get_ffmpeg_location() -> Option<String> {
    get_ffmpeg_dir().or_else(get_ffmpeg_bin)
}

/// Builds a child process PATH environment entry preserving the OS's exact PATH key casing
/// (e.g. `"Path"` on Windows) and prepending the ffmpeg & yt-dlp directories.
fn build_env_with_bin_dirs(ffmpeg_bin: Option<&str>, ytdlp_bin: &str) -> Option<(OsString, OsString)> {
    let existing_path_entry = std::env::vars_os().find(|(k, _)| {
        k.to_str()
            .map(|s| s.eq_ignore_ascii_case("PATH"))
            .unwrap_or(false)
    });

    let path_key = existing_path_entry
        .as_ref()
        .map(|(k, _)| k.clone())
        .unwrap_or_else(|| OsString::from(if cfg!(windows) { "Path" } else { "PATH" }));

    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(ff) = ffmpeg_bin {
        let p = Path::new(ff);
        let dir = if p.is_dir() {
            p.to_path_buf()
        } else {
            p.parent().map(|d| d.to_path_buf()).unwrap_or_default()
        };
        if !dir.as_os_str().is_empty() {
            dirs.push(clean_path(&dir));
        }
    }
    if let Some(yt_parent) = Path::new(ytdlp_bin).parent() {
        if !yt_parent.as_os_str().is_empty() {
            let clean_yt = clean_path(yt_parent);
            if !dirs.contains(&clean_yt) {
                dirs.push(clean_yt);
            }
        }
    }
    if let Some((_, curr)) = existing_path_entry {
        dirs.extend(std::env::split_paths(&curr));
    }

    std::env::join_paths(dirs).ok().map(|joined| (path_key, joined))
}

fn apply_cookies(cmd: &mut Command, url: &str, cookies: Option<&str>) {
    // Never pass browser cookies to YouTube. YouTube web cookies trigger SABR anti-bot 429 rate-limits.
    if url.contains("youtube.com") || url.contains("youtu.be") {
        return;
    }
    if let Some(cookie_str) = cookies {
        let clean = cookie_str.trim().replace('\r', "").replace('\n', "; ");
        if clean.len() > 5 {
            cmd.arg("--add-header").arg(format!("Cookie: {}", clean));
        }
    }
}

/// Sanitize a file stem so it is 100% safe on Windows NTFS, FAT32, OneDrive, and Linux.
/// Caps length at 100 characters so full destination paths never hit Windows 260-char MAX_PATH.
pub fn sanitize_filename_stem(raw: &str) -> String {
    let mut cleaned: String = raw
        .chars()
        .filter(|&c| {
            // Strip invisible zero-width / BOM / bidi control chars
            !matches!(
                c,
                '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{FEFF}' | '\u{00AD}'
            )
        })
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if (c as u32) < 32 || c == '\u{7F}' => ' ',
            c => c,
        })
        .collect();

    // Collapse runs of whitespace and trim leading/trailing spaces & dots
    let mut collapsed = String::with_capacity(cleaned.len());
    let mut prev_space = false;
    for c in cleaned.chars() {
        if c.is_whitespace() {
            if !prev_space {
                collapsed.push(' ');
                prev_space = true;
            }
        } else {
            collapsed.push(c);
            prev_space = false;
        }
    }
    cleaned = collapsed
        .trim()
        .trim_matches(|c| c == '.' || c == ' ')
        .to_string();

    // Keep comfortably under Windows 260-char MAX_PATH even inside deep OneDrive/Documents folders
    if cleaned.chars().count() > 100 {
        cleaned = cleaned.chars().take(100).collect::<String>();
        cleaned = cleaned.trim_end_matches(|c| c == '.' || c == ' ').to_string();
    }

    if cleaned.is_empty() || cleaned.chars().all(|c| c == '_' || c == '-' || c == ' ') {
        return format!("sidm_video_{}", chrono::Utc::now().timestamp());
    }

    // Avoid Windows reserved device names (CON, PRN, AUX, NUL, COM1-9, LPT1-9)
    let upper = cleaned.to_ascii_uppercase();
    let is_reserved = matches!(
        upper.as_str(),
        "CON" | "PRN" | "AUX" | "NUL"
            | "COM1" | "COM2" | "COM3" | "COM4" | "COM5" | "COM6" | "COM7" | "COM8" | "COM9"
            | "LPT1" | "LPT2" | "LPT3" | "LPT4" | "LPT5" | "LPT6" | "LPT7" | "LPT8" | "LPT9"
    );
    if is_reserved {
        format!("{}_video", cleaned)
    } else {
        cleaned
    }
}

/// Strip yt-dlp format suffix like `.f137`, `.f251-drc`, `.f299` from a filename stem.
pub fn strip_format_suffix(stem: &str) -> String {
    if let Some(idx) = stem.rfind(".f") {
        let suffix = &stem[idx + 2..];
        if !suffix.is_empty()
            && suffix.len() <= 24
            && suffix
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            && suffix.chars().any(|c| c.is_ascii_digit())
        {
            return stem[..idx].to_string();
        }
    }
    stem.to_string()
}

/// Extract clean video title & whether the source video has audio streams from `*.info.json`
/// written by `yt-dlp --write-info-json` inside `work_dir` (zero extra network requests).
fn read_metadata_from_work_dir(work_dir: &Path) -> ExtractedMetadata {
    let mut meta = ExtractedMetadata::default();
    let Ok(entries) = std::fs::read_dir(work_dir) else {
        return meta;
    };

    for entry in entries.flatten() {
        let p = entry.path();
        let name = p
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_lowercase();
        if !name.ends_with(".info.json") {
            continue;
        }
        if let Ok(content) = std::fs::read_to_string(&p) {
            if let Ok(json_val) = serde_json::from_str::<serde_json::Value>(&content) {
                if let Some(t) = json_val
                    .get("title")
                    .or_else(|| json_val.get("fulltitle"))
                    .and_then(|v| v.as_str())
                {
                    let trimmed = t.trim();
                    if !trimmed.is_empty() {
                        meta.title = Some(trimmed.to_string());
                    }
                }
                if let Some(formats) = json_val.get("formats").and_then(|v| v.as_array()) {
                    let any_audio = formats.iter().any(|f| {
                        f.get("acodec")
                            .and_then(|a| a.as_str())
                            .map(|a| !a.is_empty() && a != "none")
                            .unwrap_or(false)
                    });
                    meta.source_has_audio = Some(any_audio);
                }
                break;
            }
        }
    }

    meta
}

/// Choose a collision-safe target path inside `save_dir` so an already-existing
/// (or locked-in-media-player) file never causes a Windows sharing violation.
fn unique_destination_path(save_dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let safe_stem = sanitize_filename_stem(stem);
    let clean_ext = ext.trim_start_matches('.');
    let first = save_dir.join(format!("{}.{}", safe_stem, clean_ext));
    if !first.exists() {
        return first;
    }
    for i in 1..=999 {
        let candidate = save_dir.join(format!("{} ({}).{}", safe_stem, i, clean_ext));
        if !candidate.exists() {
            return candidate;
        }
    }
    save_dir.join(format!(
        "{}_{}.{}",
        safe_stem,
        chrono::Utc::now().timestamp(),
        clean_ext
    ))
}

/// Move a finalized file from short `%TEMP%` work_dir into `save_dir`:
/// - Tries atomic `fs::rename` first (instant when Temp & save_dir are on the same drive).
/// - On cross-drive moves (e.g. `C:\Temp` -> `D:\Videos`) or brief Windows Defender locks,
///   copies into a temporary `.sidm_move_*.tmp` file inside `save_dir` and atomically renames
///   it to `dest`, so the user NEVER sees a half-copied or unmerged file.
async fn move_file_robust(src: &Path, dest: &Path) -> Result<()> {
    for attempt in 0..4 {
        match std::fs::rename(src, dest) {
            Ok(()) => return Ok(()),
            Err(e) => {
                // On cross-device link (EXDEV / Windows ERROR_NOT_SAME_DEVICE=17), copy immediately
                let is_cross_device = matches!(e.raw_os_error(), Some(17) | Some(18));
                if !is_cross_device && attempt < 3 {
                    tracing::warn!(
                        "Rename attempt {} failed ({} -> {}): {}. Retrying...",
                        attempt + 1,
                        src.display(),
                        dest.display(),
                        e
                    );
                    tokio::time::sleep(tokio::time::Duration::from_millis(250)).await;
                    continue;
                }

                // Stage copy inside destination directory, then atomic rename
                let parent = dest.parent().unwrap_or_else(|| Path::new("."));
                let staging = parent.join(format!(
                    ".sidm_stage_{}.tmp",
                    &uuid::Uuid::new_v4().simple().to_string()[..8]
                ));

                std::fs::copy(src, &staging).map_err(|copy_err| {
                    anyhow!(
                        "Failed to copy finalized file '{}' to '{}': rename={}, copy={}",
                        src.display(),
                        dest.display(),
                        e,
                        copy_err
                    )
                })?;

                for r_try in 0..4 {
                    match std::fs::rename(&staging, dest) {
                        Ok(()) => {
                            let _ = std::fs::remove_file(src);
                            return Ok(());
                        }
                        Err(ren_err) => {
                            if r_try < 3 {
                                tokio::time::sleep(tokio::time::Duration::from_millis(250)).await;
                            } else {
                                let _ = std::fs::remove_file(&staging);
                                return Err(anyhow!(
                                    "Failed to finalize destination file '{}': {}",
                                    dest.display(),
                                    ren_err
                                ));
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

/// Inspect actual video/audio streams of a file using `ffprobe` (with filename heuristics fallback).
pub async fn probe_media_streams(
    file: &Path,
    ffprobe_bin: Option<&str>,
) -> MediaProbeInfo {
    if let Some(probe_exe) = ffprobe_bin {
        let mut cmd = Command::new(probe_exe);
        #[cfg(windows)]
        cmd.creation_flags(0x08000000);

        cmd.arg("-v")
            .arg("error")
            .arg("-show_entries")
            .arg("stream=codec_type,codec_name")
            .arg("-of")
            .arg("default=noprint_wrappers=1")
            .arg(file);

        if let Ok(output) = cmd.output().await {
            if output.status.success() {
                let text = String::from_utf8_lossy(&output.stdout);
                let mut info = MediaProbeInfo::default();
                let mut cur_name: Option<String> = None;
                let mut cur_type: Option<String> = None;

                let commit = |info: &mut MediaProbeInfo,
                              ctype: &mut Option<String>,
                              cname: &mut Option<String>| {
                    if let Some(t) = ctype.take() {
                        let name = cname.take();
                        match t.as_str() {
                            "video" => {
                                // Ignore attached album art / mjpeg thumbnails
                                let is_cover = name
                                    .as_deref()
                                    .map(|n| matches!(n, "mjpeg" | "png" | "bmp" | "webp"))
                                    .unwrap_or(false);
                                if !is_cover {
                                    info.has_video = true;
                                    if info.vcodec.is_none() {
                                        info.vcodec = name;
                                    }
                                }
                            }
                            "audio" => {
                                info.has_audio = true;
                                if info.acodec.is_none() {
                                    info.acodec = name;
                                }
                            }
                            _ => {}
                        }
                    }
                };

                for line in text.lines() {
                    let trimmed = line.trim();
                    if let Some(val) = trimmed.strip_prefix("codec_name=") {
                        if cur_name.is_some() && cur_type.is_some() {
                            commit(&mut info, &mut cur_type, &mut cur_name);
                        }
                        cur_name = Some(val.trim().to_lowercase());
                    } else if let Some(val) = trimmed.strip_prefix("codec_type=") {
                        cur_type = Some(val.trim().to_lowercase());
                        if cur_name.is_some() {
                            commit(&mut info, &mut cur_type, &mut cur_name);
                        }
                    }
                }
                commit(&mut info, &mut cur_type, &mut cur_name);

                if info.has_video || info.has_audio {
                    return info;
                }
            }
        }
    }

    // Heuristic fallback if ffprobe is unavailable
    let name = file
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_lowercase();
    let ext = file
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();

    let is_audio_ext = matches!(
        ext.as_str(),
        "m4a" | "mp3" | "opus" | "aac" | "ogg" | "flac" | "wav" | "weba"
    );
    let has_audio_tag = [
        ".f139", ".f140", ".f141", ".f249", ".f250", ".f251", ".f599", ".f600", ".f233", ".f234",
        ".f256", ".f258", ".f327", ".f328", ".f380", ".fba", ".faudio", "extra_audio",
    ]
    .iter()
    .any(|tag| name.contains(tag));

    let has_format_suffix = {
        let stem = file.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        strip_format_suffix(stem) != stem
    };

    if is_audio_ext || has_audio_tag {
        MediaProbeInfo {
            has_video: false,
            has_audio: true,
            vcodec: None,
            acodec: None,
        }
    } else if !has_format_suffix && matches!(ext.as_str(), "mp4" | "mkv" | "mov") {
        // Merged/combined container (no .fNNN split track suffix) when ffprobe isn't available
        MediaProbeInfo {
            has_video: true,
            has_audio: true,
            vcodec: None,
            acodec: None,
        }
    } else {
        MediaProbeInfo {
            has_video: true,
            has_audio: false,
            vcodec: None,
            acodec: None,
        }
    }
}

fn is_mp4_copyable_vcodec(vcodec: Option<&str>) -> bool {
    match vcodec {
        Some(c) => matches!(c, "h264" | "avc1" | "hevc" | "h265" | "av1" | "vp9" | "mpeg4"),
        None => true,
    }
}

fn is_windows_friendly_acodec(acodec: Option<&str>) -> bool {
    match acodec {
        Some(c) => matches!(c, "aac" | "mp3" | "ac3" | "eac3" | "alac"),
        None => false,
    }
}

/// Mux separate `video_file` + `audio_file` into a single Windows-ready `.mp4` (`output_mp4`).
/// Tries lossless video stream-copy first; automatically falls back to H.264 re-encode if the
/// container rejects the video codec (e.g. VP8/Theora).
pub async fn ffmpeg_mux_streams(
    ffmpeg_bin: &str,
    ffprobe_bin: Option<&str>,
    video_file: &Path,
    audio_file: &Path,
    output_mp4: &Path,
    v_probe: &MediaProbeInfo,
    a_probe: &MediaProbeInfo,
) -> Result<()> {
    let audio_is_aac = a_probe.acodec.as_deref() == Some("aac");

    // Attempt 1: Fast video copy + AAC audio (copy if already AAC, else encode AAC 192k)
    if is_mp4_copyable_vcodec(v_probe.vcodec.as_deref()) {
        let mut cmd = Command::new(ffmpeg_bin);
        #[cfg(windows)]
        cmd.creation_flags(0x08000000);

        cmd.arg("-y")
            .arg("-i")
            .arg(video_file)
            .arg("-i")
            .arg(audio_file)
            .arg("-map")
            .arg("0:v:0")
            .arg("-map")
            .arg("1:a:0")
            .arg("-c:v")
            .arg("copy");

        if audio_is_aac {
            cmd.arg("-c:a").arg("copy");
        } else {
            cmd.arg("-c:a").arg("aac").arg("-b:a").arg("192k");
        }

        cmd.arg("-movflags")
            .arg("+faststart")
            .arg("-shortest")
            .arg(output_mp4);

        let out = cmd
            .output()
            .await
            .map_err(|e| anyhow!("Failed to execute FFmpeg ({}): {}", ffmpeg_bin, e))?;

        if out.status.success() && is_non_empty_file(output_mp4) {
            let check = probe_media_streams(output_mp4, ffprobe_bin).await;
            if check.has_video && check.has_audio {
                return Ok(());
            }
        }
        let stderr = String::from_utf8_lossy(&out.stderr);
        tracing::warn!(
            "⚠️ Fast FFmpeg stream-copy mux failed (will retry with H.264 encode): {}",
            stderr.chars().take(300).collect::<String>()
        );
        let _ = std::fs::remove_file(output_mp4);
    }

    // Attempt 2: Universal H.264 + AAC transcode (100% compatible with Windows Media Player)
    let mut cmd = Command::new(ffmpeg_bin);
    #[cfg(windows)]
    cmd.creation_flags(0x08000000);

    cmd.arg("-y")
        .arg("-i")
        .arg(video_file)
        .arg("-i")
        .arg(audio_file)
        .arg("-map")
        .arg("0:v:0")
        .arg("-map")
        .arg("1:a:0")
        .arg("-c:v")
        .arg("libx264")
        .arg("-preset")
        .arg("veryfast")
        .arg("-crf")
        .arg("18")
        .arg("-pix_fmt")
        .arg("yuv420p")
        .arg("-c:a")
        .arg("aac")
        .arg("-b:a")
        .arg("192k")
        .arg("-movflags")
        .arg("+faststart")
        .arg("-shortest")
        .arg(output_mp4);

    let out = cmd
        .output()
        .await
        .map_err(|e| anyhow!("Failed to execute FFmpeg transcode ({}): {}", ffmpeg_bin, e))?;

    if !out.status.success() || !is_non_empty_file(output_mp4) {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(anyhow!(
            "FFmpeg failed to merge audio and video: {}",
            stderr.chars().take(400).collect::<String>()
        ));
    }

    Ok(())
}

/// Remux/transcode a single combined video file (e.g. `.mkv`/`.webm` or `.mp4` with Opus audio)
/// into a Windows-Media-Player-ready `.mp4` with AAC audio.
pub async fn ffmpeg_remux_to_windows_mp4(
    ffmpeg_bin: &str,
    ffprobe_bin: Option<&str>,
    input_file: &Path,
    output_mp4: &Path,
    probe: &MediaProbeInfo,
) -> Result<()> {
    let audio_ok = is_windows_friendly_acodec(probe.acodec.as_deref());

    if is_mp4_copyable_vcodec(probe.vcodec.as_deref()) {
        let mut cmd = Command::new(ffmpeg_bin);
        #[cfg(windows)]
        cmd.creation_flags(0x08000000);

        cmd.arg("-y")
            .arg("-i")
            .arg(input_file)
            .arg("-map")
            .arg("0:v:0")
            .arg("-map")
            .arg("0:a:0?")
            .arg("-c:v")
            .arg("copy");

        if audio_ok {
            cmd.arg("-c:a").arg("copy");
        } else {
            cmd.arg("-c:a").arg("aac").arg("-b:a").arg("192k");
        }

        cmd.arg("-movflags").arg("+faststart").arg(output_mp4);

        let out = cmd
            .output()
            .await
            .map_err(|e| anyhow!("Failed to execute FFmpeg remux ({}): {}", ffmpeg_bin, e))?;

        if out.status.success() && is_non_empty_file(output_mp4) {
            let check = probe_media_streams(output_mp4, ffprobe_bin).await;
            if check.has_video && (!probe.has_audio || check.has_audio) {
                return Ok(());
            }
        }
        let _ = std::fs::remove_file(output_mp4);
    }

    // Fallback: re-encode video to H.264 + AAC
    let mut cmd = Command::new(ffmpeg_bin);
    #[cfg(windows)]
    cmd.creation_flags(0x08000000);

    cmd.arg("-y")
        .arg("-i")
        .arg(input_file)
        .arg("-map")
        .arg("0:v:0")
        .arg("-map")
        .arg("0:a:0?")
        .arg("-c:v")
        .arg("libx264")
        .arg("-preset")
        .arg("veryfast")
        .arg("-crf")
        .arg("18")
        .arg("-pix_fmt")
        .arg("yuv420p")
        .arg("-c:a")
        .arg("aac")
        .arg("-b:a")
        .arg("192k")
        .arg("-movflags")
        .arg("+faststart")
        .arg(output_mp4);

    let out = cmd
        .output()
        .await
        .map_err(|e| anyhow!("Failed to execute FFmpeg transcode ({}): {}", ffmpeg_bin, e))?;

    if !out.status.success() || !is_non_empty_file(output_mp4) {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(anyhow!(
            "FFmpeg remux failed: {}",
            stderr.chars().take(400).collect::<String>()
        ));
    }

    Ok(())
}

fn is_non_empty_file(p: &Path) -> bool {
    p.is_file() && std::fs::metadata(p).map(|m| m.len() > 0).unwrap_or(false)
}

fn is_media_file(p: &Path) -> bool {
    if !is_non_empty_file(p) {
        return false;
    }
    let name = p
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_lowercase();
    if name.ends_with(".part")
        || name.contains(".part-")
        || name.ends_with(".ytdl")
        || name.ends_with(".tmp")
        || name.ends_with(".info.json")
        || name.starts_with("__sidm_final__")
    {
        return false;
    }
    let ext = p
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    matches!(
        ext.as_str(),
        "mp4" | "mkv" | "webm" | "mov" | "avi" | "flv" | "m4v" | "ts" | "3gp"
            | "m4a" | "mp3" | "opus" | "aac" | "ogg" | "flac" | "wav" | "weba"
    )
}

/// Remove only broken `.part` / `.part-Frag*` / `.ytdl` files from `work_dir` before a clean retry
/// (preserving any already-completed video or audio track).
fn clean_partial_fragments(work_dir: &Path) {
    if let Ok(entries) = std::fs::read_dir(work_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                let lower = name.to_lowercase();
                if lower.ends_with(".part")
                    || lower.contains(".part-")
                    || lower.ends_with(".ytdl")
                    || lower.ends_with(".tmp")
                {
                    let _ = std::fs::remove_file(&p);
                }
            }
        }
    }
}

fn list_work_media(work_dir: &Path) -> Vec<PathBuf> {
    let mut media_files: Vec<PathBuf> = std::fs::read_dir(work_dir)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| is_media_file(p))
        .collect();
    media_files.sort_by_key(|p| {
        std::cmp::Reverse(std::fs::metadata(p).map(|m| m.len()).unwrap_or(0))
    });
    media_files
}

fn pick_output_stem(
    file: &Path,
    extracted_title: Option<&str>,
    fallback_title: Option<&str>,
) -> String {
    if let Some(t) = extracted_title {
        let trimmed = t.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }

    let file_stem = file
        .file_stem()
        .and_then(|s| s.to_str())
        .map(strip_format_suffix)
        .unwrap_or_default();

    // Ignore our internal ASCII temp names ("media", "extra_video", "extra_audio")
    let lower = file_stem.to_lowercase();
    if !file_stem.is_empty()
        && lower != "media"
        && lower != "extra_video"
        && lower != "extra_audio"
        && !lower.starts_with("__sidm_")
    {
        return file_stem;
    }

    fallback_title
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && !s.starts_with("sidm_download_"))
        .unwrap_or_else(|| format!("sidm_video_{}", chrono::Utc::now().timestamp()))
}

/// Inspects ALL files produced inside the isolated `work_dir`, guarantees video & audio
/// are merged into a single Windows-compatible `.mp4` (or `.mp3` for audio-only),
/// and moves ONLY THAT ONE final file into `save_dir`.
///
/// Strict integrity rules:
/// - Separate unmerged video/audio files are NEVER moved to `save_dir`.
/// - For video requests (`!is_audio_only`), an audio-only file is NEVER accepted as a completed video!
/// - For video requests, a video-only file is ONLY accepted when `allow_silent_video` is true
///   (meaning `yt-dlp` succeeded AND source metadata confirms the video has no audio track).
pub async fn finalize_work_dir(
    work_dir: &Path,
    save_dir: &Path,
    is_audio_only: bool,
    ffmpeg_bin: Option<&str>,
    ffprobe_bin: Option<&str>,
    fallback_title: Option<&str>,
    allow_silent_video: bool,
) -> Result<String> {
    let media_files = list_work_media(work_dir);
    if media_files.is_empty() {
        return Err(anyhow!(
            "No downloaded media file was produced in work directory"
        ));
    }

    let meta = read_metadata_from_work_dir(work_dir);
    let extracted_title = meta.title.as_deref();

    // ── AUDIO-ONLY PATH ──────────────────────────────────────────────────────────
    if is_audio_only {
        let mp3_file = media_files.iter().find(|p| {
            p.extension()
                .and_then(|e| e.to_str())
                .map(|e| e.eq_ignore_ascii_case("mp3"))
                .unwrap_or(false)
        });

        let (final_src, final_stem, final_ext) = if let Some(mp3) = mp3_file {
            let stem = pick_output_stem(mp3, extracted_title, fallback_title);
            (mp3.clone(), stem, "mp3".to_string())
        } else {
            let src = &media_files[0];
            let stem = pick_output_stem(src, extracted_title, fallback_title);

            if let Some(ff) = ffmpeg_bin {
                let converted = work_dir.join("__sidm_final__.mp3");
                let mut cmd = Command::new(ff);
                #[cfg(windows)]
                cmd.creation_flags(0x08000000);
                cmd.arg("-y")
                    .arg("-i")
                    .arg(src)
                    .arg("-vn")
                    .arg("-c:a")
                    .arg("libmp3lame")
                    .arg("-b:a")
                    .arg("320k")
                    .arg(&converted);

                if let Ok(out) = cmd.output().await {
                    if out.status.success() && is_non_empty_file(&converted) {
                        (converted, stem, "mp3".to_string())
                    } else {
                        let ext = src
                            .extension()
                            .and_then(|e| e.to_str())
                            .unwrap_or("m4a")
                            .to_string();
                        (src.clone(), stem, ext)
                    }
                } else {
                    let ext = src
                        .extension()
                        .and_then(|e| e.to_str())
                        .unwrap_or("m4a")
                        .to_string();
                    (src.clone(), stem, ext)
                }
            } else {
                let ext = src
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("m4a")
                    .to_string();
                (src.clone(), stem, ext)
            }
        };

        let dest = unique_destination_path(save_dir, &final_stem, &final_ext);
        move_file_robust(&final_src, &dest).await?;
        return Ok(clean_path(&dest).to_string_lossy().to_string());
    }

    // ── VIDEO PATH: PROBE EVERY FILE IN ISOLATED WORK_DIR ────────────────────────
    let mut probed: Vec<(PathBuf, MediaProbeInfo)> = Vec::with_capacity(media_files.len());
    for f in &media_files {
        let info = probe_media_streams(f, ffprobe_bin).await;
        tracing::info!(
            "🔍 [SIDM Probe] {:?} -> video={} ({:?}), audio={} ({:?})",
            f.file_name().unwrap_or_default(),
            info.has_video,
            info.vcodec,
            info.has_audio,
            info.acodec
        );
        probed.push((f.clone(), info));
    }

    // CASE 1: Already-combined file (has BOTH video & audio)
    if let Some((muxed_file, muxed_info)) = probed
        .iter()
        .find(|(_, info)| info.has_video && info.has_audio)
    {
        let raw_stem = pick_output_stem(muxed_file, extracted_title, fallback_title);
        let is_mp4 = muxed_file
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("mp4"))
            .unwrap_or(false);
        let audio_windows_ok = is_windows_friendly_acodec(muxed_info.acodec.as_deref());

        let final_src = if is_mp4 && audio_windows_ok {
            muxed_file.clone()
        } else if let Some(ff) = ffmpeg_bin {
            tracing::info!(
                "🎬 [SIDM] Remuxing combined file to Windows-ready MP4+AAC (was ext={:?}, acodec={:?})",
                muxed_file.extension(),
                muxed_info.acodec
            );
            let remuxed = work_dir.join("__sidm_final__.mp4");
            match ffmpeg_remux_to_windows_mp4(ff, ffprobe_bin, muxed_file, &remuxed, muxed_info)
                .await
            {
                Ok(()) => remuxed,
                Err(e) => {
                    tracing::warn!("⚠️ Remux to MP4+AAC failed ({}), keeping merged file as-is", e);
                    muxed_file.clone()
                }
            }
        } else {
            muxed_file.clone()
        };

        let final_ext = final_src
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("mp4");
        let dest = unique_destination_path(save_dir, &raw_stem, final_ext);
        move_file_robust(&final_src, &dest).await?;
        tracing::info!("✅ [SIDM] Saved unified video: {}", dest.display());
        return Ok(clean_path(&dest).to_string_lossy().to_string());
    }

    // CASE 2: Separate video-only + audio-only tracks -> MANDATORY FFmpeg MERGE!
    let video_track = probed.iter().find(|(_, info)| info.has_video && !info.has_audio);
    let audio_track = probed.iter().find(|(_, info)| !info.has_video && info.has_audio);

    if let (Some((v_path, v_info)), Some((a_path, a_info))) = (video_track, audio_track) {
        let ff = ffmpeg_bin.ok_or_else(|| {
            anyhow!(
                "FFmpeg was not found, so separate video and audio streams could not be merged. Please reinstall SIDM."
            )
        })?;

        let raw_stem = pick_output_stem(v_path, extracted_title, fallback_title);
        let merged_temp = work_dir.join("__sidm_final__.mp4");
        tracing::info!(
            "🎬 [SIDM Guaranteed Merger] Muxing video ({:?}) + audio ({:?}) -> {:?}",
            v_path.file_name().unwrap_or_default(),
            a_path.file_name().unwrap_or_default(),
            merged_temp
        );

        ffmpeg_mux_streams(ff, ffprobe_bin, v_path, a_path, &merged_temp, v_info, a_info).await?;

        let dest = unique_destination_path(save_dir, &raw_stem, "mp4");
        move_file_robust(&merged_temp, &dest).await?;
        tracing::info!("✅ [SIDM Guaranteed Merger] Unified MP4 saved: {}", dest.display());
        return Ok(clean_path(&dest).to_string_lossy().to_string());
    }

    // CASE 3: Only a video-only track exists (NO audio)
    if let Some((single_file, single_info)) = video_track {
        // Reject silent video if source metadata says audio exists OR download was incomplete
        let source_truly_has_no_audio = meta.source_has_audio == Some(false);
        if !allow_silent_video && !source_truly_has_no_audio {
            return Err(anyhow!(
                "Audio stream failed to download — refused to save silent video without audio"
            ));
        }

        let raw_stem = pick_output_stem(single_file, extracted_title, fallback_title);
        let is_mp4 = single_file
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("mp4"))
            .unwrap_or(false);
        let final_src = if !is_mp4 {
            if let Some(ff) = ffmpeg_bin {
                let remuxed = work_dir.join("__sidm_final__.mp4");
                if ffmpeg_remux_to_windows_mp4(ff, ffprobe_bin, single_file, &remuxed, single_info)
                    .await
                    .is_ok()
                {
                    remuxed
                } else {
                    single_file.clone()
                }
            } else {
                single_file.clone()
            }
        } else {
            single_file.clone()
        };
        let ext = final_src.extension().and_then(|e| e.to_str()).unwrap_or("mp4");
        let dest = unique_destination_path(save_dir, &raw_stem, ext);
        move_file_robust(&final_src, &dest).await?;
        return Ok(clean_path(&dest).to_string_lossy().to_string());
    }

    // CASE 4: Only audio exists when user requested a VIDEO -> NEVER save audio-only!
    Err(anyhow!(
        "Video stream failed to download (only audio track was present) — download aborted"
    ))
}

/// Runs a single yt-dlp pass into `work_dir` with short pure-ASCII filenames.
/// Returns `(exit_success, stderr_lines, last_downloaded_bytes, last_total_bytes)`.
#[allow(clippy::too_many_arguments)]
async fn run_ytdlp_pass<F>(
    ytdlp_bin: &str,
    ffmpeg_loc_opt: Option<&str>,
    deno_bin_opt: Option<&str>,
    env_path: Option<&(OsString, OsString)>,
    url: &str,
    cookies: Option<&str>,
    format_arg: &str,
    is_audio_only: bool,
    output_template: &str,
    concurrent_fragments: u8,
    use_no_part: bool,
    write_info_json: bool,
    on_progress: &F,
) -> Result<(bool, Vec<String>, u64, Option<u64>)>
where
    F: Fn(u64, Option<u64>, u64, f32, Option<u64>, Vec<ChunkInfo>) + Send + Sync + 'static,
{
    let mut cmd = Command::new(ytdlp_bin);
    #[cfg(windows)]
    cmd.creation_flags(0x08000000);

    cmd.arg("-N")
        .arg(concurrent_fragments.to_string())
        .arg("--buffer-size")
        .arg("16M")
        .arg("--socket-timeout")
        .arg("30")
        .arg("--retries")
        .arg("15")
        .arg("--fragment-retries")
        .arg("15")
        .arg("--file-access-retries")
        .arg("15")
        .arg("--retry-sleep")
        .arg("linear=1::2")
        .arg("--retry-sleep")
        .arg("fragment:exp=1:15")
        .arg("--no-playlist")
        .arg("--newline")
        .arg("--progress")
        .arg("--windows-filenames")
        .arg("--ignore-config")
        .arg("--no-write-subs")
        .arg("--no-write-auto-subs")
        .arg("--no-embed-subs")
        .arg("--no-check-certificates")
        .arg("--no-keep-video")
        .arg("-o")
        .arg(output_template);

    if use_no_part {
        cmd.arg("--no-part");
    } else {
        cmd.arg("--continue");
    }

    if write_info_json {
        cmd.arg("--write-info-json");
    }

    if let Some(deno_path) = deno_bin_opt {
        cmd.arg("--js-runtimes")
            .arg(format!("deno:{}", deno_path));
    }

    if !url.contains("youtube.com") && !url.contains("youtu.be") {
        cmd.arg("--user-agent").arg(
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
        );
    }

    if let Some(ffmpeg_loc) = ffmpeg_loc_opt {
        cmd.arg("--ffmpeg-location").arg(ffmpeg_loc);
    }
    if let Some((k, v)) = env_path {
        cmd.env(k, v);
    }

    apply_cookies(&mut cmd, url, cookies);

    if is_audio_only {
        cmd.arg("-f")
            .arg(format_arg)
            .arg("-x")
            .arg("--audio-format")
            .arg("mp3")
            .arg("--audio-quality")
            .arg("0");
    } else {
        cmd.arg("-f")
            .arg(format_arg)
            .arg("--merge-output-format")
            .arg("mp4");
    }

    cmd.arg(url);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| anyhow!("Failed to start yt-dlp at '{}': {}", ytdlp_bin, e))?;

    let stdout = child.stdout.take().ok_or_else(|| anyhow!("No stdout"))?;
    let stderr = child.stderr.take().ok_or_else(|| anyhow!("No stderr"))?;

    let err_task = tokio::spawn(async move {
        let mut err_reader = BufReader::new(stderr).lines();
        let mut lines = Vec::new();
        while let Ok(Some(l)) = err_reader.next_line().await {
            if l.contains("ERROR:") || l.contains("WARNING:") {
                tracing::warn!("yt-dlp: {}", l);
            }
            lines.push(l);
        }
        lines
    });

    let mut reader = BufReader::new(stdout).lines();
    let mut stream_index: u8 = 0; // 1 = first stream (video), 2 = second stream (audio)
    let mut last_percent = 0.0f32;
    let mut last_downloaded = 0u64;
    let mut last_total: Option<u64> = None;

    while let Ok(Some(line)) = reader.next_line().await {
        if line.contains("[download] Destination:") {
            stream_index = stream_index.saturating_add(1);
            continue;
        }

        if line.contains("[Merger]") || line.contains("[ExtractAudio]") {
            on_progress(
                last_downloaded,
                last_total,
                0,
                95.0,
                Some(2),
                vec![ChunkInfo {
                    index: 0,
                    start_byte: 0,
                    end_byte: last_total.unwrap_or(100_000_000),
                    downloaded_bytes: last_downloaded,
                    active: true,
                }],
            );
            continue;
        }

        // Parse yt-dlp progress: "[download]  45.2% of ~120.50MiB at 12.35MiB/s ETA 00:05"
        if line.contains("[download]") && line.contains('%') {
            let parts: Vec<&str> = line.split_whitespace().collect();
            let mut raw_percent = 0.0f32;
            let mut speed = 0u64;
            let mut total_bytes: Option<u64> = None;
            let mut eta_seconds: Option<u64> = None;

            for (i, p) in parts.iter().enumerate() {
                if p.ends_with('%') {
                    if let Ok(val) = p.trim_end_matches('%').parse::<f32>() {
                        raw_percent = val;
                    }
                }
                if *p == "of" && i + 1 < parts.len() {
                    let size_token = parts[i + 1].trim_start_matches('~');
                    if let Some(bytes) = parse_size_to_bytes(size_token) {
                        total_bytes = Some(bytes);
                    }
                }
                if p.contains("/s") {
                    if let Some(parsed_speed) = parse_speed_token(p) {
                        speed = parsed_speed;
                    } else if i > 0 {
                        if let Ok(val) = parts[i - 1].parse::<f64>() {
                            speed = scale_speed_unit(val, p);
                        }
                    }
                }
                if *p == "ETA" && i + 1 < parts.len() {
                    eta_seconds = parse_eta_to_seconds(parts[i + 1]);
                }
            }

            // Monotonic progress across video (0-80%) + audio (80-94%) + merge (95-100%)
            let display_percent = if is_audio_only {
                (raw_percent * 0.94).min(94.0)
            } else if stream_index <= 1 {
                (raw_percent * 0.80).min(80.0)
            } else {
                (80.0 + raw_percent * 0.14).min(94.0)
            }
            .max(last_percent);

            let downloaded_bytes = if let Some(tot) = total_bytes {
                (tot as f64 * (raw_percent as f64 / 100.0)) as u64
            } else {
                (display_percent * 1024.0 * 1024.0) as u64
            };

            last_percent = display_percent;
            last_downloaded = downloaded_bytes;
            if total_bytes.is_some() {
                last_total = total_bytes;
            }

            on_progress(
                downloaded_bytes,
                total_bytes,
                speed,
                display_percent,
                eta_seconds,
                vec![ChunkInfo {
                    index: 0,
                    start_byte: 0,
                    end_byte: total_bytes.unwrap_or(100_000_000),
                    downloaded_bytes,
                    active: true,
                }],
            );
        }
    }

    let status = child.wait().await?;
    let err_lines = err_task.await.unwrap_or_default();
    Ok((status.success(), err_lines, last_downloaded, last_total))
}

/// Checks whether `work_dir` currently holds a complete playable result:
/// - For audio-only: at least 1 valid audio file
/// - For video: EITHER a combined video+audio file, OR both a video-only + audio-only pair
async fn work_dir_has_complete_streams(
    work_dir: &Path,
    is_audio_only: bool,
    ffprobe_bin: Option<&str>,
) -> (bool, bool, bool) {
    let files = list_work_media(work_dir);
    if files.is_empty() {
        return (false, false, false);
    }
    if is_audio_only {
        return (true, false, true);
    }

    let mut has_muxed = false;
    let mut has_video = false;
    let mut has_audio = false;
    for f in &files {
        let p = probe_media_streams(f, ffprobe_bin).await;
        if p.has_video && p.has_audio {
            has_muxed = true;
        }
        if p.has_video {
            has_video = true;
        }
        if p.has_audio {
            has_audio = true;
        }
    }
    let complete = has_muxed || (has_video && has_audio);
    (complete, has_video, has_audio)
}

impl MediaEngine {
    /// Fast playlist inspection (titles, IDs, thumbnails, durations) without downloading video payloads
    pub async fn inspect_playlist(url: &str, cookies: Option<&str>) -> Result<PlaylistInspectResult> {
        let bin = get_ytdlp_bin();
        let ffmpeg_bin_opt = get_ffmpeg_bin();
        let mut cmd = Command::new(&bin);
        #[cfg(windows)]
        cmd.creation_flags(0x08000000);

        cmd.arg("--ignore-config")
            .arg("--flat-playlist")
            .arg("-J")
            .arg("--no-warnings")
            .arg("--no-check-certificates");

        if let Some(ref ffmpeg_loc) = get_ffmpeg_location() {
            cmd.arg("--ffmpeg-location").arg(ffmpeg_loc);
        }
        if let Some(ref deno_path) = get_deno_bin() {
            cmd.arg("--js-runtimes").arg(format!("deno:{}", deno_path));
        }
        if let Some((k, v)) = build_env_with_bin_dirs(ffmpeg_bin_opt.as_deref(), &bin) {
            cmd.env(k, v);
        }

        apply_cookies(&mut cmd, url, cookies);
        cmd.arg(url);

        let output = cmd.output().await.map_err(|e| {
            anyhow!("Failed to run yt-dlp for playlist inspect ({}): {}", bin, e)
        })?;

        if !output.status.success() {
            let err_msg = String::from_utf8_lossy(&output.stderr);
            return Err(anyhow!("Playlist inspection failed: {}", err_msg));
        }

        let json_val: serde_json::Value = serde_json::from_slice(&output.stdout)?;

        let playlist_title = json_val
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or("Media Playlist")
            .to_string();

        let mut items = Vec::new();

        if let Some(entries) = json_val.get("entries").and_then(|v| v.as_array()) {
            for entry in entries {
                let id = entry
                    .get("id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                if id.is_empty() {
                    continue;
                }

                let title = entry
                    .get("title")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Untitled Video")
                    .to_string();

                let item_url = entry
                    .get("url")
                    .and_then(|v| v.as_str())
                    .map(|u| {
                        if u.starts_with("http") {
                            u.to_string()
                        } else {
                            format!("https://www.youtube.com/watch?v={}", id)
                        }
                    })
                    .unwrap_or_else(|| format!("https://www.youtube.com/watch?v={}", id));

                let duration_seconds = entry.get("duration").and_then(|v| v.as_u64());

                let thumbnail = entry
                    .get("thumbnail")
                    .and_then(|v| v.as_str())
                    .or_else(|| {
                        entry
                            .get("thumbnails")
                            .and_then(|t| t.as_array())
                            .and_then(|arr| arr.last())
                            .and_then(|th| th.get("url"))
                            .and_then(|u| u.as_str())
                    })
                    .map(|s| s.to_string());

                items.push(PlaylistItem {
                    id,
                    title,
                    url: item_url,
                    duration_seconds,
                    thumbnail,
                });
            }
        }

        let count = items.len();
        Ok(PlaylistInspectResult {
            title: playlist_title,
            count,
            items,
        })
    }

    /// Inspect media formats using bundled or system yt-dlp
    pub async fn inspect(url: &str, cookies: Option<&str>) -> Result<MediaInspectResult> {
        let bin = get_ytdlp_bin();
        let ffmpeg_bin_opt = get_ffmpeg_bin();
        let mut cmd = Command::new(&bin);
        #[cfg(windows)]
        cmd.creation_flags(0x08000000);

        cmd.arg("--ignore-config")
            .arg("--dump-single-json")
            .arg("--no-warnings")
            .arg("--no-playlist")
            .arg("--no-check-certificates");

        if let Some(ref ffmpeg_loc) = get_ffmpeg_location() {
            cmd.arg("--ffmpeg-location").arg(ffmpeg_loc);
        }
        if let Some(ref deno_path) = get_deno_bin() {
            cmd.arg("--js-runtimes").arg(format!("deno:{}", deno_path));
        }
        if let Some((k, v)) = build_env_with_bin_dirs(ffmpeg_bin_opt.as_deref(), &bin) {
            cmd.env(k, v);
        }

        apply_cookies(&mut cmd, url, cookies);
        cmd.arg(url);

        let output = cmd
            .output()
            .await
            .map_err(|e| anyhow!("Failed to run yt-dlp ({}). Error: {}", bin, e))?;

        if !output.status.success() {
            let err_msg = String::from_utf8_lossy(&output.stderr);
            return Err(anyhow!("Media inspection failed: {}", err_msg));
        }

        let json_val: serde_json::Value = serde_json::from_slice(&output.stdout)?;

        let title = json_val
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or("Unknown Title")
            .to_string();

        let uploader = json_val
            .get("uploader")
            .or_else(|| json_val.get("channel"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());

        let thumbnail = json_val
            .get("thumbnail")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());

        let duration_seconds = json_val.get("duration").and_then(|v| v.as_u64());

        let mut formats = Vec::new();

        if let Some(formats_arr) = json_val.get("formats").and_then(|v| v.as_array()) {
            for f in formats_arr {
                let format_id = f
                    .get("format_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let ext = f
                    .get("ext")
                    .and_then(|v| v.as_str())
                    .unwrap_or("mp4")
                    .to_string();
                let height = f.get("height").and_then(|v| v.as_u64());
                let fps = f.get("fps").and_then(|v| v.as_f64()).map(|f| f as f32);
                let filesize = f
                    .get("filesize")
                    .or_else(|| f.get("filesize_approx"))
                    .and_then(|v| v.as_u64());
                let vcodec = f.get("vcodec").and_then(|v| v.as_str()).unwrap_or("none");
                let acodec = f.get("acodec").and_then(|v| v.as_str()).unwrap_or("none");

                let has_video = vcodec != "none";
                let has_audio = acodec != "none";

                let resolution = height.map(|h| format!("{}p", h));

                let label = if has_video {
                    let h_label = match height {
                        Some(4320) => "8K Ultra HD".to_string(),
                        Some(2160) => "4K UHD".to_string(),
                        Some(1440) => "1440p 2K QHD".to_string(),
                        Some(1080) => "1080p Full HD".to_string(),
                        Some(720) => "720p HD".to_string(),
                        Some(480) => "480p SD".to_string(),
                        Some(360) => "360p".to_string(),
                        Some(h) => format!("{}p", h),
                        None => "Video".to_string(),
                    };
                    if let Some(f_rate) = fps {
                        if f_rate >= 50.0 {
                            format!("{} ({} FPS) [{}]", h_label, f_rate as u32, ext)
                        } else {
                            format!("{} [{}]", h_label, ext)
                        }
                    } else {
                        format!("{} [{}]", h_label, ext)
                    }
                } else if has_audio {
                    let abr = f.get("abr").and_then(|v| v.as_f64()).unwrap_or(128.0) as u32;
                    format!("Audio Only ({} kbps) [{}]", abr, ext)
                } else {
                    format!("Format {} [{}]", format_id, ext)
                };

                formats.push(MediaFormatOption {
                    format_id,
                    label,
                    ext,
                    resolution,
                    fps,
                    filesize_approx: filesize,
                    has_video,
                    has_audio,
                    direct_url: f
                        .get("url")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string()),
                });
            }
        }

        let mut smart_presets = vec![
            MediaFormatOption {
                format_id: "best_8k".to_string(),
                label: "🌟 Best Available Quality (Up to 8K Ultra HD)".to_string(),
                ext: "mp4".to_string(),
                resolution: Some("4320p".to_string()),
                fps: Some(60.0),
                filesize_approx: None,
                has_video: true,
                has_audio: true,
                direct_url: None,
            },
            MediaFormatOption {
                format_id: "best_1080p".to_string(),
                label: "🎬 1080p Full HD (Premiere Pro & DaVinci Ready)".to_string(),
                ext: "mp4".to_string(),
                resolution: Some("1080p".to_string()),
                fps: Some(60.0),
                filesize_approx: None,
                has_video: true,
                has_audio: true,
                direct_url: None,
            },
            MediaFormatOption {
                format_id: "best_720p".to_string(),
                label: "⚡ 720p HD (Fast & Compact)".to_string(),
                ext: "mp4".to_string(),
                resolution: Some("720p".to_string()),
                fps: None,
                filesize_approx: None,
                has_video: true,
                has_audio: true,
                direct_url: None,
            },
            MediaFormatOption {
                format_id: "best_audio".to_string(),
                label: "🎵 Audio Only (MP3 320kbps High Quality)".to_string(),
                ext: "mp3".to_string(),
                resolution: None,
                fps: None,
                filesize_approx: None,
                has_video: false,
                has_audio: true,
                direct_url: None,
            },
        ];

        smart_presets.extend(formats);

        Ok(MediaInspectResult {
            url: url.to_string(),
            title,
            uploader,
            thumbnail,
            duration_seconds,
            formats: smart_presets,
        })
    }

    /// Bulletproof Windows & Linux media downloader with:
    /// 1. Short OS `%TEMP%\sidm_<8chars>` work directory (avoids OneDrive/Defender locks
    ///    in `Documents` AND avoids Windows 260-char MAX_PATH errors!).
    /// 2. Fixed pure-ASCII temp filename (`media.%(ext)s`) + `--write-info-json` for exact
    ///    UTF-8 title extraction (eliminates blank/space/Unicode `.part-Frag` `[Errno 2]` bugs!).
    /// 3. 3-stage automatic mid-download recovery:
    ///    - Attempt 1: `-N 4 --continue` with 15 retries, backoff & 15 file-access retries
    ///    - Attempt 2: `-N 1 --continue` (sequential resume from exact fragment, zero thread races)
    ///    - Attempt 3: `-N 1 --no-part` (zero `.part-Frag` temp renames, immune to Windows locks)
    /// 4. Strict FFprobe + FFmpeg verification:
    ///    - Recovers missing audio OR missing video stream if only one track completed
    ///    - Guarantees unified Windows-ready MP4+AAC output
    ///    - Never leaves separate audio/video files or saves half-finished downloads!
    pub async fn download<F>(
        url: &str,
        save_path: &Path,
        format_id: Option<&str>,
        cookies: Option<&str>,
        on_progress: F,
    ) -> Result<String>
    where
        F: Fn(u64, Option<u64>, u64, f32, Option<u64>, Vec<ChunkInfo>) + Send + Sync + 'static,
    {
        let ytdlp_bin = get_ytdlp_bin();
        let ffmpeg_bin_opt = get_ffmpeg_bin();
        let ffprobe_bin_opt = get_ffprobe_bin();
        let deno_bin_opt = get_deno_bin();
        let ffmpeg_loc_opt = get_ffmpeg_location();
        let is_audio_only = format_id == Some("best_audio");

        tracing::info!("🔧 [SIDM Media] yt-dlp: {}", ytdlp_bin);
        tracing::info!("🔧 [SIDM Media] ffmpeg: {:?}", ffmpeg_bin_opt);
        tracing::info!("🔧 [SIDM Media] ffprobe: {:?}", ffprobe_bin_opt);
        tracing::info!("🔧 [SIDM Media] deno: {:?}", deno_bin_opt);

        let save_dir = save_path.parent().unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(save_dir)?;

        // Short isolated work directory in OS temp dir (e.g. C:\Users\<U>\AppData\Local\Temp\sidm_a1b2c3d4)
        // NEVER inside Documents (avoids OneDrive & Controlled Folder Access locks) and stays < 75 chars!
        let short_id = &uuid::Uuid::new_v4().simple().to_string()[..8];
        let work_dir = clean_path(&std::env::temp_dir().join(format!("sidm_{}", short_id)));
        std::fs::create_dir_all(&work_dir)?;
        let _guard = WorkDirGuard(work_dir.clone());

        let has_ffmpeg = ffmpeg_bin_opt.is_some();
        let format_arg = match format_id.unwrap_or("best_1080p") {
            "best_audio" => "bestaudio/best".to_string(),
            "best_8k" => {
                if has_ffmpeg {
                    "bestvideo+bestaudio[ext=m4a]/bestvideo+bestaudio/best".to_string()
                } else {
                    "best[ext=mp4]/best".to_string()
                }
            }
            "best_1080p" => {
                if has_ffmpeg {
                    "bestvideo[height<=?1080][vcodec^=avc1]+bestaudio[ext=m4a]/bestvideo[height<=?1080][ext=mp4]+bestaudio[ext=m4a]/bestvideo[height<=?1080]+bestaudio/best[height<=?1080]/best".to_string()
                } else {
                    "best[height<=?1080][ext=mp4]/best[height<=?1080]/best".to_string()
                }
            }
            "best_720p" => {
                if has_ffmpeg {
                    "bestvideo[height<=?720][vcodec^=avc1]+bestaudio[ext=m4a]/bestvideo[height<=?720][ext=mp4]+bestaudio[ext=m4a]/bestvideo[height<=?720]+bestaudio/best[height<=?720]/best".to_string()
                } else {
                    "best[height<=?720][ext=mp4]/best[height<=?720]/best".to_string()
                }
            }
            custom => {
                if !has_ffmpeg || custom.contains('+') || custom.contains('/') {
                    custom.to_string()
                } else {
                    format!(
                        "{}+bestaudio[ext=m4a]/{}+bestaudio/{}/best",
                        custom, custom, custom
                    )
                }
            }
        };

        // Pure-ASCII 13-char template: eliminates Windows MAX_PATH, Unicode, leading-space, & Frag [Errno 2] bugs!
        let output_template = work_dir.join("media.%(ext)s").to_string_lossy().to_string();
        let env_path = build_env_with_bin_dirs(ffmpeg_bin_opt.as_deref(), &ytdlp_bin);

        // ── 3-STAGE AUTOMATIC RECOVERY LOOP ──────────────────────────────────────
        // Attempt 1: -N 4 --continue (fast parallel fragments without Windows thread races)
        // Attempt 2: -N 1 --continue (sequential resume from exact fragment if dropped mid-download)
        // Attempt 3: -N 1 --no-part  (clean direct write, zero .part-Frag files, immune to Errno 2)
        let stages: &[(u8, bool, &str)] = &[
            (4, false, "Turbo (-N 4)"),
            (1, false, "Resume (-N 1 --continue)"),
            (1, true, "Safe Direct (-N 1 --no-part)"),
        ];

        let mut last_success = false;
        let mut last_err_lines: Vec<String> = Vec::new();
        let mut last_downloaded = 0u64;
        let mut last_total: Option<u64> = None;

        for (idx, &(threads, no_part, label)) in stages.iter().enumerate() {
            if idx > 0 {
                tracing::warn!(
                    "🔄 [SIDM Recovery] Attempt {} failed; retrying with {}...",
                    idx,
                    label
                );
                if no_part {
                    clean_partial_fragments(&work_dir);
                }
                tokio::time::sleep(tokio::time::Duration::from_secs(2)).await;
            }

            // On final stage, if zero files were produced so far, widen format selector to universal fallback
            let effective_format: &str = if idx == stages.len() - 1 && list_work_media(&work_dir).is_empty() {
                if is_audio_only {
                    "ba/b"
                } else if has_ffmpeg {
                    "bv*+ba/b"
                } else {
                    "b"
                }
            } else {
                &format_arg
            };

            let (ok, err_lines, dl_bytes, tot_bytes) = run_ytdlp_pass(
                &ytdlp_bin,
                ffmpeg_loc_opt.as_deref(),
                deno_bin_opt.as_deref(),
                env_path.as_ref(),
                url,
                cookies,
                effective_format,
                is_audio_only,
                &output_template,
                threads,
                no_part,
                true,
                &on_progress,
            )
            .await?;

            last_success = ok;
            last_err_lines = err_lines;
            last_downloaded = dl_bytes.max(last_downloaded);
            if tot_bytes.is_some() {
                last_total = tot_bytes;
            }

            let (complete, _, _) =
                work_dir_has_complete_streams(&work_dir, is_audio_only, ffprobe_bin_opt.as_deref())
                    .await;
            if ok || complete {
                break;
            }
        }

        // ── MISSING-TRACK RECOVERY (if only video OR only audio finished) ────────
        if !is_audio_only && has_ffmpeg {
            let (complete, has_video, has_audio) =
                work_dir_has_complete_streams(&work_dir, false, ffprobe_bin_opt.as_deref()).await;

            if !complete && has_video && !has_audio {
                let meta = read_metadata_from_work_dir(&work_dir);
                if meta.source_has_audio != Some(false) {
                    tracing::warn!("⚠️ [SIDM Recovery] Video present without audio; fetching audio track cleanly...");
                    let audio_tmpl = work_dir
                        .join("extra_audio.%(ext)s")
                        .to_string_lossy()
                        .to_string();
                    let _ = run_ytdlp_pass(
                        &ytdlp_bin,
                        ffmpeg_loc_opt.as_deref(),
                        deno_bin_opt.as_deref(),
                        env_path.as_ref(),
                        url,
                        cookies,
                        "bestaudio[ext=m4a]/bestaudio",
                        false,
                        &audio_tmpl,
                        1,
                        true,
                        false,
                        &on_progress,
                    )
                    .await;
                }
            } else if !complete && !has_video && has_audio {
                tracing::warn!("⚠️ [SIDM Recovery] Audio present without video; fetching video track cleanly...");
                let video_only_fmt = match format_id.unwrap_or("best_1080p") {
                    "best_8k" => "bestvideo/best",
                    "best_720p" => "bestvideo[height<=?720][vcodec^=avc1]/bestvideo[height<=?720]/best[height<=?720]/best",
                    _ => "bestvideo[height<=?1080][vcodec^=avc1]/bestvideo[height<=?1080]/best[height<=?1080]/best",
                };
                let video_tmpl = work_dir
                    .join("extra_video.%(ext)s")
                    .to_string_lossy()
                    .to_string();
                let _ = run_ytdlp_pass(
                    &ytdlp_bin,
                    ffmpeg_loc_opt.as_deref(),
                    deno_bin_opt.as_deref(),
                    env_path.as_ref(),
                    url,
                    cookies,
                    video_only_fmt,
                    false,
                    &video_tmpl,
                    1,
                    true,
                    false,
                    &on_progress,
                )
                .await;
            }
        }

        // Notify UI we're finalizing/merging
        on_progress(
            last_downloaded,
            last_total,
            0,
            96.0,
            Some(1),
            vec![ChunkInfo {
                index: 0,
                start_byte: 0,
                end_byte: last_total.unwrap_or(100_000_000),
                downloaded_bytes: last_downloaded,
                active: true,
            }],
        );

        let fallback_stem = save_path
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty());

        // Only allow a silent video-only file if yt-dlp itself succeeded cleanly AND source truly has no audio
        let meta = read_metadata_from_work_dir(&work_dir);
        let allow_silent = last_success && meta.source_has_audio == Some(false);

        match finalize_work_dir(
            &work_dir,
            save_dir,
            is_audio_only,
            ffmpeg_bin_opt.as_deref(),
            ffprobe_bin_opt.as_deref(),
            fallback_stem,
            allow_silent,
        )
        .await
        {
            Ok(final_filepath) => {
                let final_size = std::fs::metadata(&final_filepath)
                    .map(|m| m.len())
                    .unwrap_or(last_downloaded);
                on_progress(
                    final_size,
                    Some(final_size),
                    0,
                    100.0,
                    Some(0),
                    vec![ChunkInfo {
                        index: 0,
                        start_byte: 0,
                        end_byte: final_size,
                        downloaded_bytes: final_size,
                        active: false,
                    }],
                );
                Ok(final_filepath)
            }
            Err(finalize_err) => {
                let ytdlp_err = last_err_lines
                    .iter()
                    .filter(|l| l.contains("ERROR:") || l.contains("error:"))
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(" | ");

                if !ytdlp_err.is_empty() {
                    Err(anyhow!("Media download failed: {}", ytdlp_err))
                } else {
                    let tail_err = last_err_lines
                        .into_iter()
                        .filter(|l| !l.trim().is_empty())
                        .rev()
                        .take(3)
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                        .collect::<Vec<_>>()
                        .join(" | ");
                    if !tail_err.is_empty() {
                        Err(anyhow!("Media download failed: {}", tail_err))
                    } else {
                        Err(finalize_err)
                    }
                }
            }
        }
    }
}

fn scale_speed_unit(val: f64, unit_str: &str) -> u64 {
    if unit_str.starts_with("GiB") || unit_str.starts_with("GB") {
        (val * 1024.0 * 1024.0 * 1024.0) as u64
    } else if unit_str.starts_with("MiB") || unit_str.starts_with("MB") {
        (val * 1024.0 * 1024.0) as u64
    } else if unit_str.starts_with("KiB") || unit_str.starts_with("KB") {
        (val * 1024.0) as u64
    } else {
        val as u64
    }
}

fn parse_speed_token(token: &str) -> Option<u64> {
    let trimmed = token.trim().trim_end_matches("/s");
    let num_end = trimmed
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(trimmed.len());
    if num_end == 0 {
        return None;
    }
    let val = trimmed[..num_end].parse::<f64>().ok()?;
    let unit = &trimmed[num_end..];
    Some(scale_speed_unit(val, unit))
}

fn parse_size_to_bytes(s: &str) -> Option<u64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }

    let (num_part, unit) = if let Some(n) = s.strip_suffix("GiB") {
        (n, 1024.0 * 1024.0 * 1024.0)
    } else if let Some(n) = s.strip_suffix("GB") {
        (n, 1000.0 * 1000.0 * 1000.0)
    } else if let Some(n) = s.strip_suffix("MiB") {
        (n, 1024.0 * 1024.0)
    } else if let Some(n) = s.strip_suffix("MB") {
        (n, 1000.0 * 1000.0)
    } else if let Some(n) = s.strip_suffix("KiB") {
        (n, 1024.0)
    } else if let Some(n) = s.strip_suffix("KB") {
        (n, 1000.0)
    } else if let Some(n) = s.strip_suffix('B') {
        (n, 1.0)
    } else {
        (s, 1024.0 * 1024.0)
    };

    num_part.trim().parse::<f64>().ok().map(|n| (n * unit) as u64)
}

fn parse_eta_to_seconds(s: &str) -> Option<u64> {
    let parts: Vec<&str> = s.split(':').collect();
    match parts.len() {
        2 => {
            let m = parts[0].parse::<u64>().ok()?;
            let sec = parts[1].parse::<u64>().ok()?;
            Some(m * 60 + sec)
        }
        3 => {
            let h = parts[0].parse::<u64>().ok()?;
            let m = parts[1].parse::<u64>().ok()?;
            let sec = parts[2].parse::<u64>().ok()?;
            Some(h * 3600 + m * 60 + sec)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_strip_unc_prefix() {
        assert_eq!(
            strip_unc_prefix(r"\\?\C:\Users\User\AppData\Local\Programs\SIDM\bin"),
            r"C:\Users\User\AppData\Local\Programs\SIDM\bin"
        );
        assert_eq!(
            strip_unc_prefix(r"\\?\UNC\server\share\file.mp4"),
            r"\\server\share\file.mp4"
        );
        assert_eq!(strip_unc_prefix("/usr/bin/ffmpeg"), "/usr/bin/ffmpeg");
    }

    #[test]
    fn test_sanitize_and_strip_format_suffix() {
        assert_eq!(strip_format_suffix("My Video.f137"), "My Video");
        assert_eq!(strip_format_suffix("My Video.f251-drc"), "My Video");
        assert_eq!(strip_format_suffix("My.Video.2026"), "My.Video.2026");
        assert_eq!(
            sanitize_filename_stem("  Hello:   World? <Test> ... "),
            "Hello_ World_ _Test_"
        );
        assert_eq!(sanitize_filename_stem("CON"), "CON_video");
        // Blank/space-only title MUST never return a space
        assert!(sanitize_filename_stem("   ...  ").starts_with("sidm_video_"));
        // Very long title capped at <= 100 chars for Windows MAX_PATH safety
        let long_title = "A".repeat(220);
        assert!(sanitize_filename_stem(&long_title).chars().count() <= 100);
    }

    #[test]
    fn test_parse_size_speed_eta() {
        assert_eq!(parse_size_to_bytes("100MiB"), Some(104_857_600));
        assert_eq!(parse_size_to_bytes("1.5GiB"), Some(1_610_612_736));
        assert_eq!(parse_speed_token("12.5MiB/s"), Some(13_107_200));
        assert_eq!(parse_eta_to_seconds("01:30"), Some(90));
        assert_eq!(parse_eta_to_seconds("01:00:00"), Some(3600));
    }

    #[test]
    fn test_ffmpeg_discovery() {
        let bin = get_ffmpeg_bin();
        println!("Discovered FFmpeg binary: {:?}", bin);
        if let Some(b) = bin {
            assert!(!b.starts_with(r"\\?\"));
            let dir = get_ffmpeg_dir();
            assert!(dir.is_some());
            assert!(!dir.unwrap().starts_with(r"\\?\"));
        }
    }

    /// Real end-to-end FFmpeg + FFprobe integration test (runs on both Linux and Windows CI!):
    /// Verifies:
    ///   1. ASCII temp `media.f137.mp4` + `media.f140.m4a` + `media.info.json` title -> unified MP4
    ///   2. Facebook separate `.f1111.mp4` (video) + `.f2222.mp4` (audio) -> unified MP4
    ///   3. Combined `.mkv` (H.264 + Opus) -> Windows-native MP4+AAC
    ///   4. Duplicate filename collision + Opus audio -> `Title (1).mp4` with AAC
    ///   5. MP4 with Opus audio -> remuxed to MP4+AAC
    ///   6. Audio-only `.webm` -> `.mp3`
    ///   7. Strict rejection: video-only (when audio missing) & audio-only (for video request) are REJECTED!
    #[tokio::test]
    async fn test_guaranteed_merge_all_scenarios() {
        let Some(ffmpeg_bin) = get_ffmpeg_bin() else {
            eprintln!("Skipping FFmpeg integration test: ffmpeg not installed in environment");
            return;
        };
        let ffprobe_bin = get_ffprobe_bin();

        let base_tmp = std::env::temp_dir().join(format!(
            "sidm_test_{}",
            &uuid::Uuid::new_v4().simple().to_string()[..8]
        ));
        std::fs::create_dir_all(&base_tmp).unwrap();

        async fn run_ff(ff: &str, args: &[&str]) {
            let mut cmd = Command::new(ff);
            #[cfg(windows)]
            cmd.creation_flags(0x08000000);
            let out = cmd.args(args).output().await.expect("ffmpeg exec");
            assert!(
                out.status.success(),
                "ffmpeg {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        }

        // ── Scenario 1: Short ASCII temp files + media.info.json real title ──────
        {
            let save_dir = base_tmp.join("sc1_save");
            let work_dir = base_tmp.join("sc1_work");
            std::fs::create_dir_all(&save_dir).unwrap();
            std::fs::create_dir_all(&work_dir).unwrap();

            std::fs::write(
                work_dir.join("media.info.json"),
                r#"{"title": "  My Awesome Video: Part 1?  ", "formats": [{"acodec": "mp4a.40.2"}]}"#,
            )
            .unwrap();

            let v_path = work_dir.join("media.f137.mp4");
            let a_path = work_dir.join("media.f140.m4a");
            run_ff(
                &ffmpeg_bin,
                &[
                    "-y", "-f", "lavfi", "-i", "color=c=blue:s=320x240:d=1",
                    "-c:v", "libx264", "-pix_fmt", "yuv420p",
                    v_path.to_str().unwrap(),
                ],
            )
            .await;
            run_ff(
                &ffmpeg_bin,
                &[
                    "-y", "-f", "lavfi", "-i", "sine=frequency=440:duration=1",
                    "-c:a", "aac", "-b:a", "128k",
                    a_path.to_str().unwrap(),
                ],
            )
            .await;

            let result = finalize_work_dir(
                &work_dir,
                &save_dir,
                false,
                Some(&ffmpeg_bin),
                ffprobe_bin.as_deref(),
                Some("fallback"),
                false,
            )
            .await
            .expect("Scenario 1 merge must succeed");

            drop(WorkDirGuard(work_dir.clone()));
            assert!(!work_dir.exists(), "work_dir must be removed");

            let saved_files: Vec<_> = std::fs::read_dir(&save_dir)
                .unwrap()
                .flatten()
                .map(|e| e.path())
                .collect();
            assert_eq!(saved_files.len(), 1, "EXACTLY 1 file must exist in save_dir");
            assert!(
                result.ends_with("My Awesome Video_ Part 1_.mp4"),
                "Unexpected filename: {}",
                result
            );

            let probe = probe_media_streams(Path::new(&result), ffprobe_bin.as_deref()).await;
            assert!(probe.has_video && probe.has_audio);
            assert_eq!(probe.acodec.as_deref(), Some("aac"));
        }

        // ── Scenario 2: Facebook separate .f1111.mp4 (video) + .f2222.mp4 (audio) ─
        {
            let save_dir = base_tmp.join("sc2_save");
            let work_dir = base_tmp.join("sc2_work");
            std::fs::create_dir_all(&save_dir).unwrap();
            std::fs::create_dir_all(&work_dir).unwrap();

            let v_path = work_dir.join("FB Reel.f1111.mp4");
            let a_path = work_dir.join("FB Reel.f2222.mp4");
            run_ff(
                &ffmpeg_bin,
                &[
                    "-y", "-f", "lavfi", "-i", "color=c=red:s=320x240:d=1",
                    "-c:v", "libx264", "-pix_fmt", "yuv420p",
                    v_path.to_str().unwrap(),
                ],
            )
            .await;
            run_ff(
                &ffmpeg_bin,
                &[
                    "-y", "-f", "lavfi", "-i", "sine=frequency=520:duration=1",
                    "-c:a", "aac",
                    a_path.to_str().unwrap(),
                ],
            )
            .await;

            let result = finalize_work_dir(
                &work_dir,
                &save_dir,
                false,
                Some(&ffmpeg_bin),
                ffprobe_bin.as_deref(),
                None,
                false,
            )
            .await
            .expect("Scenario 2 Facebook .mp4+.mp4 merge must succeed");

            drop(WorkDirGuard(work_dir));
            let saved_files: Vec<_> = std::fs::read_dir(&save_dir)
                .unwrap()
                .flatten()
                .map(|e| e.path())
                .collect();
            assert_eq!(saved_files.len(), 1, "EXACTLY 1 file must exist in save_dir");
            let probe = probe_media_streams(Path::new(&result), ffprobe_bin.as_deref()).await;
            assert!(probe.has_video && probe.has_audio);
        }

        // ── Scenario 3: Combined .mkv (H.264 + Opus) -> Windows MP4+AAC ──────────
        {
            let save_dir = base_tmp.join("sc3_save");
            let work_dir = base_tmp.join("sc3_work");
            std::fs::create_dir_all(&save_dir).unwrap();
            std::fs::create_dir_all(&work_dir).unwrap();

            let combined = work_dir.join("MergedMKV.mkv");
            run_ff(
                &ffmpeg_bin,
                &[
                    "-y",
                    "-f", "lavfi", "-i", "color=c=green:s=320x240:d=1",
                    "-f", "lavfi", "-i", "sine=frequency=660:duration=1",
                    "-c:v", "libx264", "-pix_fmt", "yuv420p",
                    "-c:a", "libopus",
                    combined.to_str().unwrap(),
                ],
            )
            .await;

            let result = finalize_work_dir(
                &work_dir,
                &save_dir,
                false,
                Some(&ffmpeg_bin),
                ffprobe_bin.as_deref(),
                None,
                false,
            )
            .await
            .expect("Scenario 3 MKV+Opus remux to MP4+AAC must succeed");

            drop(WorkDirGuard(work_dir));
            assert!(result.ends_with("MergedMKV.mp4"), "Should convert to .mp4: {}", result);
            let probe = probe_media_streams(Path::new(&result), ffprobe_bin.as_deref()).await;
            assert!(probe.has_video && probe.has_audio);
            assert_eq!(probe.acodec.as_deref(), Some("aac"));
        }

        // ── Scenario 4: Collision-safe naming + Opus merge ───────────────────────
        {
            let save_dir = base_tmp.join("sc4_save");
            let work_dir = base_tmp.join("sc4_work");
            std::fs::create_dir_all(&save_dir).unwrap();
            std::fs::create_dir_all(&work_dir).unwrap();
            std::fs::write(save_dir.join("Duplicate Video.mp4"), b"existing").unwrap();

            let v_path = work_dir.join("Duplicate Video.f137.mp4");
            let a_path = work_dir.join("Duplicate Video.f251.webm");
            run_ff(
                &ffmpeg_bin,
                &[
                    "-y", "-f", "lavfi", "-i", "color=c=yellow:s=320x240:d=1",
                    "-c:v", "libx264", "-pix_fmt", "yuv420p",
                    v_path.to_str().unwrap(),
                ],
            )
            .await;
            run_ff(
                &ffmpeg_bin,
                &[
                    "-y", "-f", "lavfi", "-i", "sine=frequency=440:duration=1",
                    "-c:a", "libopus",
                    a_path.to_str().unwrap(),
                ],
            )
            .await;

            let result = finalize_work_dir(
                &work_dir,
                &save_dir,
                false,
                Some(&ffmpeg_bin),
                ffprobe_bin.as_deref(),
                None,
                false,
            )
            .await
            .expect("Scenario 4 collision + Opus merge must succeed");

            drop(WorkDirGuard(work_dir));
            assert!(
                result.ends_with("Duplicate Video (1).mp4"),
                "Expected collision-safe name, got: {}",
                result
            );
            let probe = probe_media_streams(Path::new(&result), ffprobe_bin.as_deref()).await;
            assert!(probe.has_video && probe.has_audio);
            assert_eq!(probe.acodec.as_deref(), Some("aac"));
        }

        // ── Scenario 5: MP4 with Opus audio -> remuxed to Windows-native MP4+AAC ─
        {
            let save_dir = base_tmp.join("sc5_save");
            let work_dir = base_tmp.join("sc5_work");
            std::fs::create_dir_all(&save_dir).unwrap();
            std::fs::create_dir_all(&work_dir).unwrap();

            let mp4_opus = work_dir.join("OpusInMp4.mp4");
            run_ff(
                &ffmpeg_bin,
                &[
                    "-y",
                    "-f", "lavfi", "-i", "color=c=purple:s=320x240:d=1",
                    "-f", "lavfi", "-i", "sine=frequency=500:duration=1",
                    "-c:v", "libx264", "-pix_fmt", "yuv420p",
                    "-c:a", "libopus",
                    "-strict", "-2",
                    mp4_opus.to_str().unwrap(),
                ],
            )
            .await;

            let result = finalize_work_dir(
                &work_dir,
                &save_dir,
                false,
                Some(&ffmpeg_bin),
                ffprobe_bin.as_deref(),
                None,
                false,
            )
            .await
            .expect("Scenario 5 MP4+Opus remux must succeed");

            drop(WorkDirGuard(work_dir));
            let probe = probe_media_streams(Path::new(&result), ffprobe_bin.as_deref()).await;
            assert!(probe.has_video && probe.has_audio);
            assert_eq!(probe.acodec.as_deref(), Some("aac"));
        }

        // ── Scenario 6: Audio-only .webm -> converted cleanly to .mp3 ───────────
        {
            let save_dir = base_tmp.join("sc6_save");
            let work_dir = base_tmp.join("sc6_work");
            std::fs::create_dir_all(&save_dir).unwrap();
            std::fs::create_dir_all(&work_dir).unwrap();

            let webm_audio = work_dir.join("Cool Track.f251.webm");
            run_ff(
                &ffmpeg_bin,
                &[
                    "-y", "-f", "lavfi", "-i", "sine=frequency=440:duration=1",
                    "-c:a", "libopus",
                    webm_audio.to_str().unwrap(),
                ],
            )
            .await;

            let result = finalize_work_dir(
                &work_dir,
                &save_dir,
                true,
                Some(&ffmpeg_bin),
                ffprobe_bin.as_deref(),
                None,
                false,
            )
            .await
            .expect("Scenario 6 audio-only MP3 conversion must succeed");

            drop(WorkDirGuard(work_dir));
            assert!(result.ends_with("Cool Track.mp3"), "Expected .mp3: {}", result);
            let probe = probe_media_streams(Path::new(&result), ffprobe_bin.as_deref()).await;
            assert!(!probe.has_video && probe.has_audio);
        }

        // ── Scenario 7: Strict rejection of incomplete half-downloads ────────────
        {
            // 7a: Video-only when audio failed (allow_silent_video = false) -> MUST FAIL!
            let save_dir = base_tmp.join("sc7a_save");
            let work_dir = base_tmp.join("sc7a_work");
            std::fs::create_dir_all(&save_dir).unwrap();
            std::fs::create_dir_all(&work_dir).unwrap();

            let v_only = work_dir.join("media.f137.mp4");
            run_ff(
                &ffmpeg_bin,
                &[
                    "-y", "-f", "lavfi", "-i", "color=c=black:s=160x120:d=1",
                    "-c:v", "libx264", "-pix_fmt", "yuv420p",
                    v_only.to_str().unwrap(),
                ],
            )
            .await;

            let err = finalize_work_dir(
                &work_dir,
                &save_dir,
                false,
                Some(&ffmpeg_bin),
                ffprobe_bin.as_deref(),
                None,
                false,
            )
            .await;
            assert!(err.is_err(), "Silent video without audio MUST be rejected when allow_silent=false");
            assert_eq!(std::fs::read_dir(&save_dir).unwrap().count(), 0, "No broken file in save_dir");

            // 7b: Audio-only when user requested VIDEO -> MUST FAIL!
            let save_dir_b = base_tmp.join("sc7b_save");
            let work_dir_b = base_tmp.join("sc7b_work");
            std::fs::create_dir_all(&save_dir_b).unwrap();
            std::fs::create_dir_all(&work_dir_b).unwrap();

            let a_only = work_dir_b.join("media.f140.m4a");
            run_ff(
                &ffmpeg_bin,
                &[
                    "-y", "-f", "lavfi", "-i", "sine=frequency=440:duration=1",
                    "-c:a", "aac",
                    a_only.to_str().unwrap(),
                ],
            )
            .await;

            let err_b = finalize_work_dir(
                &work_dir_b,
                &save_dir_b,
                false,
                Some(&ffmpeg_bin),
                ffprobe_bin.as_deref(),
                None,
                false,
            )
            .await;
            assert!(err_b.is_err(), "Audio-only MUST be rejected when user requested a video");
            assert_eq!(std::fs::read_dir(&save_dir_b).unwrap().count(), 0, "No audio-only file in save_dir");
        }

        let _ = std::fs::remove_dir_all(&base_tmp);
    }
}

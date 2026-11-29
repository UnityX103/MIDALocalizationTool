#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod package;
mod workload;
mod workspace;
mod media;
mod updater;
mod import_progress;
mod translation_json;
mod excel_export;
mod diagnostics;
mod feedback;

use serde_json::{json, Value};
use media::recording_library;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{Emitter, Manager};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons};

#[derive(Default)]
struct NativeState {
    dropped_paths: Mutex<Vec<PathBuf>>,
    allow_exit: AtomicBool,
    workspace_lock: Mutex<()>,
    cache_epoch: AtomicU64,
    media_import: Mutex<Option<media::StagedImport>>,
    import_job: Mutex<Option<Arc<import_progress::ImportProgress>>>,
    media_urls: Mutex<HashMap<String, (PathBuf, PathBuf)>>,
}

fn space_root(app: &tauri::AppHandle, space_id: Option<&str>) -> Result<PathBuf, String> {
    let root = app.path().app_data_dir().map_err(|error| error.to_string())?;
    match space_id.filter(|value| !value.is_empty()) {
        None => Ok(root),
        Some(identifier) => {
            if !valid_space(identifier) { return Err("语言空间标识无效".into()); }
            let scoped = root.join("spaces").join(identifier);
            media::safe_path(&scoped)?;
            Ok(scoped)
        }
    }
}

fn valid_space(value: &str) -> bool {
    !value.is_empty() && value.len() <= 32 && value.as_bytes()[0].is_ascii_lowercase()
        && value.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_' || byte == b'-')
}

#[tauri::command]
async fn workspace_spaces(app: tauri::AppHandle, operation_id: Option<String>) -> Result<Vec<String>, String> {
    crate::diagnostics::logged("workspace_spaces", operation_id, async {
    let directory = space_root(&app, None)?.join("spaces");
    media::safe_path(&directory)?;
    if !directory.exists() { return Ok(Vec::new()); }
    let mut spaces = Vec::new();
    for entry in std::fs::read_dir(directory).map_err(|error| error.to_string())? {
        let entry = entry.map_err(|error| error.to_string())?;
        let name = entry.file_name().to_string_lossy().to_string();
        if valid_space(&name) && entry.file_type().map_err(|error| error.to_string())?.is_dir() { spaces.push(name); }
    }
    spaces.sort();
    Ok(spaces)

    }).await
}

fn read_selected(app: &tauri::AppHandle, path: PathBuf, space_id: Option<&str>, job: &import_progress::ImportProgress) -> Result<Value, String> {
    if path.extension().and_then(|value| value.to_str()).map(|value| value.eq_ignore_ascii_case("zip")) != Some(true) {
        return Err("请选择本地化 ZIP 压缩包".into());
    }
    let state = app.state::<NativeState>();
    let mut pending = state.media_import.try_lock().map_err(|_| "另一个导入正在进行")?;
    if pending.is_some() { return Err("请先确认或取消当前导入".into()); }
    let root = space_root(app, space_id)?;
    let mut stage = media::new_stage(&root)?;
    let mut result = match package::read_package(&path, &mut stage, &mut |fraction, phase| job.report(app, fraction, phase)) {
        Ok(result) => result,
        Err(error) => { let _ = media::discard(&stage); return Err(error); }
    };
    if let Err(error) = job.report(app, 1.0, "校验完成") { let _ = media::discard(&stage); return Err(error); }
    result["fileName"] = json!(path.file_name().unwrap_or_default().to_string_lossy());
    *pending = Some(stage);
    Ok(result)
}

#[tauri::command]
async fn begin_package_import(app: tauri::AppHandle, operation_id: Option<String>) -> Result<String, String> {
    crate::diagnostics::logged("begin_package_import", operation_id, async {
    let state = app.state::<NativeState>();
    let mut active = state.import_job.lock().map_err(|error| error.to_string())?;
    if active.is_some() { return Err("另一个导入正在进行".into()); }
    let job = Arc::new(import_progress::ImportProgress::new());
    let id = job.id.clone();
    *active = Some(job);
    Ok(id)

    }).await
}

#[tauri::command]
async fn cancel_package_import(app: tauri::AppHandle, request_id: String, operation_id: Option<String>) -> Result<(), String> {
    crate::diagnostics::logged("cancel_package_import", operation_id, async {
    let state = app.state::<NativeState>();
    let active = state.import_job.lock().map_err(|error| error.to_string())?;
    if let Some(job) = active.as_ref().filter(|job| job.id == request_id) { job.cancel(); }
    Ok(())

    }).await
}

async fn run_package_import(app: tauri::AppHandle, space_id: Option<String>, request_id: String, pick: bool) -> Result<Option<Value>, String> {
    let job = app.state::<NativeState>().import_job.lock().map_err(|error| error.to_string())?
        .as_ref().filter(|job| job.id == request_id).cloned().ok_or("导入任务已失效")?;
    let worker_app = app.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        job.report(&worker_app, 0.0, "读取压缩包")?;
        let path = if pick {
            let selected = worker_app.dialog().file().set_title("导入本地化 ZIP")
                .add_filter("本地化 ZIP", &["zip"]).blocking_pick_file();
            let Some(path) = selected else { return Ok(None); };
            path.into_path().map_err(|error| error.to_string())?
        } else {
            let paths = std::mem::take(&mut *worker_app.state::<NativeState>().dropped_paths.lock().map_err(|error| error.to_string())?);
            if paths.len() != 1 { return Err("请一次拖入一个 ZIP 压缩包".into()); }
            paths.into_iter().next().ok_or("没有待导入的文件")?
        };
        read_selected(&worker_app, path, space_id.as_deref(), &job).map(Some)
    }).await.map_err(|error| error.to_string());
    let state = app.state::<NativeState>();
    let mut active = state.import_job.lock().map_err(|error| error.to_string())?;
    if active.as_ref().is_some_and(|job| job.id == request_id) { *active = None; }
    result?
}

#[tauri::command]
async fn choose_package(app: tauri::AppHandle, space_id: Option<String>, request_id: String, operation_id: Option<String>) -> Result<Option<Value>, String> {
    crate::diagnostics::logged("choose_package", operation_id, async {
    run_package_import(app, space_id, request_id, true).await

    }).await
}

#[tauri::command]
async fn import_dropped_package(app: tauri::AppHandle, space_id: Option<String>, request_id: String, operation_id: Option<String>) -> Result<Value, String> {
    crate::diagnostics::logged("import_dropped_package", operation_id, async {
    run_package_import(app, space_id, request_id, false).await?.ok_or("没有待导入的文件".into())

    }).await
}

#[tauri::command]
async fn export_package(app: tauri::AppHandle, document: Value, allow_unresolved: Option<bool>, operation_id: Option<String>) -> Result<Option<Value>, String> {
    crate::diagnostics::logged("export_package", operation_id, async {
    if document["deliveryState"] == "draft" && allow_unresolved != Some(true) { return Err("请先确认是否忽略待处理问题并导出".into()); }
    package::selected_parts(&document)?;
    let package_id = document["packageId"].as_str().ok_or("缺少包标识")?;
    let safe_id: String = package_id.chars().filter(|character| character.is_ascii_alphanumeric() || *character == '-').take(64).collect();
    let selected = app.dialog().file().set_title("导出本地化数据")
        .set_file_name(format!("localization.{}.{safe_id}.zip", document["deliveryState"].as_str().ok_or("交付状态无效")?))
        .add_filter("本地化 ZIP", &["zip"]).blocking_save_file();
    let Some(selected) = selected else { return Ok(None) };
    let path = selected.into_path().map_err(|error| error.to_string())?;
    if path.extension().and_then(|value| value.to_str()).map(|value| value.eq_ignore_ascii_case("zip")) != Some(true) {
        return Err("导出文件必须使用 .zip 扩展名".into());
    }
    let parent = path.parent().ok_or("导出目录无效")?;
    media::safe_path(&path)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent).map_err(|error| error.to_string())?;
    package::build_package(&document, temporary.as_file_mut())?;
    temporary.as_file().sync_all().map_err(|error| error.to_string())?;
    temporary.persist(&path).map_err(|error| error.to_string())?;
    Ok(Some(json!({ "path": path.to_string_lossy() })))

    }).await
}

#[tauri::command]
async fn confirm_action(app: tauri::AppHandle, message: String) -> bool {
    app.dialog().message(message).title("MIDA 本地化编辑器")
        .buttons(MessageDialogButtons::OkCancelCustom("恢复备份".into(), "取消".into())).blocking_show()
}

#[tauri::command]
fn finish_exit(app: tauri::AppHandle) {
    diagnostics::event("runtime.exit", "INFO", None, None);
    app.state::<NativeState>().allow_exit.store(true, Ordering::SeqCst);
    app.exit(0);
}

#[tauri::command]
async fn workspace_read(app: tauri::AppHandle, store: String, key: String, space_id: Option<String>, operation_id: Option<String>) -> Result<Value, String> {
    crate::diagnostics::logged("workspace_read", operation_id, async {
    tauri::async_runtime::spawn_blocking(move || {
    let state = app.state::<NativeState>();
    let _guard = state.workspace_lock.lock().map_err(|error| error.to_string())?;
    let root = space_root(&app, space_id.as_deref())?;
    workspace::read(&root, &store, &key)
    }).await.map_err(|error| error.to_string())?

    }).await
}

#[tauri::command]
async fn workspace_save(app: tauri::AppHandle, mut snapshot: Value, expected_revision: u64, backup_reason: Option<String>, media_import_token: Option<String>, space_id: Option<String>, expected_cache_epoch: Option<u64>, operation_id: Option<String>) -> Result<Value, String> {
    crate::diagnostics::logged("workspace_save", operation_id, async {
    tauri::async_runtime::spawn_blocking(move || {
    let state = app.state::<NativeState>();
    let _guard = state.workspace_lock.lock().map_err(|error| error.to_string())?;
    if expected_cache_epoch.unwrap_or(0) != state.cache_epoch.load(Ordering::SeqCst) { return Err("缓存已被清空，请重新打开工作区；旧数据未重新保存".into()); }
    let root = space_root(&app, space_id.as_deref())?;
    let tasks = snapshot["tasks"].as_array().ok_or("工作区任务无效")?;
    let language = tasks.first().and_then(|task| task["language"].as_str()).ok_or("缺少目标语言")?;
    if tasks.iter().any(|task| task["language"].as_str() != Some(language))
        || space_id.as_deref().filter(|value| !value.is_empty()).is_some_and(|value| value != language) {
        return Err("当前空间只允许保存一种匹配的目标语言".into());
    }
    if let Some(token) = media_import_token {
        let mut pending = state.media_import.lock().map_err(|error| error.to_string())?;
        let stage = pending.as_ref().filter(|stage| stage.token == token).ok_or("导入已取消、过期或 token 无效")?;
        if stage.directory != root.join("media/staging").join(&token) { return Err("导入事务不属于当前语言空间".into()); }
        let current = workspace::read(&root, "workspace", "current")?;
        if current["revision"].as_u64().unwrap_or(0) != expected_revision { return Err("工作区保存版本冲突，未替换旧媒体".into()); }
        let promoted = media::promote(&root, stage, &mut snapshot)?;
        match workspace::save(&root, snapshot, expected_revision, backup_reason, Some(media::cleanup_plan(stage))) {
            Ok(mut result) => {
                if let Err(error) = workspace::finish_media_cleanup(&root) { result["mediaCleanupWarning"] = json!(error); }
                if let Err(error) = media::discard(stage) { result["mediaStagingWarning"] = json!(error); }
                *pending = None;
                if let Ok(mut grants) = state.media_urls.lock() { grants.retain(|_, (_, path)| path.is_file()); }
                Ok(result)
            }
            Err(error) => { media::rollback(stage, &promoted); Err(error) }
        }
    } else {
        let mut result = workspace::save(&root, snapshot, expected_revision, backup_reason, None)?;
        if let Err(error) = workspace::finish_media_cleanup(&root) { result["mediaCleanupWarning"] = json!(error); }
        if let Ok(mut grants) = state.media_urls.lock() { grants.retain(|_, (_, path)| path.is_file()); }
        Ok(result)
    }
    }).await.map_err(|error| error.to_string())?

    }).await
}

#[tauri::command]
async fn workspace_save_entry(app: tauri::AppHandle, task: Value, task_index: usize, project_id: String, entry: Value, view: Value, ledger_delta: Value, expected_revision: u64, space_id: Option<String>, expected_cache_epoch: u64, operation_id: Option<String>) -> Result<Value, String> {
    crate::diagnostics::logged("workspace_save_entry", operation_id, async {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<NativeState>();let _guard = state.workspace_lock.lock().map_err(|error| error.to_string())?;
        if expected_cache_epoch != state.cache_epoch.load(Ordering::SeqCst) { return Err("缓存状态已改变".into()); }
        if space_id.as_deref().filter(|value| !value.is_empty()).is_some_and(|value| task["language"] != value) { return Err("片段语言不匹配".into()); }
        workspace::save_entry(&space_root(&app, space_id.as_deref())?, task, task_index, &project_id, entry, view, ledger_delta, expected_revision)
    }).await.map_err(|error| error.to_string())?

    }).await
}

#[tauri::command]
async fn workspace_save_task(app: tauri::AppHandle, task: Value, task_index: usize, project_id: String, view: Value, confirmed_keys: Vec<String>, expected_revision: u64, space_id: Option<String>, expected_cache_epoch: u64, operation_id: Option<String>) -> Result<Value, String> {
    crate::diagnostics::logged("workspace_save_task", operation_id, async {
    tauri::async_runtime::spawn_blocking(move || {
    let state = app.state::<NativeState>();
    let _guard = state.workspace_lock.lock().map_err(|error| error.to_string())?;
    if expected_cache_epoch != state.cache_epoch.load(Ordering::SeqCst) { return Err("缓存已被清空，旧页面不会重新保存数据".into()); }
    if space_id.as_deref().filter(|value| !value.is_empty()).is_some_and(|value| task["language"].as_str() != Some(value)) { return Err("片段目标语言不匹配".into()); }
    let root = space_root(&app, space_id.as_deref())?;
    workspace::save_task(&root, task, task_index, &project_id, view, confirmed_keys, expected_revision)
    }).await.map_err(|error| error.to_string())?

    }).await
}


#[tauri::command]
async fn workspace_archive_ledger(app: tauri::AppHandle, archive: Value, space_id: Option<String>, expected_revision: u64, expected_cache_epoch: u64, operation_id: Option<String>) -> Result<(), String> {
    crate::diagnostics::logged("workspace_archive_ledger", operation_id, async {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<NativeState>();let _guard = state.workspace_lock.lock().map_err(|error| error.to_string())?;
        if expected_cache_epoch != state.cache_epoch.load(Ordering::SeqCst) { return Err("缓存状态已改变".into()); }
        workspace::archive_ledger(&space_root(&app, space_id.as_deref())?, archive, expected_revision)
    }).await.map_err(|error| error.to_string())?

    }).await
}

#[tauri::command]
async fn workspace_recovery(app: tauri::AppHandle, space_id: Option<String>, operation_id: Option<String>) -> Result<Value, String> {
    crate::diagnostics::logged("workspace_recovery", operation_id, async {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<NativeState>();
        let _guard = state.workspace_lock.lock().map_err(|error| error.to_string())?;
        workspace::recovery_info(&space_root(&app, space_id.as_deref())?)
    }).await.map_err(|error| error.to_string())?

    }).await
}

#[tauri::command]
async fn workspace_recover(app: tauri::AppHandle, snapshot: Value, token: String, space_id: Option<String>, expected_cache_epoch: u64, operation_id: Option<String>) -> Result<Value, String> {
    crate::diagnostics::logged("workspace_recover", operation_id, async {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<NativeState>();
        let _guard = state.workspace_lock.lock().map_err(|error| error.to_string())?;
        if expected_cache_epoch != state.cache_epoch.load(Ordering::SeqCst) { return Err("缓存状态已改变，请重新打开恢复列表".into()); }
        if space_id.as_deref().filter(|value| !value.is_empty()).is_some_and(|value| snapshot["tasks"].as_array().is_none_or(|tasks| tasks.iter().any(|task| task["language"] != value))) { return Err("恢复语言不匹配".into()); }
        let mut record = workspace::recover(&space_root(&app, space_id.as_deref())?, snapshot, &token)?;
        record["cacheEpoch"] = json!(state.cache_epoch.fetch_add(1, Ordering::SeqCst) + 1);Ok(record)
    }).await.map_err(|error| error.to_string())?

    }).await
}

#[tauri::command]
fn workspace_cache_epoch(app: tauri::AppHandle) -> u64 {
    app.state::<NativeState>().cache_epoch.load(Ordering::SeqCst)
}

#[tauri::command]
async fn clear_all_cache(app: tauri::AppHandle, confirmed: bool, operation_id: Option<String>) -> Result<(), String> {
    crate::diagnostics::logged("clear_all_cache", operation_id, async {
    if !confirmed { return Err("清空操作尚未确认".into()); }
    let state = app.state::<NativeState>();
    let _guard = state.workspace_lock.lock().map_err(|error| error.to_string())?;
    let mut pending = state.media_import.lock().map_err(|error| error.to_string())?;
    let root = space_root(&app, None)?;
    for name in ["workspace", "spaces", "media", "video-library"] { media::safe_path(&root.join(name))?; }
    state.cache_epoch.fetch_add(1, Ordering::SeqCst);
    *pending = None;
    state.media_urls.lock().map_err(|error| error.to_string())?.clear();
    for name in ["workspace", "spaces", "media", "video-library"] { media::remove_tree(&root.join(name))?; }
    media::initialize(&root)?;
    Ok(())

    }).await
}

#[tauri::command]
async fn relocate_media_import(app: tauri::AppHandle, token: String, space_id: String, operation_id: Option<String>) -> Result<(), String> {
    crate::diagnostics::logged("relocate_media_import", operation_id, async {
    let state = app.state::<NativeState>();
    let _guard = state.workspace_lock.lock().map_err(|error| error.to_string())?;
    let mut pending = state.media_import.lock().map_err(|error| error.to_string())?;
    let stage = pending.as_mut().filter(|stage| stage.token == token).ok_or("导入事务已取消或过期")?;
    let root = space_root(&app, Some(&space_id))?;
    let destination = root.join("media/staging").join(&token);
    if destination == stage.directory { return Ok(()); }
    media::safe_path(&stage.directory)?;
    media::safe_path(&destination)?;
    if destination.exists() { return Err("目标空间已有同名导入事务".into()); }
    media::ensure_directory(&root.join("media/staging"))?;
    std::fs::rename(&stage.directory, &destination).map_err(|error| error.to_string())?;
    stage.directory = destination;
    Ok(())

    }).await
}

#[tauri::command]
async fn discard_media_import(app: tauri::AppHandle, token: String, operation_id: Option<String>) -> Result<(), String> {
    crate::diagnostics::logged("discard_media_import", operation_id, async {
    let state = app.state::<NativeState>();
    let mut pending = state.media_import.lock().map_err(|error| error.to_string())?;
    if let Some(stage) = pending.as_ref() {
        if stage.token != token { return Err("导入 token 无效".into()); }
        media::discard(stage)?;
        *pending = None;
    }
    Ok(())

    }).await
}

fn legacy_preview_records(root: &std::path::Path, project: Option<&str>) -> Result<Vec<Value>, String> {
        let mut records = media::list_recordings(root, project, "", false)?;
        let spaces = root.join("spaces");
        media::safe_path(&spaces)?;
        if spaces.is_dir() {
            for entry in std::fs::read_dir(spaces).map_err(|error| error.to_string())? {
                let entry = entry.map_err(|error| error.to_string())?;
                let name = entry.file_name().to_string_lossy().into_owned();
                if valid_space(&name) && entry.file_type().map_err(|error| error.to_string())?.is_dir() {
                    records.extend(media::list_recordings(&entry.path(), project, &name, false)?);
                }
            }
        }
        Ok(records)
}

#[tauri::command]
async fn list_preview_library(app: tauri::AppHandle, project_id: Option<String>) -> Result<Vec<Value>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<NativeState>();
        let _guard = state.workspace_lock.lock().map_err(|error| error.to_string())?;
        let root = space_root(&app, None)?;
        let project = project_id.as_deref();
        let mut records = legacy_preview_records(&root, project)?;
        records.extend(recording_library::list_library(&root.join("video-library"), project)?);
        Ok(records)
    }).await.map_err(|error| error.to_string())?
}

#[tauri::command]
async fn preview_video_import(app: tauri::AppHandle, token: String, project_id: String) -> Result<Vec<Value>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<NativeState>();
        let _guard = state.workspace_lock.lock().map_err(|error| error.to_string())?;
        let pending = state.media_import.lock().map_err(|error| error.to_string())?;
        let stage = pending.as_ref().filter(|stage| stage.token == token && stage.project_id == project_id)
            .ok_or("视频导入不存在或项目身份不一致")?;
        let root = space_root(&app, None)?;
        recording_library::preview_library(&root.join("video-library"), stage, legacy_preview_records(&root, Some(&project_id))?)
    }).await.map_err(|error| error.to_string())?
}

#[tauri::command]
async fn pin_preview_recording(app: tauri::AppHandle, identities: Vec<[String; 4]>) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<NativeState>();
        let _guard = state.workspace_lock.lock().map_err(|error| error.to_string())?;
        recording_library::pin_recording(&space_root(&app, None)?.join("video-library"), identities)
    }).await.map_err(|error| error.to_string())?
}

#[tauri::command]
async fn publish_preview_bundle(app: tauri::AppHandle, token: String, project_id: String, plan: Vec<Value>, overrides: Vec<String>) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<NativeState>();
        let _guard = state.workspace_lock.lock().map_err(|error| error.to_string())?;
        let mut pending = state.media_import.lock().map_err(|error| error.to_string())?;
        let stage = pending.as_ref().filter(|stage| stage.token == token && stage.project_id == project_id)
            .ok_or("视频导入不存在或项目身份不一致")?;
        let root = space_root(&app, None)?;
        let mut cleanup_pending = recording_library::publish_library(&root.join("video-library"), stage,
            legacy_preview_records(&root, Some(&project_id))?, &plan, &overrides)?;
        if let Err(error) = media::discard(stage) {
            cleanup_pending = true;
            diagnostics::event("media.library_cleanup_deferred", "WARN", None, None);
            eprintln!("{error}");
        }
        *pending = None;
        Ok(json!({"status":"committed","cleanupPending":cleanup_pending}))
    }).await.map_err(|error| error.to_string())?
}

#[tauri::command]
async fn get_preview_media(app: tauri::AppHandle, project_id: String, part_name: String, recording_id: String, media_id: String, space_id: Option<String>, library_bundle: Option<String>, operation_id: Option<String>) -> Result<Value, String> {
    crate::diagnostics::logged("get_preview_media", operation_id, async {
    let state = app.state::<NativeState>();
    let _guard = state.workspace_lock.lock().map_err(|error| error.to_string())?;
    let (root, path, map) = if let Some(bundle) = library_bundle {
        recording_library::resolve_library(&space_root(&app, None)?.join("video-library"), &bundle, &project_id, &part_name, &recording_id, &media_id)?
    } else {
        let root = space_root(&app, space_id.as_deref())?;
        let (path, map) = media::resolve(&root, &project_id, &part_name, &recording_id, &media_id)?;
        (root, path, map)
    };
    let mut grants = state.media_urls.lock().map_err(|error| error.to_string())?;
    let identifier = grants.iter().find(|(_, (_, stored))| stored == &path).map(|(identifier, _)| identifier.clone())
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    if grants.len() > 1000 { grants.retain(|_, (_, path)| path.is_file()); }
    grants.insert(identifier.clone(), (root, path));
    let prefix = if cfg!(target_os = "windows") { "http://mida-media.localhost" } else { "mida-media://localhost" };
    Ok(json!({"url":format!("{prefix}/{identifier}/video.mp4"),"map":map}))

    }).await
}

fn main() {
    let app = tauri::Builder::default()
        .manage(NativeState::default())
        .manage(updater::UpdateState::default())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_single_instance::init(|app, _, _| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.show();
                let _ = window.set_focus();
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            let root = app.path().app_data_dir()?;
            diagnostics::initialize(root.clone());
            media::initialize(&root).map_err(std::io::Error::other)?;
            if recording_library::retry_cleanup(&root.join("video-library")).is_err() {
                diagnostics::event("media.library_cleanup_deferred", "WARN", None, None);
            }
            if let Err(error) = workspace::finish_media_cleanup(&root) { diagnostics::event("media.cleanup_deferred", "WARN", None, None); let _ = error; }
            let spaces = root.join("spaces");
            media::safe_path(&spaces).map_err(std::io::Error::other)?;
            if spaces.is_dir() {
                for entry in std::fs::read_dir(spaces)? {
                    let entry = entry?;
                    if valid_space(&entry.file_name().to_string_lossy()) && entry.file_type()?.is_dir() {
                        media::initialize(&entry.path()).map_err(std::io::Error::other)?;
                        if let Err(error) = workspace::finish_media_cleanup(&entry.path()) { diagnostics::event("media.space_cleanup_deferred", "WARN", None, None); let _ = error; }
                    }
                }
            }
            Ok(())
        })
        .register_uri_scheme_protocol("mida-media", |context, request| {
            let app = context.app_handle();
            let state = app.state::<NativeState>();
            let path = request.uri().path();
            let identifier = path.strip_prefix('/').and_then(|path| path.strip_suffix("/video.mp4"));
            let grant = state.media_urls.lock().ok().and_then(|grants| identifier.and_then(|identifier| grants.get(identifier).cloned()));
            match grant {
                Some((root, path)) => media::response(&root, Some(&path), &request),
                None => tauri::http::Response::builder().status(404).body(Vec::new()).unwrap_or_default(),
            }
        })
        .invoke_handler(tauri::generate_handler![diagnostics::diagnostics_info, diagnostics::diagnostics_write, diagnostics::diagnostics_snapshot, diagnostics::diagnostics_open, feedback::feedback_request, feedback::feedback_open, begin_package_import, cancel_package_import, choose_package, import_dropped_package, export_package, excel_export::export_excel, translation_json::choose_translation_json, translation_json::choose_translation_directory, translation_json::export_translation_json, translation_json::copy_translation_json, translation_json::copy_video_link, confirm_action, finish_exit, workspace_read, workspace_archive_ledger, workspace_recovery, workspace_recover, workspace_save, workspace_save_entry, workspace_save_task, workspace_spaces, workspace_cache_epoch, clear_all_cache, relocate_media_import, discard_media_import, list_preview_library, preview_video_import, pin_preview_recording, publish_preview_bundle, get_preview_media, updater::repository_history, updater::check_app_update, updater::install_app_update])
        .on_window_event(|window, event| match event {
            tauri::WindowEvent::DragDrop(tauri::DragDropEvent::Drop { paths, .. }) => {
                if let Ok(mut dropped) = window.state::<NativeState>().dropped_paths.lock() {
                    *dropped = paths.clone();
                }
                let _ = window.emit("mida-package-drop", ());
            }
            tauri::WindowEvent::CloseRequested { api, .. } => {
                if !window.state::<NativeState>().allow_exit.load(Ordering::SeqCst) {
                    api.prevent_close();
                    let _ = window.emit("mida-exit-requested", ());
                }
            }
            _ => {}
        })
        .build(tauri::generate_context!())
        .expect("无法启动本地化编辑器");
    app.run(|app, event| {
        if let tauri::RunEvent::ExitRequested { api, .. } = event {
            if !app.state::<NativeState>().allow_exit.load(Ordering::SeqCst) {
                api.prevent_exit();
                let _ = app.emit("mida-exit-requested", ());
            }
        }
    });
}

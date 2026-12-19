use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use uuid::Uuid;

pub const MAX_VIDEO_BYTES: u64 = 512 * 1024 * 1024;
pub const MAX_ZIP_BYTES: u64 = 2 * 1024 * 1024 * 1024;
pub(crate) const VIDEO_ONLY: &str = "video-only";
pub(crate) const VIDEO_INFO_FILE: &str = "video-info.json";
const MAX_MEDIA_JSON_BYTES: u64 = 64 * 1024 * 1024;
const MISSING: &str = "该备份的视频已清理";

pub struct StagedImport {
    pub token: String,
    pub directory: PathBuf,
    pub project_id: String,
    pub preview_bundle: bool,
    pub parts: Vec<String>,
    pub previews: Map<String, Value>,
}

pub fn safe_path(path: &Path) -> Result<(), String> {
    let mut current = PathBuf::new();
    for component in path.components() {
        if matches!(component, Component::ParentDir) {
            return Err("不允许父目录路径".into());
        }
        current.push(component.as_os_str());
        match fs::symlink_metadata(&current) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() {
                    return Err("本地存储路径不能包含符号链接".into());
                }
                #[cfg(windows)]
                {
                    use std::os::windows::fs::MetadataExt;
                    if metadata.file_attributes() & 0x400 != 0 {
                        return Err("本地存储路径不能包含重解析点".into());
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(())
}

pub fn ensure_directory(path: &Path) -> Result<(), String> {
    safe_path(path)?;
    fs::create_dir_all(path).map_err(|error| error.to_string())?;
    safe_path(path)?;
    if !path.is_dir() {
        return Err("本地存储目录无效".into());
    }
    Ok(())
}

pub fn remove_tree(path: &Path) -> Result<(), String> {
    safe_path(path)?;
    if !path.exists() {
        return Ok(());
    }
    for entry in fs::read_dir(path).map_err(|error| error.to_string())? {
        let entry = entry.map_err(|error| error.to_string())?;
        safe_path(&entry.path())?;
        if entry
            .file_type()
            .map_err(|error| error.to_string())?
            .is_dir()
        {
            remove_tree(&entry.path())?;
        } else {
            fs::remove_file(entry.path()).map_err(|error| error.to_string())?;
        }
    }
    fs::remove_dir(path).map_err(|error| error.to_string())
}

pub fn initialize(root: &Path) -> Result<(), String> {
    ensure_directory(&root.join("media"))?;
    let staging = root.join("media/staging");
    remove_tree(&staging)?;
    ensure_directory(&staging)?;
    ensure_directory(&root.join("media/recordings"))
}

pub fn new_stage(root: &Path) -> Result<StagedImport, String> {
    let token = Uuid::new_v4().to_string();
    let directory = root.join("media/staging").join(&token);
    ensure_directory(&directory)?;
    Ok(StagedImport {
        token,
        directory,
        project_id: String::new(),
        preview_bundle: false,
        parts: Vec::new(),
        previews: Map::new(),
    })
}

pub fn discard(stage: &StagedImport) -> Result<(), String> {
    remove_tree(&stage.directory)
}

pub fn valid_uuid(value: &str) -> bool {
    Uuid::parse_str(value).is_ok_and(|parsed| parsed.to_string() == value)
}

fn text<'a>(value: &'a Value, field: &str) -> Result<&'a str, String> {
    value[field]
        .as_str()
        .filter(|text| !text.trim().is_empty())
        .ok_or_else(|| format!("媒体字段 {field} 无效"))
}

fn integer(value: &Value, field: &str, minimum: u64) -> Result<u64, String> {
    value[field]
        .as_u64()
        .filter(|number| (minimum..=9_007_199_254_740_991).contains(number))
        .ok_or_else(|| format!("媒体字段 {field} 必须是安全整数"))
}

fn names(value: &Value, field: &str) -> Result<Vec<String>, String> {
    let list = value[field]
        .as_array()
        .filter(|list| list.len() <= 100_000)
        .ok_or_else(|| format!("媒体字段 {field} 无效"))?;
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for name in list {
        let name = name
            .as_str()
            .filter(|name| !name.trim().is_empty())
            .ok_or("对话包名无效")?;
        if !seen.insert(name) {
            return Err("对话包名重复".into());
        }
        result.push(name.to_owned());
    }
    Ok(result)
}

pub fn names_hash(names: &[String]) -> Result<String, String> {
    let mut names = names.to_vec();
    names.sort_by(|left, right| left.as_bytes().cmp(right.as_bytes()));
    names.dedup();
    Ok(package_hash(
        &serde_json::to_vec(&names).map_err(|error| error.to_string())?,
    ))
}

fn package_hash(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub fn validate_map(
    map: &Value,
    project: &str,
    part: &str,
    recording: &str,
    video_hash: &str,
) -> Result<(), String> {
    if let Some(source_hash) = map.get("sourceHash") {
        if !source_hash.as_str().is_some_and(|hash| hash.len() == 64
            && hash.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))) {
            return Err("预览映射 sourceHash 必须是 SHA-256 文本".into());
        }
    }
    if let Some(recorded_at) = map.get("recordedAtUtc") {
        if !recorded_at.as_str().is_some_and(|text| !text.trim().is_empty()
            && !text.chars().any(char::is_control)) {
            return Err("预览映射 recordedAtUtc 必须是有效非空文本".into());
        }
    }
    validate_stored_map(map, project, part, recording, video_hash)
}

// Older desktop versions retained optional recording metadata without validating
// it. Keep those values intact when opening or saving an existing workspace;
// required identity, hashes, event ownership and timing remain fully validated.
// Newly imported ZIPs must still go through validate_map above.
fn validate_stored_map(
    map: &Value,
    project: &str,
    part: &str,
    recording: &str,
    video_hash: &str,
) -> Result<(), String> {
    crate::package::validate_optional_unit_name(map, "chapterName")?;
    if map["format"] != "mida-localization-preview"
        || map["formatVersion"].as_u64() != Some(1)
        || map["projectId"] != project
        || map["partName"] != part
        || map["recordingId"] != recording
        || !valid_uuid(recording)
        || map["hashAlgorithmVersion"] != "package-names-v1"
        || map["videoSha256"] != video_hash
        || video_hash.len() != 64
        || !video_hash
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        || map["frameRate"].as_u64() != Some(30)
    {
        return Err("媒体地图格式、项目/片段/录制身份或视频哈希不一致".into());
    }
    let duration = integer(map, "durationMs", 1)?;
    let catalog = names(map, "packageNames")?;
    let recorded = names(map, "recordedPackageNames")?;
    if map["catalogHash"] != names_hash(&catalog)?
        || map["recordedPackagesHash"] != names_hash(&recorded)?
    {
        return Err("媒体地图对话包哈希不一致".into());
    }
    let catalog: HashSet<_> = catalog.iter().map(String::as_str).collect();
    let recorded: HashSet<_> = recorded.iter().map(String::as_str).collect();
    if !recorded.is_subset(&catalog) {
        return Err("录制对话包不属于地图目录".into());
    }
    let events = map["events"]
        .as_array()
        .filter(|events| events.len() <= 100_000)
        .ok_or("媒体事件列表无效或过多")?;
    let mut occurrences: HashMap<&str, u64> = HashMap::new();
    let mut last = (0, 0);
    for event in events {
        if let Some(source) = event.get("sourceUnit").filter(|source| !source.is_null()) {
            let source = source.as_str().ok_or("sourceUnit 必须是文本或空值")?;
            if !source.trim().is_empty() && source.chars().any(char::is_control) {
                return Err("sourceUnit 包含无效字符".into());
            }
        }
        let name = text(event, "packageName")?;
        let occurrence = integer(event, "occurrence", 1)?;
        let frame = integer(event, "frame", 0)?;
        let time = integer(event, "timeMs", 0)?;
        let expected_time = (u128::from(frame) * 1000 + 15) / 30;
        if !recorded.contains(name)
            || occurrence != occurrences.get(name).copied().unwrap_or(0) + 1
            || time >= duration
            || u128::from(frame) * 1000 >= u128::from(duration) * 30
            || u128::from(time).abs_diff(expected_time) > 1
            || frame < last.0
            || time < last.1
        {
            return Err("媒体事件包名、出现序号、时间/帧或时间轴边界无效".into());
        }
        occurrences.insert(name, occurrence);
        last = (frame, time);
    }
    if occurrences.keys().copied().collect::<HashSet<_>>() != recorded {
        return Err("录制包列表与事件不一致".into());
    }
    Ok(())
}

fn part_directory(root: &Path, project: &str, part: &str) -> PathBuf {
    root.join("media/recordings")
        .join(package_hash(project.as_bytes()))
        .join(package_hash(part.as_bytes()))
}

fn recording_directory(
    root: &Path,
    project: &str,
    part: &str,
    media_id: &str,
) -> Result<PathBuf, String> {
    if !valid_uuid(media_id) {
        return Err("媒体标识无效".into());
    }
    let path = part_directory(root, project, part).join(media_id);
    safe_path(&path)?;
    Ok(path)
}

fn read_media_json(path: &Path) -> Result<Value, String> {
    safe_path(path)?;
    let file = File::open(path).map_err(|_| MISSING.to_owned())?;
    if file.metadata().map_err(|error| error.to_string())?.len() > MAX_MEDIA_JSON_BYTES {
        return Err("媒体信息文件过大".into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_MEDIA_JSON_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() as u64 > MAX_MEDIA_JSON_BYTES {
        return Err("媒体信息文件过大".into());
    }
    serde_json::from_slice(&bytes).map_err(|error| error.to_string())
}

pub fn resolve(
    root: &Path,
    project: &str,
    part: &str,
    recording: &str,
    media_id: &str,
) -> Result<(PathBuf, Value), String> {
    if !valid_uuid(recording) {
        return Err("录制标识无效".into());
    }
    let directory = recording_directory(root, project, part, media_id)?;
    let video_info_path = directory.join(VIDEO_INFO_FILE);
    safe_path(&video_info_path)?;
    let video_only = video_info_path.is_file();
    let metadata_path = if video_only { video_info_path } else { directory.join("dialogue-map.json") };
    let metadata = read_media_json(&metadata_path)?;
    if metadata["projectId"] != project || metadata["partName"] != part || metadata["recordingId"] != recording {
        return Err("媒体引用身份不一致".into());
    }
    let video = directory.join("video.mp4");
    safe_path(&video)?;
    if !video.is_file() {
        return Err(MISSING.into());
    }
    if video_only {
        let length = integer(&metadata, "byteLength", 1)?;
        if length > MAX_VIDEO_BYTES || !crate::package::valid_hash(metadata.get("videoSha256"))
            || fs::metadata(&video).map_err(|error| error.to_string())?.len() != length {
            return Err("小游戏视频长度或 SHA-256 信息无效".into());
        }
        return Ok((video, Value::Null));
    }
    Ok((video, metadata))
}

pub fn list_recordings(root: &Path, project: Option<&str>, space: &str, shared: bool) -> Result<Vec<Value>, String> {
    let recordings = root.join("media/recordings");
    let mut found = Vec::new();
    let project_hash = project.map(|id| package_hash(id.as_bytes()));
    for project_dir in media_subdirectories(&recordings)? {
        if project_hash.as_deref().is_some_and(|hash|
            project_dir.file_name().and_then(|name| name.to_str()) != Some(hash)) {
            continue;
        }
        for part_dir in media_subdirectories(&project_dir)? {
            for directory in media_subdirectories(&part_dir)? {
                let Some(media_id) = directory.file_name().and_then(|name| name.to_str()).filter(|id| valid_uuid(id)) else { continue };
                let whole = directory.join(VIDEO_INFO_FILE);
                safe_path(&whole)?;
                let video_only = whole.is_file();
                let metadata_path = if video_only { whole } else { directory.join("dialogue-map.json") };
                let Ok(metadata) = read_media_json(&metadata_path) else { continue };
                let (Ok(project_id), Ok(part), Ok(recording), Ok(hash)) = (
                    text(&metadata, "projectId"), text(&metadata, "partName"),
                    text(&metadata, "recordingId"), text(&metadata, "videoSha256"),
                ) else { continue };
                if project.is_some_and(|id| id != project_id)
                    || !crate::package::valid_part(part) || !crate::package::valid_hash(Some(&metadata["videoSha256"]))
                    || !valid_uuid(recording) || recording_directory(root, project_id, part, media_id).ok().as_ref() != Some(&directory) {
                    continue;
                }
                let video = directory.join("video.mp4");
                safe_path(&video)?;
                if !video.is_file() { continue; }
                let chapter = metadata["chapterName"].as_str().filter(|name| !name.is_empty());
                let chapter_mapped = chapter.is_some_and(|name| metadata["events"].as_array().is_some_and(|events|
                    events.iter().any(|event| event["sourceUnit"] == name)));
                found.push(json!({"projectId":project_id,"partName":part,"recordingId":recording,
                    "mediaId":media_id,"videoSha256":hash,"durationMs":metadata["durationMs"].as_u64(),
                    "chapterName":chapter,"chapterMapped":chapter_mapped,"recordedAtUtc":metadata["recordedAtUtc"].as_str(),
                    "sourceHash":metadata["sourceHash"].as_str(),"catalogHash":metadata["catalogHash"].as_str(),
                    "mode":if video_only { VIDEO_ONLY } else { "mapped" },"spaceId":space,"shared":shared,
                    "displayName":metadata["displayName"].as_str()}));
            }
        }
    }
    Ok(found)
}

fn media_subdirectories(path: &Path) -> Result<Vec<PathBuf>, String> {
    safe_path(path)?;
    if !path.is_dir() { return Ok(Vec::new()); }
    fs::read_dir(path).map_err(|error| error.to_string())?.filter_map(|entry| match entry {
        Ok(entry) => match entry.file_type() {
            Ok(kind) if kind.is_dir() => Some(Ok(entry.path())),
            Ok(_) => None,
            Err(error) => Some(Err(error.to_string())),
        },
        Err(error) => Some(Err(error.to_string())),
    }).collect()
}

pub fn list_library(root: &Path, project: Option<&str>) -> Result<Vec<Value>, String> {
    let mut result = Vec::new();
    for archive in media_subdirectories(&root.join("archives"))? {
        let Some(id) = archive.file_name().and_then(|name| name.to_str()).filter(|id| valid_uuid(id)) else { continue };
        let mut records = list_recordings(&archive, project, "", true)?;
        for record in &mut records {
            record["libraryBundle"] = json!(id);
        }
        result.extend(records);
    }
    Ok(result)
}

pub fn library_archive(root: &Path, bundle: &str) -> Result<PathBuf, String> {
    if !valid_uuid(bundle) { return Err("视频包标识无效".into()); }
    Ok(root.join("archives").join(bundle))
}

pub fn publish_library(root: &Path, stage: &StagedImport) -> Result<(), String> {
    if !stage.preview_bundle || stage.previews.is_empty() {
        return Err("仅独立视频包可以发布到视频库".into());
    }
    let archives = root.join("archives");
    ensure_directory(&archives)?;
    let destination = archives.join(&stage.token);
    safe_path(&destination)?;
    if destination.exists() { return Err("视频包目标已存在".into()); }

    let existing = list_library(root, Some(&stage.project_id))?;
    let temporary = stage.directory.join("library-archive");
    let promoted = promote_recordings(&temporary, stage, |part, reference| {
        let hash = reference.get("videoSha256").unwrap_or(&reference["map"]["videoSha256"]);
        !existing.iter().any(|record| record["partName"] == part
            && record["recordingId"] == reference["recordingId"] && record["videoSha256"] == *hash)
    })?;
    if !promoted.is_empty() {
        if let Err(error) = fs::rename(&temporary, &destination) {
            rollback(stage, &promoted);
            return Err(error.to_string());
        }
    }
    Ok(())
}

pub fn validate_references(snapshot: &Value) -> Result<(), String> {
    let Some(previews) = snapshot.get("previews") else {
        return Ok(());
    };
    let previews = previews
        .as_object()
        .filter(|previews| previews.len() <= 1000)
        .ok_or("工作区媒体引用无效")?;
    let tasks = snapshot["tasks"].as_array().ok_or("工作区任务无效")?;
    let minigame_parts: HashSet<_> = tasks.iter().filter_map(crate::package::minigame_preview_part).collect();
    for (part, preview) in previews {
        if !crate::package::valid_part(part)
            || !valid_uuid(text(preview, "recordingId")?)
            || !valid_uuid(text(preview, "mediaId")?)
        {
            return Err("工作区媒体引用身份无效".into());
        }
        let project = text(snapshot, "currentProjectId")?;
        if let Some(mode) = preview.get("mode") {
            if mode != VIDEO_ONLY || preview.get("map").is_some()
                || !crate::package::valid_hash(preview.get("videoSha256")) || !minigame_parts.contains(part)
                || tasks.iter().any(|task| task["partName"] == *part) {
                return Err("工作区小游戏视频的模块归属或引用无效".into());
            }
            continue;
        }
        if !preview["map"].is_object()
            || preview["map"]["partName"] != *part
            || preview["map"]["recordingId"] != preview["recordingId"]
        {
            return Err("工作区媒体地图引用无效".into());
        }
        if !tasks.iter().any(|task| crate::package::owns_preview(task, part, &preview["map"])) {
            return Err("工作区媒体引用没有对应任务".into());
        }
        validate_stored_map(
            &preview["map"],
            project,
            part,
            text(preview, "recordingId")?,
            text(&preview["map"], "videoSha256")?,
        )?;
    }
    Ok(())
}

pub fn promote(
    root: &Path,
    stage: &StagedImport,
    snapshot: &mut Value,
) -> Result<Vec<PathBuf>, String> {
    if stage.preview_bundle { return Err("独立视频包必须导入视频库".into()); }
    let tasks = snapshot["tasks"].as_array().ok_or("工作区任务无效")?;
    let minigame_parts: HashSet<_> = tasks.iter().filter_map(crate::package::minigame_preview_part).collect();
    for part in &stage.parts {
        if !minigame_parts.contains(part) && !tasks.iter().any(|task| task["partName"] == *part
            || stage.previews.get(part).is_some_and(|preview| crate::package::owns_preview(task, part, &preview["map"]))) {
            return Err("导入片段不在待保存工作区内".into());
        }
    }
    if snapshot["currentProjectId"].as_str() != Some(stage.project_id.as_str()) {
        return Err("导入项目与工作区不一致".into());
    }
    if snapshot.get("previews").is_none() {
        snapshot["previews"] = json!({});
    }
    let references = snapshot["previews"]
        .as_object_mut()
        .ok_or("工作区媒体引用无效")?;
    for part in &stage.parts {
        references.remove(part);
        if let Some(preview) = stage.previews.get(part) {
            references.insert(part.clone(), preview.clone());
        }
    }
    promote_recordings(root, stage, |_, _| true)
}

fn promote_recordings(root: &Path, stage: &StagedImport, include: impl Fn(&str, &Value) -> bool) -> Result<Vec<PathBuf>, String> {
    let mut promoted = Vec::new();
    let result = (|| {
        for (part, preview) in &stage.previews {
            if !include(part, preview) { continue; }
            let identifier = text(preview, "mediaId")?;
            let source = stage.directory.join(identifier);
            safe_path(&source)?;
            let destination = recording_directory(root, &stage.project_id, part, identifier)?;
            ensure_directory(destination.parent().ok_or("媒体目录无效")?)?;
            if destination.exists() {
                return Err("媒体目标已存在，未覆盖已有录像".into());
            }
            fs::rename(&source, &destination).map_err(|error| error.to_string())?;
            promoted.push(destination);
        }
        Ok(())
    })();
    if let Err(error) = result {
        rollback(stage, &promoted);
        return Err(error);
    }
    Ok(promoted)
}

pub fn rollback(stage: &StagedImport, promoted: &[PathBuf]) {
    for destination in promoted.iter().rev() {
        if let Some(identifier) = destination.file_name() {
            let source = stage.directory.join(identifier);
            if safe_path(destination).is_ok() && safe_path(&source).is_ok() {
                let _ = fs::rename(destination, source);
            }
        }
    }
}

pub fn cleanup_plan(stage: &StagedImport) -> Value {
    let mut jobs = Map::new();
    for part in &stage.parts {
        let key = format!(
            "{}-{}",
            package_hash(stage.project_id.as_bytes()),
            package_hash(part.as_bytes())
        );
        let keep = stage
            .previews
            .get(part)
            .and_then(|preview| preview["mediaId"].as_str());
        jobs.insert(
            key,
            json!({"projectId":stage.project_id,"partName":part,"mediaId":keep}),
        );
    }
    Value::Object(jobs)
}

pub fn clean_jobs(root: &Path, jobs: &Value) -> Result<(), String> {
    let Some(jobs) = jobs.as_object() else {
        if jobs.is_null() {
            return Ok(());
        }
        return Err("媒体清理任务无效".into());
    };
    let mut errors: Vec<String> = Vec::new();
    for job in jobs.values() {
        let result = (|| {
            let project = text(job, "projectId")?;
            let part = text(job, "partName")?;
            let keep = job["mediaId"].as_str();
            if !crate::package::valid_part(part)
                || (!job["mediaId"].is_null() && !keep.is_some_and(valid_uuid))
            {
                return Err("媒体清理引用无效".into());
            }
            let directory = part_directory(root, project, part);
            safe_path(&directory)?;
            if !directory.exists() {
                return Ok(());
            }
            for entry in fs::read_dir(&directory).map_err(|error| error.to_string())? {
                let entry = entry.map_err(|error| error.to_string())?;
                if entry.file_name().to_str() != keep {
                    remove_tree(&entry.path())?;
                }
            }
            Ok(())
        })();
        if let Err(error) = result {
            errors.push(error);
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("；"))
    }
}

pub fn response(
    root: &Path,
    grant: Option<&PathBuf>,
    request: &tauri::http::Request<Vec<u8>>,
) -> tauri::http::Response<Vec<u8>> {
    use tauri::http::{Response, StatusCode};
    let result = (|| -> Result<_, String> {
        let path = grant.ok_or(MISSING)?;
        if !path.starts_with(root.join("media/recordings"))
            || path.file_name().and_then(|name| name.to_str()) != Some("video.mp4")
        {
            return Err("媒体地址未授权".into());
        }
        safe_path(path)?;
        let mut file = File::open(path).map_err(|_| MISSING.to_owned())?;
        let length = file.metadata().map_err(|error| error.to_string())?.len();
        if length == 0 || length > MAX_VIDEO_BYTES {
            return Err("媒体文件大小无效".into());
        }
        let mut builder = Response::builder()
            .header("Content-Type", "video/mp4")
            .header("Accept-Ranges", "bytes")
            .header("Cache-Control", "no-store")
            .header("Access-Control-Allow-Origin", "*")
            .header("X-Content-Type-Options", "nosniff");
        if request.method() == "HEAD" {
            return builder
                .header("Content-Length", length)
                .body(Vec::new())
                .map_err(|error| error.to_string());
        }
        if request.method() != "GET" {
            return Response::builder()
                .status(StatusCode::METHOD_NOT_ALLOWED)
                .body(Vec::new())
                .map_err(|error| error.to_string());
        }
        let header = request
            .headers()
            .get("range")
            .and_then(|header| header.to_str().ok())
            .unwrap_or("bytes=0-");
        let ranges =
            http_range::HttpRange::parse(header, length).map_err(|_| "无效的媒体 Range")?;
        if ranges.len() != 1 {
            return Err("只支持单段媒体 Range".into());
        }
        let start = ranges[0].start;
        let count = ranges[0].length.min(1024 * 1024);
        file.seek(SeekFrom::Start(start))
            .map_err(|error| error.to_string())?;
        let mut bytes = vec![0; count as usize];
        file.read_exact(&mut bytes)
            .map_err(|error| error.to_string())?;
        builder = builder
            .status(StatusCode::PARTIAL_CONTENT)
            .header("Content-Length", count)
            .header(
                "Content-Range",
                format!("bytes {start}-{}/{length}", start + count - 1),
            );
        builder.body(bytes).map_err(|error| error.to_string())
    })();
    result.unwrap_or_else(|error| {
        Response::builder()
            .status(if error.contains("Range") {
                StatusCode::RANGE_NOT_SATISFIABLE
            } else {
                StatusCode::NOT_FOUND
            })
            .header("Cache-Control", "no-store")
            .body(error.into_bytes())
            .unwrap_or_default()
    })
}

pub fn copy_verified(
    reader: &mut impl Read,
    output: &mut impl Write,
    limit: u64,
) -> Result<(String, u64), String> {
    let mut digest = Sha256::new();
    let mut length = 0;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let count = reader
            .read(&mut buffer)
            .map_err(|error| format!("文件读取或 CRC 校验失败：{error}"))?;
        if count == 0 {
            break;
        }
        length += count as u64;
        if length > limit {
            return Err("文件解压或导出大小超过上限".into());
        }
        output
            .write_all(&buffer[..count])
            .map_err(|error| error.to_string())?;
        digest.update(&buffer[..count]);
    }
    Ok((format!("{:x}", digest.finalize()), length))
}

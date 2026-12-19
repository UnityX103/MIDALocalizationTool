use base64::Engine;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fs::File;
use std::io::{Cursor, Read, Seek, SeekFrom, Write};
use std::path::Path;
use tauri_plugin_dialog::DialogExt;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

const MAX_EXCEL_BYTES: usize = 64 * 1024 * 1024;
const MAX_ARCHIVE_BYTES: u64 = 512 * 1024 * 1024;

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

fn sanitize_segment(raw: &str, fallback: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .take(64)
        .collect();
    if cleaned.is_empty() || cleaned.starts_with('.') || cleaned.contains("..") {
        fallback.to_string()
    } else {
        cleaned
    }
}

fn delivery_kind(document: &Value) -> &'static str {
    let first = &document["tasks"][0];
    let name = first["partName"].as_str().unwrap_or_default();
    if first["sourceKind"] == "unity-minigame" {
        "小游戏"
    } else if name.starts_with("场景_") {
        "场景"
    } else if name.starts_with("FGUI_") {
        "FGUI"
    } else {
        "对话"
    }
}

fn build_delivery_zip_bytes(document: &Value) -> Result<Vec<u8>, String> {
    let mut temp = tempfile::tempfile().map_err(|error| format!("创建临时交付包失败：{error}"))?;
    crate::package::build_package(document, &mut temp)?;
    temp.flush().map_err(|error| error.to_string())?;
    temp.seek(SeekFrom::Start(0)).map_err(|error| error.to_string())?;
    let mut bytes = Vec::new();
    temp.read_to_end(&mut bytes).map_err(|error| error.to_string())?;
    if !bytes.starts_with(b"PK\x03\x04") {
        return Err("生成的标准交付 ZIP 文件头无效".into());
    }
    Ok(bytes)
}

fn verify_nested_delivery_zip(path_in_archive: &str, bytes: &[u8]) -> Result<(), String> {
    if !bytes.starts_with(b"PK\x03\x04") {
        return Err(format!("交付包损坏（ZIP 头无效）：{path_in_archive}"));
    }
    let mut archive = ZipArchive::new(Cursor::new(bytes))
        .map_err(|error| format!("交付包无法解析（{path_in_archive}）：{error}"))?;
    let mut manifest_bytes = Vec::new();
    {
        let mut manifest_entry = archive
            .by_name("manifest.json")
            .map_err(|error| format!("交付包缺少 manifest.json（{path_in_archive}）：{error}"))?;
        manifest_entry
            .read_to_end(&mut manifest_bytes)
            .map_err(|error| format!("读取交付包清单失败（{path_in_archive}）：{error}"))?;
    }
    let manifest: Value = serde_json::from_slice(&manifest_bytes)
        .map_err(|error| format!("交付包清单 JSON 损坏（{path_in_archive}）：{error}"))?;
    let assets = manifest["assets"]
        .as_array()
        .filter(|items| !items.is_empty())
        .ok_or_else(|| format!("交付包清单缺少 assets（{path_in_archive}）"))?;
    for asset in assets {
        let asset_path = asset["path"]
            .as_str()
            .ok_or_else(|| format!("交付包资源路径无效（{path_in_archive}）"))?;
        let expected_sha = asset["sha256"]
            .as_str()
            .ok_or_else(|| format!("交付包资源缺少 SHA-256（{path_in_archive} / {asset_path}）"))?;
        let mut entry = archive
            .by_name(asset_path)
            .map_err(|error| format!("交付包缺少资源 {asset_path}（{path_in_archive}）：{error}"))?;
        let mut data = Vec::new();
        entry
            .read_to_end(&mut data)
            .map_err(|error| format!("交付包资源解压损坏 {asset_path}（{path_in_archive}）：{error}"))?;
        if sha256_hex(&data) != expected_sha {
            return Err(format!("交付包资源哈希不匹配：{path_in_archive} -> {asset_path}"));
        }
        let parsed: Value = serde_json::from_slice(&data)
            .map_err(|error| format!("交付包资源 JSON 损坏 {asset_path}（{path_in_archive}）：{error}"))?;
        if parsed["tasks"].as_array().is_none_or(|tasks| tasks.is_empty()) {
            return Err(format!("交付包资源缺少有效任务：{path_in_archive} -> {asset_path}"));
        }
    }
    Ok(())
}

fn verify_excel_bytes(path_in_archive: &str, bytes: &[u8]) -> Result<(), String> {
    if !bytes.starts_with(b"PK\x03\x04") {
        return Err(format!("统计 Excel 文件头无效：{path_in_archive}"));
    }
    let mut archive = ZipArchive::new(Cursor::new(bytes))
        .map_err(|error| format!("统计 Excel 无法作为工作簿打开（{path_in_archive}）：{error}"))?;
    let mut has_content_types = false;
    let mut has_workbook = false;
    let mut sheet_count = 0usize;
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|error| format!("统计 Excel 条目读取失败（{path_in_archive}）：{error}"))?;
        let name = entry.name().to_string();
        let mut data = Vec::new();
        entry
            .read_to_end(&mut data)
            .map_err(|error| format!("统计 Excel 条目损坏 {name}（{path_in_archive}）：{error}"))?;
        if name == "[Content_Types].xml" {
            has_content_types = true;
        } else if name == "xl/workbook.xml" {
            has_workbook = true;
        } else if name.starts_with("xl/worksheets/sheet") && name.ends_with(".xml") {
            sheet_count += 1;
        }
        if name.ends_with(".xml") || name.ends_with(".rels") {
            let text = std::str::from_utf8(&data)
                .map_err(|_| format!("统计 Excel XML 编码损坏：{name}"))?;
            if !text.trim_start_matches('\u{feff}').trim_start().starts_with('<') {
                return Err(format!("统计 Excel XML 内容无效：{name}"));
            }
        }
    }
    if !has_content_types || !has_workbook || sheet_count == 0 {
        return Err(format!("统计 Excel 结构不完整（工作表数：{sheet_count}）"));
    }
    Ok(())
}

fn verify_snapshot_json(path_in_archive: &str, bytes: &[u8], expected_tasks: u64, expected_entries: u64) -> Result<(), String> {
    let parsed: Value = serde_json::from_slice(bytes)
        .map_err(|error| format!("工作区快照 JSON 损坏（{path_in_archive}）：{error}"))?;
    let tasks = parsed["snapshot"]["tasks"]
        .as_array()
        .ok_or_else(|| format!("工作区快照缺少 tasks（{path_in_archive}）"))?;
    if tasks.len() as u64 != expected_tasks {
        return Err(format!(
            "工作区快照任务数不匹配（{path_in_archive}）：期望 {expected_tasks}，实际 {}",
            tasks.len()
        ));
    }
    let actual_entries: u64 = tasks
        .iter()
        .map(|task| task["entries"].as_array().map_or(0, |entries| entries.len() as u64))
        .sum();
    if actual_entries != expected_entries {
        return Err(format!(
            "工作区快照词条数不匹配（{path_in_archive}）：期望 {expected_entries}，实际 {actual_entries}"
        ));
    }
    Ok(())
}

pub fn verify_archive_file(path: &Path, expected_manifest: &Value) -> Result<(String, u64), String> {
    let mut file = File::open(path).map_err(|error| format!("校验时无法重新打开归档文件：{error}"))?;
    let metadata = file.metadata().map_err(|error| error.to_string())?;
    let total_size = metadata.len();
    if !metadata.is_file() || total_size == 0 || total_size > MAX_ARCHIVE_BYTES {
        return Err("归档文件大小异常，校验失败".into());
    }
    let mut raw_archive = Vec::with_capacity(total_size as usize);
    file.read_to_end(&mut raw_archive)
        .map_err(|error| format!("读取归档文件进行校验失败：{error}"))?;
    let archive_sha = sha256_hex(&raw_archive);

    let mut archive = ZipArchive::new(Cursor::new(&raw_archive))
        .map_err(|error| format!("归档 ZIP 结构损坏：{error}"))?;
    let expected_files = expected_manifest["files"]
        .as_array()
        .ok_or("归档清单缺少 files 列表")?;
    if archive.len() != expected_files.len() + 1 {
        return Err(format!(
            "归档文件数量不匹配：期望 {} 个，实际 {} 个",
            expected_files.len() + 1,
            archive.len()
        ));
    }

    let mut seen_names = HashSet::new();
    for index in 0..archive.len() {
        let entry = archive
            .by_index(index)
            .map_err(|error| format!("归档目录损坏：{error}"))?;
        if !seen_names.insert(entry.name().to_string()) {
            return Err(format!("归档内存在重复文件：{}", entry.name()));
        }
    }

    // Verify manifest.json round-trip
    let mut disk_manifest_bytes = Vec::new();
    {
        let mut entry = archive
            .by_name("archive-manifest.json")
            .map_err(|error| format!("归档缺少 archive-manifest.json：{error}"))?;
        entry
            .read_to_end(&mut disk_manifest_bytes)
            .map_err(|error| format!("读取 archive-manifest.json 失败：{error}"))?;
    }
    let disk_manifest: Value = serde_json::from_slice(&disk_manifest_bytes)
        .map_err(|error| format!("archive-manifest.json 解析失败：{error}"))?;
    if &disk_manifest != expected_manifest {
        return Err("磁盘读取的 archive-manifest.json 与导出内容不一致".into());
    }

    // Verify every single member file: CRC32 decompression + byteLength + SHA-256 + format-specific deep check
    for record in expected_files {
        let entry_path = record["path"].as_str().ok_or("归档清单条目缺少 path")?;
        let kind = record["kind"].as_str().ok_or("归档清单条目缺少 kind")?;
        let expected_sha = record["sha256"].as_str().ok_or("归档清单条目缺少 sha256")?;
        let expected_len = record["byteLength"].as_u64().ok_or("归档清单条目缺少 byteLength")?;

        let mut entry = archive
            .by_name(entry_path)
            .map_err(|error| format!("归档缺少文件 {entry_path}：{error}"))?;
        let mut data = Vec::new();
        entry
            .read_to_end(&mut data)
            .map_err(|error| format!("归档文件解压失败或 CRC 校验不通过 {entry_path}：{error}"))?;
        if data.len() as u64 != expected_len {
            return Err(format!(
                "归档文件大小不一致 {entry_path}：期望 {expected_len} 字节，实际 {} 字节",
                data.len()
            ));
        }
        let actual_sha = sha256_hex(&data);
        if actual_sha != expected_sha {
            return Err(format!("归档文件 SHA-256 校验失败：{entry_path}"));
        }
        match kind {
            "delivery-zip" => verify_nested_delivery_zip(entry_path, &data)?,
            "stats-excel" => verify_excel_bytes(entry_path, &data)?,
            "snapshot-json" => {
                let expected_tasks = record["taskCount"].as_u64().unwrap_or(0);
                let expected_entries = record["entryCount"].as_u64().unwrap_or(0);
                verify_snapshot_json(entry_path, &data, expected_tasks, expected_entries)?;
            }
            _ => {}
        }
    }

    Ok((archive_sha, total_size))
}

pub fn write_and_verify_archive(
    path: &Path,
    payload: &Value,
    app_version: &str,
) -> Result<Value, String> {
    let exported_at = payload["exportedAt"]
        .as_str()
        .filter(|v| !v.trim().is_empty())
        .ok_or("归档请求缺少导出时间")?;
    let excel_b64 = payload["excelBase64"]
        .as_str()
        .ok_or("归档请求缺少统计 Excel 数据")?;
    if excel_b64.len() > MAX_EXCEL_BYTES.div_ceil(3) * 4 {
        return Err("统计 Excel 超过 64 MiB 上限".into());
    }
    let excel_bytes = base64::engine::general_purpose::STANDARD
        .decode(excel_b64)
        .map_err(|_| "统计 Excel 数据编码无效")?;
    if excel_bytes.is_empty() || excel_bytes.len() > MAX_EXCEL_BYTES {
        return Err("统计 Excel 大小无效或超过 64 MiB".into());
    }
    let excel_name = payload["excelFileName"]
        .as_str()
        .filter(|name| name.ends_with(".xlsx") && !name.contains('/') && !name.contains('\\'))
        .unwrap_or("统计与译文汇总.xlsx");
    verify_excel_bytes(excel_name, &excel_bytes)?;

    let spaces = payload["spaces"]
        .as_array()
        .filter(|items| !items.is_empty())
        .ok_or("当前没有可归档的语言空间数据")?;

    let mut members: Vec<(String, Vec<u8>, Value)> = Vec::new();
    let mut used_paths = HashSet::new();
    let mut total_tasks: u64 = 0;
    let mut total_entries: u64 = 0;
    let mut delivery_count: u64 = 0;
    let mut snapshot_count: u64 = 0;

    // 1. Add Statistics Excel
    used_paths.insert(excel_name.to_lowercase());
    members.push((
        excel_name.to_string(),
        excel_bytes.clone(),
        json!({
            "path": excel_name,
            "kind": "stats-excel",
            "byteLength": excel_bytes.len(),
            "sha256": sha256_hex(&excel_bytes)
        }),
    ));

    // 2. Add each space's full snapshot JSON + Scheme-A standard delivery ZIPs
    for space in spaces {
        let space_id_raw = space["spaceId"].as_str().unwrap_or("default");
        let safe_space = sanitize_segment(space_id_raw, "default");
        let snapshot_obj = space
            .get("snapshot")
            .filter(|v| v.is_object())
            .ok_or_else(|| format!("语言空间 {safe_space} 缺少完整快照"))?;
        let tasks = snapshot_obj["tasks"]
            .as_array()
            .filter(|items| !items.is_empty())
            .ok_or_else(|| format!("语言空间 {safe_space} 没有有效任务"))?;
        let task_count = tasks.len() as u64;
        let entry_count: u64 = tasks
            .iter()
            .map(|task| task["entries"].as_array().map_or(0, |entries| entries.len() as u64))
            .sum();
        total_tasks += task_count;
        total_entries += entry_count;

        let snapshot_doc = json!({
            "format": "mida-workspace-snapshot",
            "formatVersion": 1,
            "exportedAt": exported_at,
            "appVersion": app_version,
            "spaceId": space_id_raw,
            "snapshot": snapshot_obj
        });
        let snapshot_bytes = serde_json::to_vec_pretty(&snapshot_doc)
            .map_err(|error| format!("序列化工作区快照失败（{safe_space}）：{error}"))?;
        let snapshot_path = format!("snapshots/{safe_space}.json");
        if !used_paths.insert(snapshot_path.to_lowercase()) {
            return Err(format!("归档快照路径冲突：{snapshot_path}"));
        }
        snapshot_count += 1;
        members.push((
            snapshot_path.clone(),
            snapshot_bytes.clone(),
            json!({
                "path": snapshot_path,
                "kind": "snapshot-json",
                "spaceId": space_id_raw,
                "taskCount": task_count,
                "entryCount": entry_count,
                "byteLength": snapshot_bytes.len(),
                "sha256": sha256_hex(&snapshot_bytes)
            }),
        ));

        let deliveries = space["deliveries"]
            .as_array()
            .ok_or_else(|| format!("语言空间 {safe_space} 缺少标准交付包列表"))?;
        for (idx, delivery_doc) in deliveries.iter().enumerate() {
            let zip_bytes = build_delivery_zip_bytes(delivery_doc)?;
            let kind = delivery_kind(delivery_doc);
            let lang = sanitize_segment(
                delivery_doc["tasks"][0]["language"].as_str().unwrap_or("lang"),
                "lang",
            );
            let state = sanitize_segment(
                delivery_doc["deliveryState"].as_str().unwrap_or("draft"),
                "draft",
            );
            let pkg_id = sanitize_segment(
                delivery_doc["packageId"].as_str().unwrap_or("pkg"),
                &format!("pkg-{idx}"),
            );
            let delivery_path = format!("deliveries/{safe_space}/{kind}-{lang}-{state}.{pkg_id}.zip");
            if !used_paths.insert(delivery_path.to_lowercase()) {
                return Err(format!("归档交付包路径冲突：{delivery_path}"));
            }
            delivery_count += 1;
            members.push((
                delivery_path.clone(),
                zip_bytes.clone(),
                json!({
                    "path": delivery_path,
                    "kind": "delivery-zip",
                    "spaceId": space_id_raw,
                    "language": lang,
                    "deliveryKind": kind,
                    "deliveryState": state,
                    "byteLength": zip_bytes.len(),
                    "sha256": sha256_hex(&zip_bytes)
                }),
            ));
        }
    }

    let file_entries: Vec<Value> = members.iter().map(|(_, _, meta)| meta.clone()).collect();
    let manifest = json!({
        "format": "mida-workspace-archive",
        "formatVersion": 1,
        "exportedAt": exported_at,
        "appVersion": app_version,
        "summary": {
            "spaceCount": spaces.len(),
            "snapshotCount": snapshot_count,
            "deliveryCount": delivery_count,
            "totalTasks": total_tasks,
            "totalEntries": total_entries
        },
        "files": file_entries
    });
    let manifest_bytes = serde_json::to_vec_pretty(&manifest)
        .map_err(|error| format!("序列化归档清单失败：{error}"))?;

    let parent = path.parent().ok_or("归档保存目录无效")?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)
        .map_err(|error| format!("无法在目标目录创建临时归档文件：{error}"))?;
    {
        let mut writer = ZipWriter::new(temporary.as_file_mut());
        let deflate = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);

        writer
            .start_file("archive-manifest.json", deflate)
            .map_err(|error| format!("写入归档清单失败：{error}"))?;
        writer
            .write_all(&manifest_bytes)
            .map_err(|error| format!("写入归档清单数据失败：{error}"))?;

        for (member_path, data, meta) in &members {
            let options = if meta["kind"] == "delivery-zip" || meta["kind"] == "stats-excel" {
                stored
            } else {
                deflate
            };
            writer
                .start_file(member_path, options)
                .map_err(|error| format!("写入归档条目 {member_path} 失败：{error}"))?;
            writer
                .write_all(data)
                .map_err(|error| format!("写入归档数据 {member_path} 失败：{error}"))?;
        }
        writer
            .finish()
            .map_err(|error| format!("封口归档压缩包失败：{error}"))?;
    }
    temporary
        .as_file()
        .sync_all()
        .map_err(|error| format!("落盘同步归档文件失败：{error}"))?;

    // Verify BEFORE persisting to final destination so partial/corrupt files never reach final path
    verify_archive_file(temporary.path(), &manifest)?;

    // Persist atomically to final user-selected path
    temporary
        .persist(path)
        .map_err(|error| format!("保存归档文件到目标位置失败：{error}"))?;

    // Re-open final persisted file on disk for final post-export integrity verification!
    let (archive_sha, archive_bytes) = verify_archive_file(path, &manifest)?;

    Ok(json!({
        "path": path.to_string_lossy(),
        "verified": true,
        "sha256": archive_sha,
        "byteLength": archive_bytes,
        "spaceCount": spaces.len(),
        "snapshotCount": snapshot_count,
        "deliveryCount": delivery_count,
        "totalTasks": total_tasks,
        "totalEntries": total_entries
    }))
}

#[tauri::command]
pub async fn export_workspace_archive(
    app: tauri::AppHandle,
    payload: Value,
    operation_id: Option<String>,
) -> Result<Option<Value>, String> {
    crate::diagnostics::logged("export_workspace_archive", operation_id, async {
        let app_version = app.package_info().version.to_string();
        tauri::async_runtime::spawn_blocking(move || {
            let default_name = payload["archiveFileName"]
                .as_str()
                .filter(|name| {
                    name.len() <= 160
                        && name.ends_with(".zip")
                        && !name.contains('/')
                        && !name.contains('\\')
                })
                .unwrap_or("MIDA-工作区归档备份.zip")
                .to_string();
            let selected = app
                .dialog()
                .file()
                .set_title("导出归档备份（校验通过后将清空工作区）")
                .set_file_name(default_name)
                .add_filter("归档备份 ZIP", &["zip"])
                .blocking_save_file();
            let Some(selected) = selected else {
                return Ok(None);
            };
            let path = selected.into_path().map_err(|error| error.to_string())?;
            if !path
                .extension()
                .and_then(|value| value.to_str())
                .is_some_and(|value| value.eq_ignore_ascii_case("zip"))
            {
                return Err("归档文件必须使用 .zip 扩展名".into());
            }
            crate::media::safe_path(&path)?;
            let result = write_and_verify_archive(&path, &payload, &app_version)?;
            Ok(Some(result))
        })
        .await
        .map_err(|error| error.to_string())?
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn minimal_xlsx() -> Vec<u8> {
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut writer = ZipWriter::new(&mut cursor);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            writer.start_file("[Content_Types].xml", opts).unwrap();
            writer.write_all(b"<?xml version=\"1.0\"?><Types/>").unwrap();
            writer.start_file("xl/workbook.xml", opts).unwrap();
            writer.write_all(b"<?xml version=\"1.0\"?><workbook/>").unwrap();
            writer.start_file("xl/worksheets/sheet1.xml", opts).unwrap();
            writer.write_all(b"<?xml version=\"1.0\"?><worksheet/>").unwrap();
            writer.finish().unwrap();
        }
        cursor.into_inner()
    }

    #[test]
    fn verify_detects_corrupted_archive_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("archive.zip");
        let excel = minimal_xlsx();
        let payload = json!({
            "exportedAt": "2026-12-19T06:00:00.000Z",
            "excelFileName": "stats.xlsx",
            "excelBase64": base64::engine::general_purpose::STANDARD.encode(&excel),
            "spaces": [{
                "spaceId": "en",
                "snapshot": {
                    "tasks": [{
                        "partName": "C1_P1",
                        "language": "en",
                        "entries": [{"key": "K1", "currentSource": "你好", "translation": "Hello"}]
                    }]
                },
                "deliveries": []
            }]
        });
        let result = write_and_verify_archive(&path, &payload, "1.0.14").unwrap();
        assert_eq!(result["verified"], json!(true));
        assert_eq!(result["snapshotCount"], json!(1));
        assert_eq!(result["totalEntries"], json!(1));

        // Read manifest from disk, then corrupt a byte inside the archive and assert verify fails
        let original = std::fs::read(&path).unwrap();
        let mut z = ZipArchive::new(Cursor::new(&original)).unwrap();
        let mut manifest_bytes = Vec::new();
        z.by_name("archive-manifest.json").unwrap().read_to_end(&mut manifest_bytes).unwrap();
        let manifest: Value = serde_json::from_slice(&manifest_bytes).unwrap();

        let mut corrupted = original.clone();
        let mid = corrupted.len() / 2;
        corrupted[mid] ^= 0xFF;
        std::fs::write(&path, &corrupted).unwrap();
        assert!(verify_archive_file(&path, &manifest).is_err());
    }
}

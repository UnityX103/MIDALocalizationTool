use super::*;
#[derive(Default)]
struct Library {
    records: Vec<Value>,
    pins: HashSet<[String; 4]>,
    pairs: HashSet<[String; 5]>,
    retired: Vec<Value>,
}

fn load(root: &Path) -> Result<Library, String> {
    let path = root.join("recordings.json");
    safe_path(&path)?;
    if !path.exists() {
        return Ok(Library::default());
    }
    let data = read_media_json(&path)?;
    if data["version"] != 1 {
        return Err("共享录制索引版本无效".into());
    }
    Ok(Library {
        records: serde_json::from_value(data["records"].clone())
            .map_err(|error| error.to_string())?,
        pins: serde_json::from_value(data["pins"].clone()).map_err(|error| error.to_string())?,
        pairs: serde_json::from_value(data["pairs"].clone()).map_err(|error| error.to_string())?,
        retired: serde_json::from_value(data["retired"].clone())
            .map_err(|error| error.to_string())?,
    })
}

fn sync_dir(path: &Path) -> Result<(), String> {
    #[cfg(not(windows))]
    File::open(path)
        .and_then(|file| file.sync_all())
        .map_err(|error| error.to_string())?;
    #[cfg(windows)]
    let _ = path;
    Ok(())
}

// A single atomic replacement publishes the complete selection across languages.
fn save(root: &Path, library: &Library) -> Result<bool, String> {
    ensure_directory(root)?;
    let mut temporary = tempfile::NamedTempFile::new_in(root).map_err(|error| error.to_string())?;
    serde_json::to_writer(&mut temporary, &json!({
        "version":1,"records":library.records,"pins":library.pins,"pairs":library.pairs,"retired":library.retired
    })).map_err(|error| error.to_string())?;
    temporary
        .as_file()
        .sync_all()
        .map_err(|error| error.to_string())?;
    temporary
        .persist(root.join("recordings.json"))
        .map_err(|error| error.to_string())?;
    Ok(sync_dir(root).is_ok())
}

fn recording_time(value: &Value) -> Option<&str> {
    let time = value.as_str()?;
    let bytes = time.as_bytes();
    if bytes.len() != 28 {
        return None;
    }
    for (index, byte) in bytes.iter().enumerate() {
        let separator = match index {
            4 | 7 => b'-',
            10 => b'T',
            13 | 16 => b':',
            19 => b'.',
            27 => b'Z',
            _ if byte.is_ascii_digit() => continue,
            _ => return None,
        };
        if *byte != separator {
            return None;
        }
    }
    let number = |start, end| time.get(start..end)?.parse::<u32>().ok();
    let (year, month, day) = (number(0, 4)?, number(5, 7)?, number(8, 10)?);
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        _ => return None,
    };
    (year > 0
        && day > 0
        && day <= max_day
        && number(11, 13)? < 24
        && number(14, 16)? < 60
        && number(17, 19)? < 60)
        .then_some(time)
}

fn pair_matches(record: &Value, candidate: &Value) -> bool {
    record["recordingId"] == candidate["recordingId"]
        && record["videoSha256"] == candidate["videoSha256"]
        && record["mapSha256"] == candidate["mapSha256"]
}

fn prepare(
    stage: &StagedImport,
    existing: &[Value],
    pairs: &HashSet<[String; 5]>,
) -> Result<Vec<Value>, String> {
    if !stage.preview_bundle || stage.previews.is_empty() {
        return Err("仅独立视频包可以发布到视频库".into());
    }
    let mut plan = Vec::with_capacity(stage.previews.len());
    for (part, candidate) in &stage.previews {
        if candidate["mode"] == VIDEO_ONLY {
            plan.push(json!({"partName":part,"action":"archive"}));
            continue;
        }
        let records: Vec<_> = existing
            .iter()
            .filter(|record| {
                record["projectId"] == stage.project_id
                    && record["partName"] == *part
                    && record["mode"] != VIDEO_ONLY
            })
            .collect();
        let conflicts = pairs.iter().any(|[project, name, recording, video, map]| {
            project == &stage.project_id
                && name == part
                && candidate["recordingId"] == *recording
                && (candidate["videoSha256"] != *video || candidate["mapSha256"] != *map)
        });
        if conflicts
            || records.iter().any(|record| {
                record["recordingId"] == candidate["recordingId"]
                    && !pair_matches(record, candidate)
            })
        {
            return Err(format!("{part} 的录制 ID 已存在，但视频或映射内容不同"));
        }
        let active = records
            .iter()
            .copied()
            .find(|record| record["activeRecording"] == true);
        let legacy = records.iter().copied().max_by_key(|record| {
            (
                recording_time(&record["recordedAtUtc"]),
                record["recordingId"].as_str(),
                record["videoSha256"].as_str(),
            )
        });
        let baseline = active.or(legacy);
        let timestamp = recording_time(&candidate["recordedAtUtc"]);
        let previous = baseline.and_then(|record| recording_time(&record["recordedAtUtc"]));
        let tied = active.is_none()
            && baseline.is_some_and(|baseline| {
                records.iter().any(|other| {
                    other["recordingId"] != baseline["recordingId"]
                        && recording_time(&other["recordedAtUtc"]) == previous
                })
            });
        let same = baseline.is_some_and(|record| record["recordingId"] == candidate["recordingId"])
            && !tied;
        let action = if same {
            if active.is_some_and(|record| record["available"] != false) {
                "reuse"
            } else {
                "activate"
            }
        } else if baseline.is_none() {
            if timestamp.is_some() {
                "activate"
            } else {
                "archive"
            }
        } else if previous.is_some() && timestamp < previous {
            "older"
        } else if timestamp.is_some() && timestamp > previous {
            "replace"
        } else {
            "ambiguous"
        };
        let mut item = json!({"partName":part,"action":action});
        if let Some(record) = baseline {
            item["currentRecordingId"] = record["recordingId"].clone();
            item["currentVideoSha256"] = record["videoSha256"].clone();
            item["currentMapSha256"] = record["mapSha256"].clone();
            item["currentTimeKnown"] = json!(previous.is_some());
        }
        if action == "ambiguous" {
            item["canReplace"] = json!(true);
        }
        plan.push(item);
    }
    Ok(plan)
}

fn legacy_archive(root: &Path, bundle: &str) -> Result<PathBuf, String> {
    if !valid_uuid(bundle) {
        return Err("视频包标识无效".into());
    }
    Ok(root.join("archives").join(bundle))
}

fn managed_archive(root: &Path, bundle: &str) -> Result<PathBuf, String> {
    if !valid_uuid(bundle) {
        return Err("视频包标识无效".into());
    }
    Ok(root.join("shared-recordings").join(bundle))
}

fn record_identity(record: &Value) -> Result<[String; 4], String> {
    Ok([
        text(record, "projectId")?.to_owned(),
        text(record, "partName")?.to_owned(),
        text(record, "recordingId")?.to_owned(),
        text(record, "videoSha256")?.to_owned(),
    ])
}

fn record_directory(root: &Path, record: &Value) -> Result<PathBuf, String> {
    let [project, part, _, _] = record_identity(record)?;
    recording_directory(
        &archive_for_record(root, record)?,
        &project,
        &part,
        text(record, "mediaId")?,
    )
}

fn archive_for_record(root: &Path, record: &Value) -> Result<PathBuf, String> {
    let bundle = text(record, "libraryBundle")?;
    if record["legacyArchive"] == true {
        legacy_archive(root, bundle)
    } else {
        managed_archive(root, bundle)
    }
}

pub fn list_library(root: &Path, project: Option<&str>) -> Result<Vec<Value>, String> {
    let mut result = Vec::new();
    for archive in media_subdirectories(&root.join("archives"))? {
        let Some(id) = archive
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|id| valid_uuid(id))
        else {
            continue;
        };
        let mut records = list_recordings(&archive, project, "", true)?;
        for record in &mut records {
            record["libraryBundle"] = json!(id);
        }
        result.extend(records);
    }
    for mut record in load(root)?.records {
        if project.is_some_and(|id| record["projectId"] != id) {
            continue;
        }
        let directory = record_directory(root, &record)?;
        let metadata = if record["mode"] == VIDEO_ONLY {
            VIDEO_INFO_FILE
        } else {
            "dialogue-map.json"
        };
        let video = directory.join("video.mp4");
        safe_path(&video)?;
        let available = video.is_file()
            && read_media_bytes(&directory.join(metadata)).is_ok_and(|bytes| {
                metadata == VIDEO_INFO_FILE || record["mapSha256"] == package_hash(&bytes)
            });
        if available || record["activeRecording"] == true {
            record["available"] = json!(available);
            result.push(record);
        }
    }
    Ok(result)
}

pub fn resolve_library(
    root: &Path,
    bundle: &str,
    project: &str,
    part: &str,
    recording: &str,
    media_id: &str,
) -> Result<(PathBuf, PathBuf, Value), String> {
    let managed = load(root)?.records.into_iter().find(|record| {
        record["libraryBundle"] == bundle
            && record["projectId"] == project
            && record["partName"] == part
            && record["recordingId"] == recording
            && record["mediaId"] == media_id
    });
    let archive = match managed.as_ref() {
        Some(record) => archive_for_record(root, record)?,
        None => legacy_archive(root, bundle)?,
    };
    let (video, map) = resolve(&archive, project, part, recording, media_id)?;
    if let Some(record) = managed.filter(|record| record["mode"] != VIDEO_ONLY) {
        let metadata = video.with_file_name("dialogue-map.json");
        if record["mapSha256"] != package_hash(&read_media_bytes(&metadata)?) {
            return Err("视频映射缺失或校验失败".into());
        }
    }
    Ok((archive, video, map))
}

pub fn pin_recording(root: &Path, identities: Vec<[String; 4]>) -> Result<(), String> {
    if identities.len() > 100
        || identities.iter().any(|identity| {
            identity[0].trim().is_empty()
                || identity[0].chars().any(char::is_control)
                || !crate::package::valid_part(&identity[1])
                || !valid_uuid(&identity[2])
                || !crate::package::valid_hash(Some(&json!(identity[3])))
        })
    {
        return Err("录像标注身份无效".into());
    }
    let mut library = load(root)?;
    let previous = library.pins.len();
    library.pins.extend(identities);
    if library.pins.len() != previous && !save(root, &library)? {
        return Err("无法确认录像标注的缓存保护已保存".into());
    }
    Ok(())
}

pub fn preview_library(
    root: &Path,
    stage: &StagedImport,
    mut legacy: Vec<Value>,
) -> Result<Vec<Value>, String> {
    legacy.extend(list_library(root, Some(&stage.project_id))?);
    prepare(stage, &legacy, &load(root)?.pairs)
}

fn verify_staged(stage: &StagedImport, record: &Value) -> Result<(), String> {
    let directory = stage.directory.join(text(record, "mediaId")?);
    let metadata = if record["mode"] == VIDEO_ONLY {
        VIDEO_INFO_FILE
    } else {
        "dialogue-map.json"
    };
    let bytes = read_media_bytes(&directory.join(metadata))?;
    if metadata == "dialogue-map.json" && record["mapSha256"] != package_hash(&bytes) {
        return Err("预览映射校验失败".into());
    }
    let video = directory.join("video.mp4");
    safe_path(&video)?;
    let file = File::open(video).map_err(|error| error.to_string())?;
    let length = file.metadata().map_err(|error| error.to_string())?.len();
    if length == 0 || length > MAX_VIDEO_BYTES {
        return Err("预览视频长度无效".into());
    }
    let mut digest = Sha256::new();
    let size = std::io::copy(&mut file.take(MAX_VIDEO_BYTES + 1), &mut digest)
        .map_err(|error| error.to_string())?;
    if length != size || record["videoSha256"] != format!("{:x}", digest.finalize()) {
        return Err("预览视频校验失败".into());
    }
    Ok(())
}

pub fn publish_library(
    root: &Path,
    stage: &StagedImport,
    mut legacy: Vec<Value>,
    requested: &[Value],
    overrides: &[String],
) -> Result<bool, String> {
    let shared = list_library(root, Some(&stage.project_id))?;
    legacy.extend(shared.iter().cloned());
    let mut library = load(root)?;
    let plan = prepare(stage, &legacy, &library.pairs)?;
    if plan != requested
        || overrides.iter().any(|part| {
            !plan
                .iter()
                .any(|item| item["partName"] == *part && item["canReplace"] == true)
        })
    {
        return Err("录制状态已变化，请重新导入并确认".into());
    }
    let mut additions = HashSet::new();
    for item in plan {
        let part = text(&item, "partName")?;
        let action = text(&item, "action")?;
        if matches!(action, "reuse" | "older")
            || action == "ambiguous" && !overrides.iter().any(|name| name == part)
        {
            continue;
        }
        let candidate = &stage.previews[part];
        if candidate["mode"] != VIDEO_ONLY {
            library.pairs.insert([
                stage.project_id.clone(),
                part.to_owned(),
                text(candidate, "recordingId")?.to_owned(),
                text(candidate, "videoSha256")?.to_owned(),
                text(candidate, "mapSha256")?.to_owned(),
            ]);
        }
        let active = action != "archive";
        let duplicate = shared.iter().find(|record| {
            record["partName"] == part
                && record["available"] != false
                && (record["mode"] == VIDEO_ONLY) == (candidate["mode"] == VIDEO_ONLY)
                && pair_matches(record, candidate)
        });
        let existing = duplicate.map(|record| record["mediaId"].clone());
        if !active && duplicate.is_some() {
            continue;
        }
        if active {
            if let Some(index) = library.records.iter().position(|record| {
                record["projectId"] == stage.project_id
                    && record["partName"] == part
                    && record["activeRecording"] == true
            }) {
                let previous = &mut library.records[index];
                previous["activeRecording"] = json!(false);
                if previous["managedActive"] == true
                    && previous["chapterMapped"] != true
                    && !library.pins.contains(&record_identity(previous)?)
                {
                    // An active duplicate cannot be chosen after its index reports missing media.
                    library.retired.push(library.records.remove(index));
                }
            }
        }
        if let Some(id) = existing {
            if let Some(record) = library
                .records
                .iter_mut()
                .find(|record| record["mediaId"] == id)
            {
                record["activeRecording"] = json!(active);
                continue;
            }
            if let Some(duplicate) = duplicate {
                let mut record = duplicate.clone();
                record["activeRecording"] = json!(true);
                record["legacyArchive"] = json!(true);
                library.records.push(record);
                continue;
            }
        }
        verify_staged(stage, candidate)?;
        let mut record = candidate.clone();
        record["mode"] = json!(if candidate["mode"] == VIDEO_ONLY {
            VIDEO_ONLY
        } else {
            "mapped"
        });
        record["projectId"] = json!(stage.project_id);
        record["partName"] = json!(part);
        record["libraryBundle"] = json!(stage.token);
        record["spaceId"] = json!("");
        record["shared"] = json!(true);
        record["activeRecording"] = json!(active);
        record["managedActive"] = json!(active);
        // Archived legacy records have no tracked ownership. Keep them in their original location.
        additions.insert(part.to_owned());
        library.records.push(record);
    }

    let archive = managed_archive(root, &stage.token)?;
    let mut promoted = Vec::new();
    if !additions.is_empty() {
        promoted = promote_recordings(&archive, stage, |part, _| additions.contains(part))?;
    }
    let commit = (|| {
        for directory in &promoted {
            for parent in directory.ancestors().take(6) {
                sync_dir(parent)?;
            }
        }
        if !promoted.is_empty() {
            sync_dir(&root.join("shared-recordings"))?;
            sync_dir(root)?;
            sync_dir(root.parent().ok_or("共享录制父目录无效")?)?;
        }
        save(root, &library)
    })();
    let synced = match commit {
        Ok(synced) => synced,
        Err(error) => {
            rollback(stage, &promoted);
            return Err(error);
        }
    };
    if !synced {
        return Ok(true);
    }
    Ok(reap_retired(root, &mut library))
}

fn reap_retired(root: &Path, library: &mut Library) -> bool {
    if library.retired.is_empty() {
        return false;
    }
    let mut pending = Vec::new();
    for record in library.retired.drain(..) {
        if record_directory(root, &record)
            .and_then(|path| remove_tree(&path))
            .is_err()
        {
            pending.push(record);
        }
    }
    library.retired = pending;
    let cleanup_pending = !library.retired.is_empty();
    let _ = save(root, library);
    cleanup_pending
}

pub fn retry_cleanup(root: &Path) -> Result<(), String> {
    let mut library = load(root)?;
    if !library.retired.is_empty() {
        sync_dir(root)?;
        let _ = reap_retired(root, &mut library);
    }
    Ok(())
}

import hashlib
import json
import os
import re
import shutil
import sqlite3
import threading
import time
from contextlib import contextmanager
from datetime import date
from pathlib import Path
from uuid import uuid4

from package_io import (CHUNK_BYTES, MAX_ENTRY_BYTES, MAX_VIDEO_BYTES, MAX_ZIP_BYTES, PREVIEW_BUNDLE, VIDEO_ONLY,
                        RECORDING_UUID, parse_json, part_asset_path, read_package, valid_hash, valid_text)


class MediaError(ValueError):
    def __init__(self, message, status=400):
        super().__init__(message)
        self.status = status


def opaque_id(value):
    return isinstance(value, str) and re.fullmatch('[0-9a-f]{32}', value) is not None


def media_suffixes(record):
    return ('.mp4',) if record.get('mode') == VIDEO_ONLY else ('.mp4', '.json')


def recording_time(value):
    if not isinstance(value, str):
        return None
    match = re.fullmatch(r'([0-9]{4})-([0-9]{2})-([0-9]{2})T([0-9]{2}):([0-9]{2}):([0-9]{2})\.([0-9]{7})Z', value)
    if not match:
        return None
    year, month, day, hour, minute, second, _ = map(int, match.groups())
    try:
        date(year, month, day)
    except ValueError:
        return None
    return value if hour < 24 and minute < 60 and second < 60 else None


def recording_plan(project_id, candidates, existing, known_pairs):
    plan = []
    for part, candidate in sorted(candidates.items()):
        records = [record for record in existing
                   if record['projectId'] == project_id and record['partName'] == part
                   and record['mode'] != VIDEO_ONLY]
        current = next((record for record in records if record.get('activeRecording')), None)
        legacy = max(records, key=lambda record: (recording_time(record.get('recordedAtUtc')) or '',
                                                  record['recordingId'], record['videoSha256']), default=None)
        baseline = current or legacy
        if candidate.get('mode') == VIDEO_ONLY:
            plan.append({'partName': part, 'action': 'archive'})
            continue
        identity = (candidate['sha256'], candidate['mapSha256'])
        known = known_pairs.get((part, candidate['recordingId']))
        if ((known is not None and known != identity) or any(record['recordingId'] == candidate['recordingId']
                and (record['videoSha256'], record['mapSha256']) != identity for record in records)):
            raise MediaError(f'{part} 的录制 ID 已存在，但视频或映射内容不同', 409)
        timestamp = recording_time(candidate.get('recordedAtUtc'))
        previous = recording_time(baseline.get('recordedAtUtc')) if baseline else None
        legacy_tie = not current and baseline and any(
            record['recordingId'] != baseline['recordingId']
            and recording_time(record.get('recordedAtUtc')) == previous for record in records)
        same = baseline and baseline['recordingId'] == candidate['recordingId'] and not legacy_tie
        could_choose = False
        if same:
            action = 'reuse' if current and current.get('available', True) else 'activate'
        elif not baseline:
            action = 'activate' if timestamp else 'archive'
        elif previous and (not timestamp or timestamp < previous):
            action = 'older'
        elif timestamp and (not previous or timestamp > previous):
            action = 'replace'
        else:
            action, could_choose = 'ambiguous', True
        item = {'partName': part, 'action': action}
        if baseline:
            item.update(currentRecordingId=baseline['recordingId'], currentVideoSha256=baseline['videoSha256'],
                        currentMapSha256=baseline['mapSha256'], currentTimeKnown=previous is not None)
        if could_choose:
            item['canReplace'] = True
        plan.append(item)
    return plan


def sync_directory(path):
    if os.name == 'nt':
        return
    descriptor = os.open(path, os.O_RDONLY)
    try:
        os.fsync(descriptor)
    finally:
        os.close(descriptor)


@contextmanager
def process_lock(handle):
    if os.name == 'nt':
        import msvcrt
        handle.seek(0, 2)
        if handle.tell() == 0:
            handle.write(b'\0')
            handle.flush()
        handle.seek(0)
        msvcrt.locking(handle.fileno(), msvcrt.LK_LOCK, 1)
        try:
            yield
        finally:
            handle.seek(0)
            msvcrt.locking(handle.fileno(), msvcrt.LK_UNLCK, 1)
    else:
        import fcntl
        fcntl.flock(handle.fileno(), fcntl.LOCK_EX)
        try:
            yield
        finally:
            fcntl.flock(handle.fileno(), fcntl.LOCK_UN)


class MediaStore:
    def __init__(self, output_directory, library=False):
        self.library = library
        self.root = Path(output_directory) / '.media-cache'
        self.root.mkdir(parents=True, exist_ok=True)
        if self.root.is_symlink():
            raise ValueError('媒体缓存目录不能是符号链接')
        self.root = self.root.resolve()
        self.staging = self.root / 'staging'
        self.objects = self.root / 'objects'
        for directory in (self.staging, self.objects):
            directory.mkdir(exist_ok=True)
            if directory.is_symlink():
                raise ValueError('媒体缓存子目录不能是符号链接')
        self.mutex = threading.RLock()
        self.lock_path = self.root / 'store.lock'
        self.database_path = self.root / 'store.sqlite3'
        with self.locked() as database:
            database.executescript('''
                CREATE TABLE IF NOT EXISTS imports (
                    token TEXT PRIMARY KEY, project_id TEXT NOT NULL,
                    state TEXT NOT NULL, parts TEXT NOT NULL, records TEXT NOT NULL,
                    baseline TEXT NOT NULL, created REAL NOT NULL
                );
                CREATE TABLE IF NOT EXISTS current_parts (
                    project_id TEXT NOT NULL, part_name TEXT NOT NULL,
                    revision INTEGER NOT NULL, token TEXT NOT NULL,
                    media_id TEXT UNIQUE, record TEXT,
                    PRIMARY KEY (project_id, part_name)
                );
                CREATE TABLE IF NOT EXISTS garbage (
                    media_id TEXT PRIMARY KEY, token TEXT NOT NULL,
                    project_id TEXT NOT NULL, part_name TEXT NOT NULL
                );
                CREATE TABLE IF NOT EXISTS active_recordings (
                    project_id TEXT NOT NULL, part_name TEXT NOT NULL, media_id TEXT NOT NULL UNIQUE,
                    PRIMARY KEY (project_id, part_name)
                );
                CREATE TABLE IF NOT EXISTS recording_pins (
                    project_id TEXT NOT NULL, part_name TEXT NOT NULL, recording_id TEXT NOT NULL, sha256 TEXT NOT NULL,
                    PRIMARY KEY (project_id, part_name, recording_id, sha256)
                );
                CREATE TABLE IF NOT EXISTS published_bundles (
                    token TEXT PRIMARY KEY, project_id TEXT NOT NULL, selection TEXT NOT NULL
                );
                CREATE TABLE IF NOT EXISTS recording_pairs (
                    project_id TEXT NOT NULL, part_name TEXT NOT NULL, recording_id TEXT NOT NULL,
                    video_sha256 TEXT NOT NULL, map_sha256 TEXT NOT NULL,
                    PRIMARY KEY (project_id, part_name, recording_id)
                );
            ''')
            columns = {row['name'] for row in database.execute('PRAGMA table_info(imports)')}
            for name, definition in [('owner', "TEXT NOT NULL DEFAULT ''"), ('protected', 'INTEGER NOT NULL DEFAULT 0'),
                                     ('preview_bundle', 'INTEGER NOT NULL DEFAULT 0')]:
                if name not in columns:
                    database.execute(f'ALTER TABLE imports ADD COLUMN {name} {definition}')
            if 'owner' not in columns:
                # Previous versions could have durable browser references without a lease.
                database.execute("UPDATE imports SET protected=1 WHERE state='staged'")
            database.commit()
            self.cleanup_abandoned(database)
            self.cleanup_garbage(database)

    @contextmanager
    def locked(self):
        with self.mutex:
            if self.lock_path.is_symlink() or self.database_path.is_symlink():
                raise MediaError('媒体缓存索引路径无效', 500)
            with self.lock_path.open('a+b') as lock, process_lock(lock):
                database = None
                try:
                    database = sqlite3.connect(self.database_path, timeout=30)
                    database.row_factory = sqlite3.Row
                    database.execute('PRAGMA synchronous=FULL')
                    yield database
                finally:
                    if database is not None:
                        database.close()

    def stage_directory(self, token):
        if not opaque_id(token):
            raise MediaError('媒体导入 token 无效')
        path = self.staging / token
        if path.is_symlink() or path.resolve().parent != self.staging:
            raise MediaError('媒体暂存路径无效', 500)
        return path

    def object_path(self, media_id, suffix='.mp4'):
        if not opaque_id(media_id) or suffix not in ('.mp4', '.json'):
            raise MediaError('视频不存在或已清理', 404)
        path = self.objects / (media_id + suffix)
        if self.objects.is_symlink() or path.is_symlink() or path.resolve().parent != self.objects:
            raise MediaError('视频不存在或已清理', 404)
        return path

    def staged_path(self, token, media_id, suffix):
        if not opaque_id(media_id) or suffix not in ('.mp4', '.json'):
            raise MediaError('媒体标识无效')
        path = self.stage_directory(token) / (media_id + suffix)
        if path.is_symlink():
            raise MediaError('媒体暂存文件无效', 500)
        return path

    def revisions(self, database, project_id, parts):
        result = {}
        for part_name in parts:
            row = database.execute('SELECT revision FROM current_parts WHERE project_id=? AND part_name=?',
                                   (project_id, part_name)).fetchone()
            result[part_name] = row['revision'] if row else 0
        return result

    def import_stream(self, source, length, progress=lambda fraction, phase: None, owner=""):
        if not opaque_id(owner):
            raise MediaError("媒体客户端标识无效")
        if type(length) is not int or not 0 < length <= MAX_ZIP_BYTES:
            raise MediaError('上传长度为空或超过 2 GiB', 413)
        token = uuid4().hex
        with self.locked() as database:
            self.cleanup_abandoned(database)
            directory = self.stage_directory(token)
            directory.mkdir()
            database.execute('INSERT INTO imports (token,project_id,state,parts,records,baseline,created,owner) VALUES (?,?,?,?,?,?,?,?)',
                             (token, '', 'uploading', '[]', '{}', '{}', time.time(), owner))
            database.commit()
        upload = directory / 'upload.zip'
        registered = False
        try:
            remaining = length
            with upload.open('xb') as output:
                while remaining:
                    progress(0.2 * (length - remaining) / length, '上传压缩包')
                    chunk = source.read(min(CHUNK_BYTES, remaining))
                    if not chunk:
                        raise MediaError('上传文件内容不完整')
                    output.write(chunk)
                    remaining -= len(chunk)
            with upload.open('rb') as archive:
                result = read_package(archive, directory, lambda fraction, phase: progress(0.2 + 0.8 * fraction, phase))
            upload.unlink()
            project_id = result['manifest']['projectId']
            bundle = result['manifest']['format'] == PREVIEW_BUNDLE
            parts = list(result['previews'])
            records = {}
            for part_name, preview in result['previews'].items():
                media_id = preview['mediaId']
                video = self.staged_path(token, media_id, '.mp4')
                record = {'mediaId': media_id, 'recordingId': preview['recordingId'], 'byteLength': video.stat().st_size}
                if preview.get('mode') == VIDEO_ONLY:
                    record.update(mode=VIDEO_ONLY, sha256=preview['videoSha256'])
                    if 'displayName' in preview:
                        record['displayName'] = preview['displayName']
                else:
                    map_bytes = self.staged_path(token, media_id, '.json').read_bytes()
                    record.update(sha256=preview['map']['videoSha256'], mapSha256=hashlib.sha256(map_bytes).hexdigest(),
                                  mapByteLength=len(map_bytes), recordedAtUtc=preview['map'].get('recordedAtUtc'),
                                  chapterMapped=bool(preview['map'].get('chapterName') and any(
                                      e.get('sourceUnit') == preview['map']['chapterName'] for e in preview['map']['events'])))
                records[part_name] = record
                for suffix in media_suffixes(record):
                    path = self.staged_path(token, media_id, suffix)
                    with path.open('rb') as stored:
                        os.fsync(stored.fileno())
            sync_directory(directory)
            sync_directory(self.staging)
            progress(1, '校验完成')
            with self.locked() as database:
                baseline = self.revisions(database, project_id, parts)
                database.execute("UPDATE imports SET project_id=?,state='staged',parts=?,records=?,baseline=?,created=?,preview_bundle=? WHERE token=?",
                                 (project_id, json.dumps(parts), json.dumps(records), json.dumps(baseline), time.time(), bundle, token))
                database.commit()
                registered = True
            result['mediaImportToken'] = token
            if bundle:
                result.pop('previews')
                result['videoParts'] = parts
            return result
        finally:
            if not registered:
                with self.locked() as database:
                    shutil.rmtree(directory, ignore_errors=True)
                    database.execute('DELETE FROM imports WHERE token=?', (token,))
                    database.commit()

    def cleanup_abandoned(self, database):
        cutoff = time.time() - 24 * 3600
        # Protected tokens can be referenced by IndexedDB even after a long offline period.
        rows = database.execute("SELECT token FROM imports WHERE state IN ('uploading','staged') AND protected=0 AND created<?", (cutoff,)).fetchall()
        for row in rows:
            directory = self.stage_directory(row['token'])
            if directory.exists():
                shutil.rmtree(directory)
            database.execute("UPDATE imports SET state='discarded' WHERE token=?", (row['token'],))
        known = {row['token'] for row in database.execute('SELECT token FROM imports')}
        for directory in self.staging.iterdir():
            if opaque_id(directory.name) and directory.name not in known and not directory.is_symlink() and directory.is_dir() and directory.stat().st_mtime < cutoff:
                shutil.rmtree(directory)
        database.commit()

    def lease(self, token, owner, protect=False):
        if not opaque_id(owner) or type(protect) is not bool:
            raise MediaError('媒体租约参数无效')
        with self.locked() as database:
            row = self.get_import(database, token)
            if row['state'] != 'staged' or row['owner'] not in ('', owner):
                raise MediaError('媒体暂存不可续期或不属于当前客户端', 409)
            database.execute('UPDATE imports SET owner=?,created=?,protected=MAX(protected,?) WHERE token=?', (owner, time.time(), int(protect), token))
            database.commit()
            self.cleanup_abandoned(database)
            return {'ok': True}

    def reconcile(self, owner, tokens):
        if not opaque_id(owner) or not isinstance(tokens, list) or len(tokens) > 1000 or any(not opaque_id(token) for token in tokens):
            raise MediaError('媒体恢复参数无效')
        with self.locked() as database:
            for token in tokens:
                database.execute("UPDATE imports SET protected=1 WHERE token=? AND state='staged'", (token,))
            # Unfinished prepare operations are reclaimable once this client's durable
            # workspace has been inspected. A grace period protects concurrent commits.
            for row in database.execute("SELECT token,created FROM imports WHERE owner=? AND state='staged' AND protected=1", (owner,)).fetchall():
                if row['token'] not in tokens and row['created'] < time.time() - 60:
                    database.execute('UPDATE imports SET protected=0,created=0 WHERE token=?', (row['token'],))
            database.commit()
            self.cleanup_abandoned(database)
            return {'ok': True}

    def get_import(self, database, token):
        if not opaque_id(token):
            raise MediaError('媒体导入 token 无效')
        row = database.execute('SELECT * FROM imports WHERE token=?', (token,)).fetchone()
        if row is None:
            raise MediaError('媒体导入暂存不存在', 404)
        return row

    def verify_record(self, record, paths):
        video = paths['.mp4']
        if (not video.is_file() or video.is_symlink() or not 0 < record['byteLength'] <= MAX_VIDEO_BYTES
                or video.stat().st_size != record['byteLength']):
            raise MediaError('预览媒体已丢失或已清理', 404)
        digest = hashlib.sha256()
        count = 0
        with video.open('rb') as source:
            while True:
                chunk = source.read(CHUNK_BYTES)
                if not chunk:
                    break
                count += len(chunk)
                if count > record['byteLength']:
                    raise MediaError('预览视频长度发生变化', 409)
                digest.update(chunk)
        if count != record['byteLength'] or digest.hexdigest() != record['sha256']:
            raise MediaError('预览视频校验失败', 409)
        if record.get('mode') == VIDEO_ONLY:
            return
        mapping = paths['.json']
        if (not mapping.is_file() or mapping.is_symlink() or not 0 < record['mapByteLength'] <= MAX_ENTRY_BYTES
                or mapping.stat().st_size != record['mapByteLength']):
            raise MediaError('预览映射已丢失或已清理', 404)
        with mapping.open('rb') as source:
            content = source.read(MAX_ENTRY_BYTES + 1)
        if len(content) != record['mapByteLength'] or hashlib.sha256(content).hexdigest() != record['mapSha256']:
            raise MediaError('预览映射校验失败', 409)
        parse_json(content.decode('utf-8'))

    def cleanup_garbage(self, database, token=None):
        rows = database.execute('SELECT media_id, token FROM garbage' + (' WHERE token=?' if token else ''),
                                (token,) if token else ()).fetchall()
        pending = False
        for row in rows:
            if database.execute('SELECT 1 FROM current_parts WHERE media_id=?', (row['media_id'],)).fetchone():
                pending = True
                continue
            try:
                for suffix in ('.mp4', '.json'):
                    self.object_path(row['media_id'], suffix).unlink(missing_ok=True)
                sync_directory(self.objects)
            except (OSError, MediaError):
                pending = True
                continue
            database.execute('DELETE FROM garbage WHERE media_id=?', (row['media_id'],))
            database.commit()
        return pending

    def cleanup_stage(self, token):
        try:
            directory = self.stage_directory(token)
            if directory.exists():
                shutil.rmtree(directory)
                sync_directory(self.staging)
            return False
        except (OSError, MediaError):
            return True

    def preview_recordings(self, source, token, project_id, legacy):
        with source.locked() as incoming, self.locked() as database:
            row = source.get_import(incoming, token)
            if row['state'] != 'staged' or row['project_id'] != project_id or not row['preview_bundle']:
                raise MediaError('视频导入不存在或项目身份不一致', 409)
            return recording_plan(project_id, json.loads(row['records']),
                                  self.recordings(database, project_id, '') + legacy, self.known_pairs(database, project_id))

    def known_pairs(self, database, project_id):
        return {(row['part_name'], row['recording_id']): (row['video_sha256'], row['map_sha256'])
                for row in database.execute('SELECT * FROM recording_pairs WHERE project_id=?', (project_id,))}

    def pin_recordings(self, identities):
        if not isinstance(identities, list) or len(identities) > 100:
            raise MediaError('录像标注身份无效')
        for identity in identities:
            if (not isinstance(identity, list) or len(identity) != 4 or not valid_text(identity[0])
                    or not isinstance(identity[2], str)
                    or not RECORDING_UUID.fullmatch(identity[2]) or not valid_hash(identity[3])):
                raise MediaError('录像标注身份无效')
            part_asset_path(identity[1])
        with self.locked() as database:
            database.executemany('INSERT OR IGNORE INTO recording_pins VALUES (?,?,?,?)', identities)
            database.commit()

    def publish_recordings(self, source, token, project_id, plan, override, legacy):
        with source.locked() as incoming, self.locked() as database:
            selection = json.dumps([plan, sorted(override)], sort_keys=True)
            published = database.execute('SELECT project_id,selection FROM published_bundles WHERE token=?', (token,)).fetchone()
            if published:
                if (published['project_id'], published['selection']) != (project_id, selection):
                    raise MediaError('此视频导入已完成，不能更改确认范围', 409)
                return {'status': 'committed', 'cleanupPending': False}
            row = source.get_import(incoming, token)
            if row['state'] != 'staged' or row['project_id'] != project_id or not row['preview_bundle']:
                raise MediaError('视频导入不存在或项目身份不一致', 409)
            candidates = json.loads(row['records'])
            shared = self.recordings(database, project_id, '')
            actual = recording_plan(project_id, candidates, shared + legacy, self.known_pairs(database, project_id))
            if actual != plan or not set(override) <= {item['partName'] for item in actual if item.get('canReplace')}:
                raise MediaError('录制状态已变化，请重新导入并确认', 409)
            moves = []
            try:
                database.execute('BEGIN IMMEDIATE')
                for item in actual:
                    part, action = item['partName'], item['action']
                    if action in ('reuse', 'older') or action == 'ambiguous' and part not in override:
                        continue
                    record = dict(candidates[part], partName=part)
                    active = action != 'archive'
                    duplicate = next((existing for existing in shared if existing['partName'] == part
                                      and existing['recordingId'] == record['recordingId']
                                      and existing['videoSha256'] == record['sha256']
                                      and (record.get('mode') == VIDEO_ONLY) == (existing['mode'] == VIDEO_ONLY)
                                      and (record.get('mode') == VIDEO_ONLY or existing['mapSha256'] == record['mapSha256'])
                                      and existing.get('available', True)), None)
                    if duplicate:
                        media_id = duplicate['mediaId']
                    else:
                        media_id = record['mediaId']
                        paths = {suffix: source.staged_path(token, media_id, suffix) for suffix in media_suffixes(record)}
                        self.verify_record(record, paths)
                        for suffix, path in paths.items():
                            target = self.object_path(media_id, suffix)
                            if target.exists():
                                raise MediaError('媒体目标已存在', 409)
                            path.replace(target)
                            moves.append((target, path))
                        # Only newly installed active objects can be retired by this mechanism.
                        record['managedActive'] = active
                        key = f"{part}:{record['recordingId']}:{record['sha256']}"
                        database.execute('INSERT INTO current_parts VALUES (?,?,?,?,?,?)',
                                         (project_id, key + ':' + media_id, 1, token, media_id, json.dumps(record)))
                    if active:
                        old = database.execute('SELECT media_id FROM active_recordings WHERE project_id=? AND part_name=?',
                                               (project_id, part)).fetchone()
                        database.execute('INSERT OR REPLACE INTO active_recordings VALUES (?,?,?)', (project_id, part, media_id))
                        if old and old['media_id'] != media_id:
                            self.retire_recording(database, old['media_id'], token, project_id, part)
                    if record.get('mode') != VIDEO_ONLY:
                        database.execute('INSERT OR IGNORE INTO recording_pairs VALUES (?,?,?,?,?)',
                                         (project_id, part, record['recordingId'], record['sha256'], record['mapSha256']))
                sync_directory(self.objects)
                sync_directory(source.stage_directory(token))
                database.execute('INSERT INTO published_bundles VALUES (?,?,?)', (token, project_id, selection))
                database.commit()
            except BaseException:
                database.rollback()
                for target, path in reversed(moves):
                    target.replace(path)
                raise
            # The active index and published receipt are already durable.
            pending = False
            try:
                incoming.execute("UPDATE imports SET state='discarded' WHERE token=?", (token,))
                incoming.commit()
                pending = self.cleanup_garbage(database, token)
            except (OSError, sqlite3.Error):
                pending = True
            pending = source.cleanup_stage(token) or pending
            return {'status': 'committed', 'cleanupPending': pending}

    def retire_recording(self, database, media_id, token, project_id, part):
        row = database.execute('SELECT record FROM current_parts WHERE media_id=?', (media_id,)).fetchone()
        if not row:
            return
        record = json.loads(row['record'])
        pinned = database.execute('SELECT 1 FROM recording_pins WHERE project_id=? AND part_name=? AND recording_id=? AND sha256=?',
                                  (project_id, part, record['recordingId'], record['sha256'])).fetchone()
        if record.get('managedActive') and not record.get('chapterMapped') and not pinned:
            database.execute('DELETE FROM current_parts WHERE media_id=?', (media_id,))
            database.execute('INSERT OR IGNORE INTO garbage VALUES (?,?,?,?)', (media_id, token, project_id, part))

    def commit(self, token, project_id):
        if not valid_text(project_id):
            raise MediaError('缺少项目标识')
        with self.locked() as database:
            row = self.get_import(database, token)
            if row['project_id'] != project_id or bool(row['preview_bundle']) != self.library:
                raise MediaError('媒体导入项目或类型不匹配', 409)
            if row['state'] == 'discarded':
                raise MediaError('媒体导入已取消', 409)
            if row['state'] == 'staged':
                parts, records, baseline = json.loads(row['parts']), json.loads(row['records']), json.loads(row['baseline'])
                if self.revisions(database, project_id, parts) != baseline:
                    raise MediaError('同片段已由其他导入更新，请重新导入；旧媒体未修改', 409)
                for record in records.values():
                    paths = {}
                    for suffix in media_suffixes(record):
                        staged = self.staged_path(token, record['mediaId'], suffix)
                        target = self.object_path(record['mediaId'], suffix)
                        paths[suffix] = staged if staged.exists() else target
                    self.verify_record(record, paths)
                for record in records.values():
                    for suffix in media_suffixes(record):
                        staged = self.staged_path(token, record['mediaId'], suffix)
                        if staged.exists():
                            staged.replace(self.object_path(record['mediaId'], suffix))
                sync_directory(self.objects)
                sync_directory(self.stage_directory(token))
                try:
                    database.execute('BEGIN IMMEDIATE')
                    for part_name in parts:
                        previous = database.execute('SELECT media_id FROM current_parts WHERE project_id=? AND part_name=?',
                                                    (project_id, part_name)).fetchone()
                        if previous and previous['media_id']:
                            database.execute('INSERT OR IGNORE INTO garbage VALUES (?, ?, ?, ?)',
                                             (previous['media_id'], token, project_id, part_name))
                        database.execute('UPDATE garbage SET token=? WHERE project_id=? AND part_name=?',
                                         (token, project_id, part_name))
                        record = records.get(part_name)
                        database.execute('INSERT OR REPLACE INTO current_parts VALUES (?, ?, ?, ?, ?, ?)',
                            (project_id, part_name, baseline[part_name] + 1, token,
                             record['mediaId'] if record else None, json.dumps(record) if record else None))
                    database.execute("UPDATE imports SET state='committed' WHERE token=?", (token,))
                    database.commit()
                except BaseException:
                    database.rollback()
                    raise
            try:
                pending = self.cleanup_garbage(database, token)
            except (OSError, sqlite3.Error):
                pending = True
            pending = self.cleanup_stage(token) or pending
            return {'ok': True, 'token': token, 'projectId': project_id, 'status': 'committed', 'cleanupPending': pending}

    def relocate(self, token, destination):
        if destination.root == self.root:
            return {'ok': True}
        with self.locked() as source_database, destination.locked() as target_database:
            row = self.get_import(source_database, token)
            if bool(row['preview_bundle']) != destination.library:
                raise MediaError('导入媒体与目标存储类型不匹配', 409)
            existing_import = target_database.execute('SELECT state FROM imports WHERE token=?', (token,)).fetchone()
            if (destination.library and row['state'] == 'discarded' and existing_import
                    and existing_import['state'] in ('staged', 'committed')):
                return {'ok': True}
            if row['state'] != 'staged':
                raise MediaError('只能转移尚未提交的导入事务', 409)
            records = json.loads(row['records'])
            parts = json.loads(row['parts'])
            if destination.library:
                # Independent recordings use their original identity even across languages.
                records = {part + ':' + record['recordingId'] + ':' + record['sha256']: dict(record, partName=part)
                           for part, record in records.items()}
                for key in list(records):
                    cached = target_database.execute(
                        'SELECT media_id FROM current_parts WHERE project_id=? AND part_name=?',
                        (row['project_id'], key)).fetchone()
                    if not cached:
                        continue
                    try:
                        record, _ = destination.current_record(target_database, cached['media_id'])
                        destination.recording_map(record)
                    except (ValueError, OSError):
                        continue
                    del records[key]
                parts = list(records)
            source = self.stage_directory(token)
            target = destination.stage_directory(token)
            if target.exists() or existing_import:
                raise MediaError('目标空间已有同名导入事务', 409)
            baseline = destination.revisions(target_database, row['project_id'], parts)
            source.rename(target)
            try:
                target_database.execute('INSERT INTO imports (token,project_id,state,parts,records,baseline,created,owner,protected,preview_bundle) VALUES (?,?,?,?,?,?,?,?,?,?)',
                    (token, row['project_id'], 'staged', json.dumps(parts), json.dumps(records), json.dumps(baseline),
                     row['created'], row['owner'], row['protected'], row['preview_bundle']))
                target_database.commit()
                source_database.execute("UPDATE imports SET state='discarded' WHERE token=?", (token,))
                source_database.commit()
            except BaseException:
                target_database.rollback()
                target_database.execute('DELETE FROM imports WHERE token=?', (token,))
                target_database.commit()
                target.rename(source)
                raise
            sync_directory(self.staging)
            sync_directory(destination.staging)
            return {'ok': True}

    def discard(self, token):
        with self.locked() as database:
            row = self.get_import(database, token)
            if row['state'] == 'committed':
                raise MediaError('已提交媒体不能取消', 409)
            for record in json.loads(row['records']).values():
                media_id = record['mediaId']
                if database.execute('SELECT 1 FROM current_parts WHERE media_id=?', (media_id,)).fetchone():
                    raise MediaError('媒体正在使用，不能删除', 409)
                for suffix in ('.mp4', '.json'):
                    self.object_path(media_id, suffix).unlink(missing_ok=True)
            directory = self.stage_directory(token)
            if directory.exists():
                shutil.rmtree(directory)
            database.execute("UPDATE imports SET state='discarded' WHERE token=?", (token,))
            database.commit()
            return {'ok': True, 'token': token, 'status': 'discarded'}

    def current_record(self, database, media_id, identity=None):
        if not opaque_id(media_id):
            raise MediaError('视频不存在或已清理', 404)
        row = database.execute('SELECT * FROM current_parts WHERE media_id=?', (media_id,)).fetchone()
        if row is None:
            raise MediaError('视频不存在或已清理', 404)
        record = json.loads(row['record'])
        if identity is not None and (row['project_id'] != identity.get('projectId')
                or record.get('partName', row['part_name']) != identity.get('partName') or record['recordingId'] != identity.get('recordingId')):
            raise MediaError('视频不存在或已清理', 404)
        path = self.object_path(media_id)
        try:
            available = path.is_file() and path.stat().st_size == record['byteLength']
        except FileNotFoundError:
            available = False
        if not available:
            raise MediaError('视频不存在或已清理', 404)
        return record, path

    def recording_map(self, record):
        if record.get('mode') == VIDEO_ONLY:
            return None
        path = self.object_path(record['mediaId'], '.json')
        with path.open('rb') as stored:
            data = stored.read(MAX_ENTRY_BYTES + 1)
        if len(data) > MAX_ENTRY_BYTES or hashlib.sha256(data).hexdigest() != record['mapSha256']:
            raise MediaError('视频映射缺失或校验失败', 404)
        return parse_json(data.decode('utf-8'))

    def list_recordings(self, project_id, space):
        with self.locked() as database:
            return self.recordings(database, project_id, space)

    def recordings(self, database, project_id, space):
        query = ('SELECT p.*, a.media_id IS NOT NULL AS active FROM current_parts p '
                 'LEFT JOIN active_recordings a ON p.media_id=a.media_id WHERE p.media_id IS NOT NULL')
        rows = (database.execute(query) if project_id is None else
                database.execute(query + ' AND p.project_id=?', (project_id,)))
        result = []
        for row in rows:
            available = True
            try:
                record, _ = self.current_record(database, row['media_id'])
                mapping = self.recording_map(record) or {}
            except (ValueError, OSError):
                if not row['active']:
                    continue
                record, mapping, available = json.loads(row['record']), {}, False
            chapter = mapping.get('chapterName')
            result.append({'projectId': row['project_id'], 'partName': record.get('partName', row['part_name']),
                           'mediaId': record['mediaId'], 'recordingId': record['recordingId'],
                           'videoSha256': record['sha256'], 'mapSha256': record.get('mapSha256'),
                           'mode': record.get('mode', 'mapped'), 'available': available, 'activeRecording': bool(row['active']),
                           'durationMs': mapping.get('durationMs'),
                           'recordedAtUtc': mapping.get('recordedAtUtc', record.get('recordedAtUtc')),
                           'chapterName': chapter, 'chapterMapped': bool(chapter and any(
                               event.get('sourceUnit') == chapter for event in mapping.get('events', []))),
                           'spaceId': space, 'shared': self.library, 'displayName': record.get('displayName')})
        return result

    def info(self, identity):
        if not isinstance(identity, dict) or set(identity) != {'projectId', 'partName', 'recordingId', 'mediaId'}:
            raise MediaError('需要 projectId、partName、recordingId、mediaId')
        with self.locked() as database:
            record, _ = self.current_record(database, identity['mediaId'], identity)
            mapping = self.recording_map(record)
        return {'url': '/api/media/' + identity['mediaId'], 'map': mapping}

    @contextmanager
    def open_video(self, media_id):
        with self.locked() as database:
            record, path = self.current_record(database, media_id)
            try:
                source = path.open('rb')
            except FileNotFoundError:
                raise MediaError('视频不存在或已清理', 404) from None
            if os.fstat(source.fileno()).st_size != record['byteLength']:
                source.close()
                raise MediaError('视频不存在或已清理', 404)
        try:
            yield source, record
        finally:
            source.close()

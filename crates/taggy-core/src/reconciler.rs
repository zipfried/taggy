use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::str::FromStr;
use std::time::UNIX_EPOCH;

use rusqlite::{OptionalExtension, params};
use walkdir::WalkDir;

use crate::db::{delete_fts_entry, upsert_fts_entry};
use crate::error::{Result, TaggyError};
use crate::hash::{DirSignature, compute_full_hash, compute_quick_hash};
use crate::hlc::current_wall_ms;
use crate::id::{EntryId, OpId};
use crate::oplog::{EntryKind, EntryStatus, Op, OpKind};
use crate::os_id::OsFileId;
use crate::path::{
    TAGGY_DIR, join_rel_path, normalize_rel_path, normalize_rel_str, rel_name, rel_parent,
};
use crate::workspace::Workspace;
use crate::workspace_fs::is_nested_workspace_dir;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReconcileReport {
    pub synced_oplogs: bool,
    pub moved_l2: usize,
    pub moved_l3: usize,
    pub marked_missing: usize,
    pub added_local: usize,
    pub removed_unmanaged: usize,
    pub refreshed_hashes: usize,
}

#[derive(Debug, Clone)]
struct DiskItem {
    rel_path: String,
    kind: EntryKind,
    size: Option<u64>,
    mtime_ms: Option<i64>,
    file_id: Option<OsFileId>,
}

#[derive(Debug, Clone)]
struct DbEntry {
    id: EntryId,
    kind: EntryKind,
    rel_path: String,
    managed: bool,
    size: Option<u64>,
    mtime_ms: Option<i64>,
    quick_hash: Option<String>,
    content_hash: Option<String>,
    dir_sig: Option<String>,
    status: EntryStatus,
    os_id: Option<OsFileId>,
}

fn meta_mtime_ms(meta: &std::fs::Metadata) -> Option<i64> {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
}

fn scan_disk(ws: &Workspace) -> Result<Vec<DiskItem>> {
    let root = ws.root();
    let cfg = ws.config();
    let mut items = Vec::new();

    let mut it = WalkDir::new(root).follow_links(false).into_iter();
    while let Some(Ok(entry)) = it.next() {
        let path = entry.path();
        if path == root {
            continue;
        }
        let name = entry.file_name().to_string_lossy();
        if name == TAGGY_DIR || cfg.should_ignore_name(&name) {
            if entry.file_type().is_dir() {
                it.skip_current_dir();
            }
            continue;
        }
        if entry.file_type().is_dir() && is_nested_workspace_dir(root, path) {
            // Strict nested workspace boundary: never enter or index nested workspaces.
            it.skip_current_dir();
            continue;
        }
        let Ok(rel_path) = normalize_rel_path(root, path) else {
            continue;
        };
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let kind = if meta.is_dir() {
            EntryKind::Dir
        } else if meta.is_file() {
            EntryKind::File
        } else {
            continue;
        };
        let size = if kind == EntryKind::File {
            Some(meta.len())
        } else {
            None
        };
        let mtime_ms = meta_mtime_ms(&meta);
        let file_id = OsFileId::from_path(path).ok();
        items.push(DiskItem {
            rel_path,
            kind,
            size,
            mtime_ms,
            file_id,
        });
    }
    Ok(items)
}

fn load_db_entries(ws: &Workspace) -> Result<Vec<DbEntry>> {
    let mut stmt = ws.conn().prepare(
        "SELECT e.id, e.kind, e.rel_path, e.managed, e.size, e.mtime_ms,
                e.quick_hash, e.content_hash, e.dir_sig, e.status,
                l.volume_id, l.file_id
         FROM entries e
         LEFT JOIN local_file_ids l ON l.entry_id = e.id",
    )?;
    let rows = stmt.query_map([], |r| {
        let id_s: String = r.get(0)?;
        let kind_s: String = r.get(1)?;
        let rel_path: String = r.get(2)?;
        let managed: i64 = r.get(3)?;
        let size: Option<i64> = r.get(4)?;
        let mtime_ms: Option<i64> = r.get(5)?;
        let quick_hash: Option<String> = r.get(6)?;
        let content_hash: Option<String> = r.get(7)?;
        let dir_sig: Option<String> = r.get(8)?;
        let status_s: String = r.get(9)?;
        let vol: Option<String> = r.get(10)?;
        let fid: Option<String> = r.get(11)?;
        Ok(DbEntry {
            id: EntryId::from_str(&id_s).unwrap(),
            kind: EntryKind::parse(&kind_s),
            rel_path,
            managed: managed != 0,
            size: size.map(|v| v.max(0) as u64),
            mtime_ms,
            quick_hash,
            content_hash,
            dir_sig,
            status: EntryStatus::parse(&status_s),
            os_id: match (vol, fid) {
                (Some(volume_id), Some(file_id)) => Some(OsFileId { volume_id, file_id }),
                _ => None,
            },
        })
    })?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

/// Similarity score tuple for disambiguating identical-content file copies:
/// (same parent dir, same filename, common prefix length).
fn path_affinity_score(old_rel: &str, new_rel: &str) -> (u8, u8, usize) {
    let same_parent = u8::from(rel_parent(old_rel) == rel_parent(new_rel));
    let same_name = u8::from(rel_name(old_rel).eq_ignore_ascii_case(rel_name(new_rel)));
    let common_prefix = old_rel
        .chars()
        .zip(new_rel.chars())
        .take_while(|(a, b)| a == b)
        .count();
    (same_parent, same_name, common_prefix)
}

impl Workspace {
    /// Reconcile local disk state and any newly arrived foreign oplogs using the
    /// 4-level tracking pipeline:
    /// - L2: local OS File ID `(dev, ino)` / Windows file index
    /// - L3: file `size -> quick_hash -> full blake3` / dir Jaccard signature
    /// - L4: mark unmatched managed entries as `missing` (preserving all tags)
    pub fn reconcile(&mut self) -> Result<ReconcileReport> {
        let mut report = ReconcileReport {
            synced_oplogs: self.sync_oplogs_if_needed()?,
            ..Default::default()
        };

        let disk_items = scan_disk(self)?;
        let db_entries = load_db_entries(self)?;

        let disk_by_path: HashMap<String, usize> = disk_items
            .iter()
            .enumerate()
            .map(|(i, d)| (d.rel_path.clone(), i))
            .collect();
        let disk_by_os_id: HashMap<OsFileId, usize> = disk_items
            .iter()
            .enumerate()
            .filter_map(|(i, d)| d.file_id.clone().map(|fid| (fid, i)))
            .collect();

        let mut matched_disk: HashSet<usize> = HashSet::new();
        let mut matched_db: HashSet<EntryId> = HashSet::new();
        let mut exact_path_pairs: Vec<(DbEntry, usize)> = Vec::new();
        let mut l2_moves: Vec<(DbEntry, usize)> = Vec::new();

        // Pass 1: exact rel_path matches (handles unchanged files AND editor atomic saves
        // that replace the inode at the same path).
        for db in &db_entries {
            if db.status == EntryStatus::Present
                && let Some(&di) = disk_by_path.get(&db.rel_path)
                && disk_items[di].kind == db.kind
            {
                matched_disk.insert(di);
                matched_db.insert(db.id);
                exact_path_pairs.push((db.clone(), di));
            }
        }

        // Pass 2: L2 OS File ID matches for entries whose path changed (or previously missing).
        for db in &db_entries {
            if matched_db.contains(&db.id) {
                continue;
            }
            if let Some(ref oid) = db.os_id
                && let Some(&di) = disk_by_os_id.get(oid)
                && !matched_disk.contains(&di)
                && disk_items[di].kind == db.kind
            {
                matched_disk.insert(di);
                matched_db.insert(db.id);
                l2_moves.push((db.clone(), di));
            }
        }

        // Pass 2b: restore a missing managed entry if its exact original path reappeared.
        for db in &db_entries {
            if matched_db.contains(&db.id) || db.status != EntryStatus::Missing {
                continue;
            }
            if let Some(&di) = disk_by_path.get(&db.rel_path)
                && !matched_disk.contains(&di)
                && disk_items[di].kind == db.kind
            {
                matched_disk.insert(di);
                matched_db.insert(db.id);
                l2_moves.push((db.clone(), di));
            }
        }

        // Partition remaining unmatched DB entries and disk items.
        let mut vanished_unmanaged: Vec<EntryId> = Vec::new();
        let mut missing_managed: Vec<DbEntry> = Vec::new();
        for db in &db_entries {
            if matched_db.contains(&db.id) {
                continue;
            }
            if db.managed {
                missing_managed.push(db.clone());
            } else {
                vanished_unmanaged.push(db.id);
            }
        }
        let mut unmatched_disk: Vec<usize> = (0..disk_items.len())
            .filter(|i| !matched_disk.contains(i))
            .collect();

        // Pass 3: L3 content/structure fingerprint matching.
        let mut l3_moves: Vec<(DbEntry, usize)> = Vec::new();
        if !missing_managed.is_empty() && !unmatched_disk.is_empty() {
            let root = self.root.clone();
            let (file_matches, dir_matches) =
                match_l3(&root, &missing_managed, &disk_items, &unmatched_disk);
            let mut matched_missing_ids: HashSet<EntryId> = HashSet::new();
            for (db, di) in file_matches.into_iter().chain(dir_matches) {
                matched_disk.insert(di);
                matched_db.insert(db.id);
                matched_missing_ids.insert(db.id);
                l3_moves.push((db, di));
            }
            missing_managed.retain(|m| !matched_missing_ids.contains(&m.id));
            unmatched_disk.retain(|di| !matched_disk.contains(di));
        }

        let mut ops: Vec<Op> = Vec::new();
        let now_ms = current_wall_ms() as i64;
        let tx = self.conn.transaction()?;

        // Delete vanished unmanaged entries first so their paths are freed.
        for eid in &vanished_unmanaged {
            let es = eid.to_string();
            delete_fts_entry(&tx, &es)?;
            tx.execute("DELETE FROM entries WHERE id = ?1", params![es])?;
            report.removed_unmanaged += 1;
        }

        // Apply L2 & L3 moves using a temporary sentinel path to prevent swaps/case-only collisions.
        let mut all_moves: Vec<(DbEntry, usize, bool)> = Vec::new();
        for (db, di) in l2_moves {
            all_moves.push((db, di, false));
        }
        for (db, di) in l3_moves {
            all_moves.push((db, di, true));
        }

        for (idx, (db, _, _)) in all_moves.iter().enumerate() {
            let sentinel = format!("__taggy_tmp_move_{idx}_{}", db.id);
            tx.execute(
                "UPDATE entries SET rel_path = ?1, status = 'present' WHERE id = ?2",
                params![sentinel, db.id.to_string()],
            )?;
        }

        for (db, di, is_l3) in all_moves {
            let disk = &disk_items[di];
            let es = db.id.to_string();
            let hlc = self.clock.now();
            tx.execute(
                "UPDATE entries
                 SET rel_path = ?1, size = ?2, mtime_ms = ?3, status = 'present', updated_hlc = ?4
                 WHERE id = ?5",
                params![
                    disk.rel_path,
                    disk.size.map(|v| v as i64),
                    disk.mtime_ms,
                    hlc.to_string(),
                    es
                ],
            )?;
            upsert_fts_entry(&tx, &es, &disk.rel_path)?;
            if let Some(ref fid) = disk.file_id {
                set_local_file_id(&tx, &es, fid, now_ms)?;
            }
            if db.managed && (db.rel_path != disk.rel_path || db.status == EntryStatus::Missing) {
                ops.push(Op {
                    hlc,
                    op_id: OpId::new_v7(),
                    kind: OpKind::MoveEntry {
                        entry_id: db.id,
                        rel_path: disk.rel_path.clone(),
                    },
                });
            }
            if is_l3 {
                report.moved_l3 += 1;
            } else {
                report.moved_l2 += 1;
            }
        }

        // L4: mark unmatched managed entries as `missing` (never drop tags!).
        for db in missing_managed {
            if db.status == EntryStatus::Present {
                let hlc = self.clock.now();
                tx.execute(
                    "UPDATE entries SET status = 'missing', updated_hlc = ?1 WHERE id = ?2",
                    params![hlc.to_string(), db.id.to_string()],
                )?;
                tx.execute(
                    "DELETE FROM local_file_ids WHERE entry_id = ?1",
                    params![db.id.to_string()],
                )?;
                ops.push(Op {
                    hlc,
                    op_id: OpId::new_v7(),
                    kind: OpKind::MarkMissing { entry_id: db.id },
                });
                report.marked_missing += 1;
            }
        }

        // Refresh metadata, local_file_ids, and fingerprints on exact-path matches.
        for (db, di) in exact_path_pairs {
            let disk = &disk_items[di];
            let es = db.id.to_string();
            let changed = db.size != disk.size || db.mtime_ms != disk.mtime_ms;
            if changed {
                tx.execute(
                    "UPDATE entries SET size = ?1, mtime_ms = ?2 WHERE id = ?3",
                    params![disk.size.map(|v| v as i64), disk.mtime_ms, es],
                )?;
            }
            if let Some(ref fid) = disk.file_id {
                set_local_file_id(&tx, &es, fid, now_ms)?;
            }
            if db.managed {
                let needs_hash = match db.kind {
                    EntryKind::File => changed || db.quick_hash.is_none(),
                    EntryKind::Dir => changed || db.dir_sig.is_none(),
                };
                if needs_hash {
                    let abs = join_rel_path(&self.root, &disk.rel_path);
                    match db.kind {
                        EntryKind::File => {
                            let qh = compute_quick_hash(&abs).ok();
                            let ch = if disk
                                .size
                                .is_some_and(|s| s <= self.config.eager_hash_max_bytes)
                            {
                                compute_full_hash(&abs).ok()
                            } else {
                                None
                            };
                            tx.execute(
                                "UPDATE entries SET quick_hash = ?1, content_hash = ?2 WHERE id = ?3",
                                params![qh, ch, es],
                            )?;
                            report.refreshed_hashes += 1;
                        }
                        EntryKind::Dir => {
                            let sig = DirSignature::from_dir(&abs)
                                .ok()
                                .and_then(|s| s.to_json().ok());
                            tx.execute(
                                "UPDATE entries SET dir_sig = ?1 WHERE id = ?2",
                                params![sig, es],
                            )?;
                            report.refreshed_hashes += 1;
                        }
                    }
                }
            }
        }

        // Insert newly discovered unmanaged disk items.
        for di in unmatched_disk {
            let disk = &disk_items[di];
            let id = EntryId::new_v7();
            let es = id.to_string();
            let hlc_s = self.clock.now().to_string();
            tx.execute(
                "INSERT INTO entries (id, kind, rel_path, managed, size, mtime_ms, status, created_hlc, updated_hlc)
                 VALUES (?1, ?2, ?3, 0, ?4, ?5, 'present', ?6, ?6)",
                params![
                    es,
                    disk.kind.as_str(),
                    disk.rel_path,
                    disk.size.map(|v| v as i64),
                    disk.mtime_ms,
                    hlc_s
                ],
            )?;
            upsert_fts_entry(&tx, &es, &disk.rel_path)?;
            if let Some(ref fid) = disk.file_id {
                set_local_file_id(&tx, &es, fid, now_ms)?;
            }
            report.added_local += 1;
        }

        tx.commit()?;
        self.persist_ops_and_cursor(&ops)?;
        Ok(report)
    }

    // -------------------------------------------------------------------------
    // L1 In-App Filesystem Operations
    // -------------------------------------------------------------------------

    pub fn create_dir(&mut self, parent_rel: Option<&str>, name: &str) -> Result<EntryId> {
        let seg = name.trim();
        if seg.is_empty() || seg.contains('/') || seg.contains('\\') || seg == "." || seg == ".." {
            return Err(TaggyError::InvalidPath(format!("invalid dir name: {name}")));
        }
        let rel = match parent_rel.filter(|p| !p.trim().is_empty()) {
            Some(p) => normalize_rel_str(&format!("{p}/{seg}"))?,
            None => normalize_rel_str(seg)?,
        };
        let abs = join_rel_path(&self.root, &rel);
        std::fs::create_dir_all(&abs)?;
        let id = self.ensure_entry_for_path(&rel, EntryKind::Dir, None, None)?;
        if let Ok(fid) = OsFileId::from_path(&abs) {
            let now_ms = current_wall_ms() as i64;
            let tx = self.conn.transaction()?;
            set_local_file_id(&tx, &id.to_string(), &fid, now_ms)?;
            tx.commit()?;
        }
        Ok(id)
    }

    pub fn rename_entry(&mut self, entry_id: EntryId, new_name: &str) -> Result<String> {
        let seg = new_name.trim();
        if seg.is_empty() || seg.contains('/') || seg.contains('\\') || seg == "." || seg == ".." {
            return Err(TaggyError::InvalidPath(format!("invalid name: {new_name}")));
        }
        let (old_rel, _kind, _managed) = self.fetch_entry_basic(entry_id)?;
        let new_rel = match rel_parent(&old_rel) {
            Some(parent) => normalize_rel_str(&format!("{parent}/{seg}"))?,
            None => normalize_rel_str(seg)?,
        };
        self.apply_in_app_move(entry_id, &old_rel, &new_rel)?;
        Ok(new_rel)
    }

    pub fn move_entry(&mut self, entry_id: EntryId, dest_dir_rel: Option<&str>) -> Result<String> {
        let (old_rel, _kind, _managed) = self.fetch_entry_basic(entry_id)?;
        let name = rel_name(&old_rel);
        let new_rel = match dest_dir_rel.filter(|p| !p.trim().is_empty()) {
            Some(dest) => normalize_rel_str(&format!("{dest}/{name}"))?,
            None => normalize_rel_str(name)?,
        };
        self.apply_in_app_move(entry_id, &old_rel, &new_rel)?;
        Ok(new_rel)
    }

    fn fetch_entry_basic(&self, entry_id: EntryId) -> Result<(String, EntryKind, bool)> {
        self.conn
            .query_row(
                "SELECT rel_path, kind, managed FROM entries WHERE id = ?1",
                params![entry_id.to_string()],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        EntryKind::parse(&r.get::<_, String>(1)?),
                        r.get::<_, i64>(2)? != 0,
                    ))
                },
            )
            .optional()?
            .ok_or(TaggyError::EntryNotFound(entry_id))
    }

    fn apply_in_app_move(
        &mut self,
        entry_id: EntryId,
        old_rel: &str,
        new_rel: &str,
    ) -> Result<()> {
        if old_rel == new_rel {
            return Ok(());
        }
        let old_abs = join_rel_path(&self.root, old_rel);
        let new_abs = join_rel_path(&self.root, new_rel);
        if let Some(parent) = new_abs.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::rename(&old_abs, &new_abs)?;

        let prefix = format!("{old_rel}/%");
        let mut to_update: Vec<(EntryId, String, bool)> = Vec::new();
        {
            let mut stmt = self.conn.prepare(
                "SELECT id, rel_path, managed FROM entries
                 WHERE status = 'present' AND (id = ?1 OR rel_path LIKE ?2)",
            )?;
            let rows = stmt.query_map(params![entry_id.to_string(), prefix], |r| {
                Ok((
                    EntryId::from_str(&r.get::<_, String>(0)?).unwrap(),
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)? != 0,
                ))
            })?;
            for row in rows {
                to_update.push(row?);
            }
        }

        let mut ops = Vec::new();
        let tx = self.conn.transaction()?;
        for (eid, cur_rel, managed) in to_update {
            let updated_rel = if cur_rel == old_rel {
                new_rel.to_string()
            } else {
                let suffix = cur_rel.strip_prefix(&format!("{old_rel}/")).unwrap();
                format!("{new_rel}/{suffix}")
            };
            let hlc = self.clock.now();
            tx.execute(
                "UPDATE entries SET rel_path = ?1, updated_hlc = ?2 WHERE id = ?3",
                params![updated_rel, hlc.to_string(), eid.to_string()],
            )?;
            upsert_fts_entry(&tx, &eid.to_string(), &updated_rel)?;
            if managed {
                ops.push(Op {
                    hlc,
                    op_id: OpId::new_v7(),
                    kind: OpKind::MoveEntry {
                        entry_id: eid,
                        rel_path: updated_rel,
                    },
                });
            }
        }
        tx.commit()?;
        self.persist_ops_and_cursor(&ops)?;
        Ok(())
    }

    /// Manually relink a `missing` managed entry to an existing relative path on disk.
    pub fn relink_missing(&mut self, missing_entry_id: EntryId, target_rel_path: &str) -> Result<()> {
        let target_rel = normalize_rel_str(target_rel_path)?;
        let abs = join_rel_path(&self.root, &target_rel);
        if !abs.exists() {
            return Err(TaggyError::EntryPathNotFound(target_rel));
        }
        let meta = std::fs::metadata(&abs)?;
        let size = if meta.is_file() {
            Some(meta.len())
        } else {
            None
        };
        let mtime_ms = meta_mtime_ms(&meta);
        let os_id = OsFileId::from_path(&abs).ok();
        let now_ms = current_wall_ms() as i64;
        let hlc = self.clock.now();

        let tx = self.conn.transaction()?;
        // Drop any unmanaged entry currently occupying target_rel.
        if let Some(unmanaged_id) = tx
            .query_row(
                "SELECT id FROM entries WHERE rel_path = ?1 AND status = 'present' AND managed = 0",
                params![target_rel],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        {
            delete_fts_entry(&tx, &unmanaged_id)?;
            tx.execute("DELETE FROM entries WHERE id = ?1", params![unmanaged_id])?;
        }
        let ms = missing_entry_id.to_string();
        tx.execute(
            "UPDATE entries
             SET rel_path = ?1, size = ?2, mtime_ms = ?3, status = 'present', updated_hlc = ?4
             WHERE id = ?5",
            params![target_rel, size.map(|v| v as i64), mtime_ms, hlc.to_string(), ms],
        )?;
        upsert_fts_entry(&tx, &ms, &target_rel)?;
        if let Some(ref fid) = os_id {
            set_local_file_id(&tx, &ms, fid, now_ms)?;
        }
        tx.commit()?;

        self.persist_ops_and_cursor(&[Op {
            hlc,
            op_id: OpId::new_v7(),
            kind: OpKind::MoveEntry {
                entry_id: missing_entry_id,
                rel_path: target_rel,
            },
        }])?;
        Ok(())
    }

    /// Permanently delete a missing entry and its tag associations.
    pub fn purge_missing(&mut self, missing_entry_id: EntryId) -> Result<()> {
        let op = self.make_op(OpKind::DeleteEntry {
            entry_id: missing_entry_id,
        });
        let es = missing_entry_id.to_string();
        let tx = self.conn.transaction()?;
        delete_fts_entry(&tx, &es)?;
        tx.execute("DELETE FROM entries WHERE id = ?1", params![es])?;
        tx.commit()?;
        self.persist_ops_and_cursor(&[op])?;
        Ok(())
    }

    pub fn list_directories(&self) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT rel_path FROM entries
             WHERE kind = 'dir' AND status = 'present'
             ORDER BY rel_path COLLATE NOCASE ASC",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    pub fn missing_count(&self) -> Result<usize> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM entries WHERE status = 'missing'",
            [],
            |r| r.get(0),
        )?;
        Ok(count.max(0) as usize)
    }
}

fn set_local_file_id(
    tx: &rusqlite::Transaction<'_>,
    entry_id: &str,
    fid: &OsFileId,
    now_ms: i64,
) -> Result<()> {
    tx.execute(
        "DELETE FROM local_file_ids WHERE (volume_id = ?1 AND file_id = ?2) OR entry_id = ?3",
        params![fid.volume_id, fid.file_id, entry_id],
    )?;
    tx.execute(
        "INSERT INTO local_file_ids (entry_id, volume_id, file_id, updated_at)
         VALUES (?1, ?2, ?3, ?4)",
        params![entry_id, fid.volume_id, fid.file_id, now_ms],
    )?;
    Ok(())
}

type MatchPair = (DbEntry, usize);

fn match_l3(
    root: &Path,
    missing: &[DbEntry],
    disk: &[DiskItem],
    unmatched_disk: &[usize],
) -> (Vec<MatchPair>, Vec<MatchPair>) {
    // Files: size -> quick_hash -> content_hash with path affinity disambiguation.
    let mut disk_quick_cache: HashMap<usize, Option<String>> = HashMap::new();
    let mut disk_full_cache: HashMap<usize, Option<String>> = HashMap::new();
    let mut used_disk: HashSet<usize> = HashSet::new();
    let mut file_matches: Vec<(DbEntry, usize)> = Vec::new();

    // Group unmatched disk files by byte size.
    let mut disk_files_by_size: HashMap<u64, Vec<usize>> = HashMap::new();
    for &di in unmatched_disk {
        if disk[di].kind == EntryKind::File
            && let Some(sz) = disk[di].size
        {
            disk_files_by_size.entry(sz).or_default().push(di);
        }
    }

    for db in missing {
        if db.kind != EntryKind::File {
            continue;
        }
        let Some(sz) = db.size else { continue };
        let Some(ref db_qh) = db.quick_hash else {
            continue;
        };
        let Some(cands) = disk_files_by_size.get(&sz) else {
            continue;
        };

        let mut scored: Vec<((u8, u8, usize), usize)> = Vec::new();
        for &di in cands {
            if used_disk.contains(&di) {
                continue;
            }
            let abs = join_rel_path(root, &disk[di].rel_path);
            let qh = disk_quick_cache
                .entry(di)
                .or_insert_with(|| compute_quick_hash(&abs).ok());
            if qh.as_deref() != Some(db_qh.as_str()) {
                continue;
            }
            if let Some(ref db_ch) = db.content_hash {
                let ch = disk_full_cache
                    .entry(di)
                    .or_insert_with(|| compute_full_hash(&abs).ok());
                if ch.as_deref() != Some(db_ch.as_str()) {
                    continue;
                }
            }
            scored.push((path_affinity_score(&db.rel_path, &disk[di].rel_path), di));
        }

        if scored.is_empty() {
            continue;
        }
        scored.sort_by_key(|a| std::cmp::Reverse(a.0));
        // Auto-relink ONLY if there is a unique best candidate.
        if scored.len() == 1 || scored[0].0 > scored[1].0 {
            let best = scored[0].1;
            used_disk.insert(best);
            file_matches.push((db.clone(), best));
        }
    }

    // Directories: Jaccard similarity on direct children.
    let new_dirs: Vec<(usize, DirSignature)> = unmatched_disk
        .iter()
        .copied()
        .filter(|&di| disk[di].kind == EntryKind::Dir && !used_disk.contains(&di))
        .filter_map(|di| {
            let abs = join_rel_path(root, &disk[di].rel_path);
            DirSignature::from_dir(&abs).ok().map(|s| (di, s))
        })
        .collect();

    let mut dir_matches: Vec<(DbEntry, usize)> = Vec::new();
    for db in missing {
        if db.kind != EntryKind::Dir {
            continue;
        }
        let Some(ref sig_json) = db.dir_sig else {
            continue;
        };
        let Ok(db_sig) = DirSignature::from_json(sig_json) else {
            continue;
        };
        if db_sig.children.is_empty() {
            continue;
        }

        let mut scored: Vec<(i64, (u8, u8, usize), usize)> = Vec::new();
        for (di, dsig) in &new_dirs {
            if used_disk.contains(di) {
                continue;
            }
            let (sim, inter) = db_sig.similarity(dsig);
            let strong = sim >= 0.8
                && (inter >= 2
                    || (inter == 1 && db_sig.children.len() == 1 && dsig.children.len() == 1));
            if strong {
                let sim_key = (sim * 1_000_000.0) as i64;
                scored.push((
                    sim_key,
                    path_affinity_score(&db.rel_path, &disk[*di].rel_path),
                    *di,
                ));
            }
        }
        if scored.is_empty() {
            continue;
        }
        scored.sort_by_key(|a| std::cmp::Reverse((a.0, a.1)));
        if scored.len() == 1 || (scored[0].0, scored[0].1) > (scored[1].0, scored[1].1) {
            let best = scored[0].2;
            used_disk.insert(best);
            dir_matches.push((db.clone(), best));
        }
    }

    (file_matches, dir_matches)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace_fs::oplog_dir;
    use tempfile::tempdir;

    #[test]
    fn l2_tracks_external_rename_of_tagged_file_and_dir() {
        let dir = tempdir().unwrap();
        let f = dir.path().join("kick.wav");
        let d = dir.path().join("vocals");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(&f, b"kick audio bytes").unwrap();
        std::fs::write(d.join("lead.wav"), b"lead bytes").unwrap();

        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        ws.reconcile().unwrap();

        let t_kick = ws.ensure_tag_path("drums/kick").unwrap();
        let t_stem = ws.ensure_tag_path("stem").unwrap();
        let ef = ws.ensure_entry_for_path("kick.wav", EntryKind::File, None, None).unwrap();
        let ed = ws.ensure_entry_for_path("vocals", EntryKind::Dir, None, None).unwrap();
        ws.tag_entry(ef, t_kick).unwrap();
        ws.tag_entry(ed, t_stem).unwrap();

        // External same-volume rename & move
        std::fs::create_dir_all(dir.path().join("sub")).unwrap();
        std::fs::rename(&f, dir.path().join("sub/kick_new.wav")).unwrap();
        std::fs::rename(&d, dir.path().join("vox_moved")).unwrap();

        let rep = ws.reconcile().unwrap();
        // 3 moves: kick.wav, vocals/, AND unmanaged vocals/lead.wav -> vox_moved/lead.wav
        assert_eq!(rep.moved_l2, 3);
        assert_eq!(ws.missing_count().unwrap(), 0);
        assert_eq!(ws.entry_explicit_tags(ef).unwrap(), vec![t_kick]);
        assert_eq!(ws.entry_explicit_tags(ed).unwrap(), vec![t_stem]);
    }

    #[test]
    fn l3_tracks_copy_delete_for_file_and_dir() {
        let dir = tempdir().unwrap();
        let f = dir.path().join("pad.wav");
        let d = dir.path().join("stems");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(&f, b"unique synth pad content 123456").unwrap();
        std::fs::write(d.join("a.wav"), b"aaaa").unwrap();
        std::fs::write(d.join("b.wav"), b"bbbb").unwrap();

        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        ws.reconcile().unwrap();
        let t_synth = ws.ensure_tag_path("synth").unwrap();
        let t_pack = ws.ensure_tag_path("pack").unwrap();
        let ef = ws.ensure_entry_for_path("pad.wav", EntryKind::File, None, None).unwrap();
        let ed = ws.ensure_entry_for_path("stems", EntryKind::Dir, None, None).unwrap();
        ws.tag_entry(ef, t_synth).unwrap();
        ws.tag_entry(ed, t_pack).unwrap();

        // Copy + delete -> brand new inode
        let f_new = dir.path().join("pad_moved.wav");
        std::fs::copy(&f, &f_new).unwrap();
        std::fs::remove_file(&f).unwrap();

        let d_new = dir.path().join("stems_moved");
        std::fs::create_dir_all(&d_new).unwrap();
        std::fs::copy(d.join("a.wav"), d_new.join("a.wav")).unwrap();
        std::fs::copy(d.join("b.wav"), d_new.join("b.wav")).unwrap();
        std::fs::remove_dir_all(&d).unwrap();

        let rep = ws.reconcile().unwrap();
        assert_eq!(rep.moved_l3, 2);
        assert_eq!(ws.missing_count().unwrap(), 0);
        assert_eq!(ws.entry_explicit_tags(ef).unwrap(), vec![t_synth]);
        assert_eq!(ws.entry_explicit_tags(ed).unwrap(), vec![t_pack]);
    }

    #[test]
    fn atomic_save_preserves_tags() {
        let dir = tempdir().unwrap();
        let f = dir.path().join("notes.md");
        std::fs::write(&f, b"v1").unwrap();

        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        ws.reconcile().unwrap();
        let t = ws.ensure_tag_path("doc").unwrap();
        let e = ws.ensure_entry_for_path("notes.md", EntryKind::File, None, None).unwrap();
        ws.tag_entry(e, t).unwrap();

        // Simulate editor atomic save: write temp -> rename over original (new inode).
        let tmp = dir.path().join("notes.md.tmp");
        std::fs::write(&tmp, b"v2 updated content").unwrap();
        std::fs::rename(&tmp, &f).unwrap();

        let rep = ws.reconcile().unwrap();
        assert_eq!(rep.marked_missing, 0);
        assert_eq!(ws.entry_explicit_tags(e).unwrap(), vec![t]);
    }

    #[test]
    fn duplicate_identical_content_does_not_misbind() {
        let dir = tempdir().unwrap();
        let orig = dir.path().join("orig.bin");
        std::fs::write(&orig, b"identical bytes everywhere").unwrap();

        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        ws.reconcile().unwrap();
        let t = ws.ensure_tag_path("sample").unwrap();
        let e = ws.ensure_entry_for_path("orig.bin", EntryKind::File, None, None).unwrap();
        ws.tag_entry(e, t).unwrap();

        // Create two identical copies in same dir with different names and delete orig.
        std::fs::copy(&orig, dir.path().join("copy_1.bin")).unwrap();
        std::fs::copy(&orig, dir.path().join("copy_2.bin")).unwrap();
        std::fs::remove_file(&orig).unwrap();

        let rep = ws.reconcile().unwrap();
        assert_eq!(rep.moved_l3, 0);
        assert_eq!(rep.marked_missing, 1);
        assert_eq!(ws.entry_explicit_tags(e).unwrap(), vec![t]);
    }

    #[test]
    fn missing_relink_and_purge() {
        let dir = tempdir().unwrap();
        let f = dir.path().join("ref.pdf");
        std::fs::write(&f, b"pdf-1").unwrap();

        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        ws.reconcile().unwrap();
        let t = ws.ensure_tag_path("ref").unwrap();
        let e = ws.ensure_entry_for_path("ref.pdf", EntryKind::File, None, None).unwrap();
        ws.tag_entry(e, t).unwrap();

        std::fs::remove_file(&f).unwrap();
        ws.reconcile().unwrap();
        assert_eq!(ws.missing_count().unwrap(), 1);
        assert_eq!(ws.entry_explicit_tags(e).unwrap(), vec![t]);

        let alt = dir.path().join("new_ref.pdf");
        std::fs::write(&alt, b"different content").unwrap();
        ws.relink_missing(e, "new_ref.pdf").unwrap();
        assert_eq!(ws.missing_count().unwrap(), 0);
        assert_eq!(ws.entry_explicit_tags(e).unwrap(), vec![t]);

        std::fs::remove_file(&alt).unwrap();
        ws.reconcile().unwrap();
        assert_eq!(ws.missing_count().unwrap(), 1);
        ws.purge_missing(e).unwrap();
        assert_eq!(ws.missing_count().unwrap(), 0);
    }

    #[test]
    fn nested_workspace_is_isolated() {
        let dir = tempdir().unwrap();
        let sub = dir.path().join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(dir.path().join("top.txt"), b"top").unwrap();
        std::fs::write(sub.join("inside.txt"), b"inside").unwrap();

        let _sub_ws = Workspace::init_and_open(&sub).unwrap();
        let mut root_ws = Workspace::init_and_open(dir.path()).unwrap();
        root_ws.reconcile().unwrap();

        let spec = root_ws.parse_query("").unwrap();
        let paths: Vec<String> = root_ws
            .query(&spec)
            .unwrap()
            .into_iter()
            .map(|r| r.rel_path)
            .collect();
        assert_eq!(paths, vec!["top.txt"]);
    }

    #[test]
    fn multi_device_oplog_sync_converges() {
        let d_a = tempdir().unwrap();
        let d_b = tempdir().unwrap();
        std::fs::write(d_a.path().join("song.wav"), b"audio").unwrap();
        std::fs::write(d_b.path().join("song.wav"), b"audio").unwrap();

        let mut ws_a = Workspace::init_and_open(d_a.path()).unwrap();
        let mut ws_b = Workspace::init_and_open(d_b.path()).unwrap();
        ws_a.reconcile().unwrap();
        ws_b.reconcile().unwrap();

        let drums = ws_a.ensure_tag_path("drums").unwrap();
        let e_a = ws_a.ensure_entry_for_path("song.wav", EntryKind::File, None, None).unwrap();
        ws_a.tag_entry(e_a, drums).unwrap();

        // Simulate Syncthing copying ws_a's oplog into ws_b's oplog dir.
        for f in std::fs::read_dir(oplog_dir(d_a.path())).unwrap() {
            let f = f.unwrap();
            std::fs::copy(f.path(), oplog_dir(d_b.path()).join(f.file_name())).unwrap();
        }

        let rep = ws_b.reconcile().unwrap();
        assert!(rep.synced_oplogs);
        assert_eq!(ws_b.resolve_tag_path("drums").unwrap(), Some(drums));
        assert_eq!(ws_b.entry_explicit_tags(e_a).unwrap(), vec![drums]);
    }
}

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use rusqlite::{Connection, OptionalExtension, params};

use crate::config::WorkspaceConfig;
use crate::db::{
    canonicalize_all_entry_tags, canonicalize_entry_tags, insert_closure_for_new_tag,
    is_ancestor_or_self, open_db, rebuild_tag_closure, upsert_fts_entry,
};
use crate::error::{Result, TaggyError};
use crate::hash::{DirSignature, compute_full_hash, compute_quick_hash};
use crate::hlc::{Hlc, HlcClock};
use crate::id::{DeviceId, EntryId, OpId, TagId};
use crate::oplog::{
    DeleteTagMode, EntryKind, EntryStatus, Op, OpKind, SnapshotHeader, append_ops,
    has_pending_oplog_changes, read_all_ops, replay_ops_into_db,
};
use crate::os_id::OsFileId;
use crate::path::{join_rel_path, normalize_rel_str, split_tag_path, validate_tag_name};
use crate::workspace_fs::{
    index_db_path, init_workspace, load_or_init_device_id, load_workspace_config,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagRecord {
    pub id: TagId,
    pub parent_id: Option<TagId>,
    pub name: String,
    pub color: Option<String>,
    pub sort_order: i64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TagCounts {
    /// Total entries tagged with this tag OR any descendant tag.
    pub subtree: usize,
    /// Entries whose explicit antichain tag set directly contains this tag (unrefined).
    pub direct: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryRecord {
    pub id: EntryId,
    pub kind: EntryKind,
    pub rel_path: String,
    pub managed: bool,
    pub size: Option<u64>,
    pub mtime_ms: Option<i64>,
    pub status: EntryStatus,
    pub explicit_tags: Vec<TagId>,
}

pub struct Workspace {
    pub(crate) root: PathBuf,
    pub(crate) config: WorkspaceConfig,
    pub(crate) device_id: DeviceId,
    pub(crate) clock: HlcClock,
    pub(crate) conn: Connection,
}

impl Workspace {
    pub fn open(root: impl AsRef<Path>) -> Result<Self> {
        let root = root.as_ref().canonicalize().map_err(|_| {
            TaggyError::NotAWorkspace(root.as_ref().to_path_buf())
        })?;
        let config = load_workspace_config(&root)?;
        let device_id = load_or_init_device_id(&root)?;
        let conn = open_db(&index_db_path(&root))?;
        let clock = HlcClock::new(device_id);
        let mut ws = Self {
            root,
            config,
            device_id,
            clock,
            conn,
        };
        ws.seed_clock_from_db()?;
        ws.sync_oplogs_if_needed()?;
        Ok(ws)
    }

    pub fn init_and_open(root: impl AsRef<Path>) -> Result<Self> {
        init_workspace(root.as_ref())?;
        Self::open(root)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn config(&self) -> &WorkspaceConfig {
        &self.config
    }

    pub fn device_id(&self) -> DeviceId {
        self.device_id
    }

    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    fn seed_clock_from_db(&mut self) -> Result<()> {
        let max_hlc: Option<String> = self
            .conn
            .query_row("SELECT MAX(last_hlc) FROM sync_cursors", [], |r| r.get(0))
            .optional()?
            .flatten();
        if let Some(s) = max_hlc
            && let Ok(h) = Hlc::from_str(&s)
        {
            self.clock.observe(&h);
        }
        Ok(())
    }

    pub fn sync_oplogs_if_needed(&mut self) -> Result<bool> {
        if !has_pending_oplog_changes(&self.root, &self.conn)? {
            return Ok(false);
        }
        self.replay_oplogs()?;
        Ok(true)
    }

    pub fn replay_oplogs(&mut self) -> Result<()> {
        let (ops, sizes) = read_all_ops(&self.root)?;
        replay_ops_into_db(&mut self.conn, &mut self.clock, &ops, &sizes)?;
        Ok(())
    }

    /// Export the current converged state as a portable atomic snapshot under
    /// `.taggy/snapshots/<snapshot_hlc>.jsonl` so fresh devices rebuild quickly.
    pub fn compact_snapshot(&mut self) -> Result<PathBuf> {
        use std::io::Write;

        self.sync_oplogs_if_needed()?;

        // Record the latest HLC per device already converged into local DB.
        let mut included_hlc: HashMap<String, Hlc> = HashMap::new();
        {
            let mut stmt = self
                .conn
                .prepare("SELECT device_id, last_hlc FROM sync_cursors")?;
            let rows = stmt.query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (dev, hlc_s) = row?;
                if dev.starts_with("snapshot:") || hlc_s.is_empty() {
                    continue;
                }
                if let Ok(h) = Hlc::from_str(&hlc_s) {
                    included_hlc.insert(dev, h);
                }
            }
        }

        let snap_hlc = self.clock.now();
        let header = SnapshotHeader {
            snapshot_hlc: snap_hlc,
            included_hlc,
        };

        let mut lines: Vec<String> = Vec::new();
        lines.push(serde_json::to_string(&header)?);

        // Active tags in topological order (shallowest depth first).
        struct SnapTag {
            tag_id: TagId,
            parent_id: Option<TagId>,
            name: String,
            color: Option<String>,
            hlc: Hlc,
        }
        let tags: Vec<SnapTag> = {
            let mut stmt = self.conn.prepare(
                "SELECT t.id, t.parent_id, t.name, t.color, t.updated_hlc,
                        COALESCE((SELECT MAX(depth) FROM tag_closure tc WHERE tc.descendant_id = t.id), 0) AS lvl
                 FROM tags t
                 WHERE t.deleted = 0
                 ORDER BY lvl ASC, t.id ASC",
            )?;
            let rows = stmt.query_map([], |r| {
                let id_s: String = r.get(0)?;
                let parent_s: Option<String> = r.get(1)?;
                let name: String = r.get(2)?;
                let color: Option<String> = r.get(3)?;
                let hlc_s: String = r.get(4)?;
                Ok(SnapTag {
                    tag_id: TagId::from_str(&id_s).unwrap(),
                    parent_id: parent_s.map(|s| TagId::from_str(&s).unwrap()),
                    name,
                    color,
                    hlc: Hlc::from_str(&hlc_s).unwrap_or(snap_hlc),
                })
            })?;
            rows.collect::<std::result::Result<Vec<_>, _>>()?
        };
        for t in tags {
            let op = Op {
                hlc: t.hlc,
                op_id: OpId::new_v7(),
                kind: OpKind::CreateTag {
                    tag_id: t.tag_id,
                    parent_id: t.parent_id,
                    name: t.name,
                    color: t.color,
                },
            };
            lines.push(serde_json::to_string(&op)?);
        }

        // Managed entries.
        struct SnapEntry {
            id: EntryId,
            kind: EntryKind,
            rel_path: String,
            size: Option<u64>,
            mtime_ms: Option<i64>,
            quick_hash: Option<String>,
            content_hash: Option<String>,
            dir_sig: Option<String>,
            status: EntryStatus,
            hlc: Hlc,
        }
        let entries: Vec<SnapEntry> = {
            let mut stmt = self.conn.prepare(
                "SELECT id, kind, rel_path, size, mtime_ms, quick_hash, content_hash, dir_sig, status, updated_hlc
                 FROM entries WHERE managed = 1 ORDER BY id ASC",
            )?;
            let rows = stmt.query_map([], |r| {
                let id_s: String = r.get(0)?;
                let kind_s: String = r.get(1)?;
                let rel_path: String = r.get(2)?;
                let size: Option<i64> = r.get(3)?;
                let mtime_ms: Option<i64> = r.get(4)?;
                let quick_hash: Option<String> = r.get(5)?;
                let content_hash: Option<String> = r.get(6)?;
                let dir_sig: Option<String> = r.get(7)?;
                let status_s: String = r.get(8)?;
                let hlc_s: String = r.get(9)?;
                Ok(SnapEntry {
                    id: EntryId::from_str(&id_s).unwrap(),
                    kind: EntryKind::parse(&kind_s),
                    rel_path,
                    size: size.map(|v| v.max(0) as u64),
                    mtime_ms,
                    quick_hash,
                    content_hash,
                    dir_sig,
                    status: EntryStatus::parse(&status_s),
                    hlc: Hlc::from_str(&hlc_s).unwrap_or(snap_hlc),
                })
            })?;
            rows.collect::<std::result::Result<Vec<_>, _>>()?
        };
        for e in entries {
            let op = Op {
                hlc: e.hlc,
                op_id: OpId::new_v7(),
                kind: OpKind::UpsertEntry {
                    entry_id: e.id,
                    entry_kind: e.kind,
                    rel_path: e.rel_path,
                    size: e.size,
                    mtime_ms: e.mtime_ms,
                    quick_hash: e.quick_hash,
                    content_hash: e.content_hash,
                    dir_sig: e.dir_sig,
                },
            };
            lines.push(serde_json::to_string(&op)?);
            if e.status == EntryStatus::Missing {
                let mop = Op {
                    hlc: e.hlc,
                    op_id: OpId::new_v7(),
                    kind: OpKind::MarkMissing { entry_id: e.id },
                };
                lines.push(serde_json::to_string(&mop)?);
            }
        }

        // Explicit entry_tags.
        let etags: Vec<(EntryId, TagId, Hlc)> = {
            let mut stmt = self.conn.prepare(
                "SELECT entry_id, tag_id, updated_hlc FROM entry_tags ORDER BY entry_id, tag_id",
            )?;
            let rows = stmt.query_map([], |r| {
                let es: String = r.get(0)?;
                let ts: String = r.get(1)?;
                let hs: String = r.get(2)?;
                Ok((
                    EntryId::from_str(&es).unwrap(),
                    TagId::from_str(&ts).unwrap(),
                    Hlc::from_str(&hs).unwrap_or(snap_hlc),
                ))
            })?;
            rows.collect::<std::result::Result<Vec<_>, _>>()?
        };
        for (entry_id, tag_id, hlc) in etags {
            let op = Op {
                hlc,
                op_id: OpId::new_v7(),
                kind: OpKind::TagEntry { entry_id, tag_id },
            };
            lines.push(serde_json::to_string(&op)?);
        }

        let sdir = crate::workspace_fs::snapshots_dir(&self.root);
        std::fs::create_dir_all(&sdir)?;
        let stem = snap_hlc.to_string();
        let final_path = sdir.join(format!("{stem}.jsonl"));
        let tmp_path = sdir.join(format!("{stem}.tmp"));
        {
            let mut f = std::fs::File::create(&tmp_path)?;
            for line in lines {
                f.write_all(line.as_bytes())?;
                f.write_all(b"\n")?;
            }
            f.flush()?;
            f.sync_data()?;
        }
        std::fs::rename(&tmp_path, &final_path)?;

        let snap_size = std::fs::metadata(&final_path)?.len();
        self.conn.execute(
            "INSERT INTO sync_cursors (device_id, byte_offset, last_hlc)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(device_id) DO UPDATE SET byte_offset = excluded.byte_offset, last_hlc = excluded.last_hlc",
            params![format!("snapshot:{stem}"), snap_size as i64, stem],
        )?;
        Ok(final_path)
    }

    /// Merge `source` tag into `target` tag: reparents active children of `source` under
    /// `target`, transfers all explicit `entry_tags`, re-canonicalizes antichains, and
    /// soft-deletes `source`.
    pub fn merge_tags(&mut self, source: TagId, target: TagId) -> Result<()> {
        if source == target {
            return Ok(());
        }
        self.get_tag(source)?;
        self.get_tag(target)?;
        if is_ancestor_or_self(&self.conn, source, target)? {
            return Err(TaggyError::CycleDetected);
        }

        let children: Vec<(TagId, String)> = {
            let mut stmt = self.conn.prepare(
                "SELECT id, name FROM tags WHERE parent_id = ?1 AND deleted = 0",
            )?;
            let rows = stmt.query_map(params![source.to_string()], |r| {
                Ok((
                    TagId::from_str(&r.get::<_, String>(0)?).unwrap(),
                    r.get::<_, String>(1)?,
                ))
            })?;
            rows.collect::<std::result::Result<Vec<_>, _>>()?
        };
        for (cid, cname) in &children {
            self.ensure_no_sibling_collision(Some(target), cname, Some(*cid))?;
        }

        let entries: Vec<EntryId> = {
            let mut stmt = self
                .conn
                .prepare("SELECT entry_id FROM entry_tags WHERE tag_id = ?1")?;
            let rows = stmt.query_map(params![source.to_string()], |r| {
                Ok(EntryId::from_str(&r.get::<_, String>(0)?).unwrap())
            })?;
            rows.collect::<std::result::Result<Vec<_>, _>>()?
        };

        let mut ops = Vec::new();
        for (cid, _) in &children {
            ops.push(self.make_op(OpKind::MoveTag {
                tag_id: *cid,
                new_parent_id: Some(target),
            }));
        }
        for eid in &entries {
            ops.push(self.make_op(OpKind::TagEntry {
                entry_id: *eid,
                tag_id: target,
            }));
            ops.push(self.make_op(OpKind::UntagEntry {
                entry_id: *eid,
                tag_id: source,
            }));
        }
        let del_op = self.make_op(OpKind::DeleteTag {
            tag_id: source,
            mode: DeleteTagMode::PromoteChildren,
        });
        let hlc_s = del_op.hlc.to_string();
        ops.push(del_op);

        let tx = self.conn.transaction()?;
        for (cid, _) in &children {
            tx.execute(
                "UPDATE tags SET parent_id = ?1, parent_hlc = ?2, updated_hlc = ?2 WHERE id = ?3",
                params![target.to_string(), hlc_s, cid.to_string()],
            )?;
        }
        for eid in &entries {
            tx.execute(
                "INSERT OR REPLACE INTO entry_tags (entry_id, tag_id, updated_hlc) VALUES (?1, ?2, ?3)",
                params![eid.to_string(), target.to_string(), hlc_s],
            )?;
            tx.execute(
                "DELETE FROM entry_tags WHERE entry_id = ?1 AND tag_id = ?2",
                params![eid.to_string(), source.to_string()],
            )?;
        }
        tx.execute(
            "UPDATE tags SET deleted = 1, updated_hlc = ?1 WHERE id = ?2",
            params![hlc_s, source.to_string()],
        )?;
        rebuild_tag_closure(&tx)?;
        canonicalize_all_entry_tags(&tx)?;
        tx.commit()?;
        self.persist_ops_and_cursor(&ops)?;
        Ok(())
    }

    pub(crate) fn make_op(&mut self, kind: OpKind) -> Op {
        Op {
            hlc: self.clock.now(),
            op_id: OpId::new_v7(),
            kind,
        }
    }

    pub(crate) fn persist_ops_and_cursor(&self, ops: &[Op]) -> Result<()> {
        if ops.is_empty() {
            return Ok(());
        }
        append_ops(&self.root, self.device_id, ops)?;
        let oplog_path = crate::workspace_fs::oplog_file_path(&self.root, self.device_id);
        let size = std::fs::metadata(&oplog_path)?.len();
        let last_hlc = ops.last().map(|o| o.hlc.to_string()).unwrap_or_default();
        self.conn.execute(
            "INSERT INTO sync_cursors (device_id, byte_offset, last_hlc)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(device_id) DO UPDATE SET byte_offset = excluded.byte_offset, last_hlc = excluded.last_hlc",
            params![self.device_id.to_string(), size as i64, last_hlc],
        )?;
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Tag CRUD & Hierarchy
    // -------------------------------------------------------------------------

    pub fn list_tags(&self) -> Result<Vec<TagRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, parent_id, name, color, sort_order
             FROM tags
             WHERE deleted = 0
             ORDER BY sort_order ASC, name COLLATE NOCASE ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            let id_s: String = r.get(0)?;
            let parent_s: Option<String> = r.get(1)?;
            Ok(TagRecord {
                id: TagId::from_str(&id_s).unwrap(),
                parent_id: parent_s.map(|s| TagId::from_str(&s).unwrap()),
                name: r.get(2)?,
                color: r.get(3)?,
                sort_order: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    pub fn get_tag(&self, tag_id: TagId) -> Result<TagRecord> {
        self.conn
            .query_row(
                "SELECT id, parent_id, name, color, sort_order
                 FROM tags WHERE id = ?1 AND deleted = 0",
                params![tag_id.to_string()],
                |r| {
                    let id_s: String = r.get(0)?;
                    let parent_s: Option<String> = r.get(1)?;
                    Ok(TagRecord {
                        id: TagId::from_str(&id_s).unwrap(),
                        parent_id: parent_s.map(|s| TagId::from_str(&s).unwrap()),
                        name: r.get(2)?,
                        color: r.get(3)?,
                        sort_order: r.get(4)?,
                    })
                },
            )
            .optional()?
            .ok_or(TaggyError::TagNotFound(tag_id))
    }

    pub fn create_tag(
        &mut self,
        parent_id: Option<TagId>,
        name: &str,
        color: Option<String>,
    ) -> Result<TagId> {
        let name = validate_tag_name(name)?;
        if let Some(pid) = parent_id {
            self.get_tag(pid)?;
        }
        self.ensure_no_sibling_collision(parent_id, &name, None)?;

        let tag_id = TagId::new_v7();
        let op = self.make_op(OpKind::CreateTag {
            tag_id,
            parent_id,
            name: name.clone(),
            color: color.clone(),
        });
        let hlc_s = op.hlc.to_string();

        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO tags (id, parent_id, name, color, deleted, name_hlc, parent_hlc, color_hlc, updated_hlc)
             VALUES (?1, ?2, ?3, ?4, 0, ?5, ?5, ?5, ?5)",
            params![
                tag_id.to_string(),
                parent_id.map(|p| p.to_string()),
                name,
                color,
                hlc_s,
            ],
        )?;
        insert_closure_for_new_tag(&tx, tag_id, parent_id)?;
        tx.commit()?;
        self.persist_ops_and_cursor(&[op])?;
        Ok(tag_id)
    }

    /// Resolve a full tag path (e.g. `"foo/bar/baz"`) matching case-insensitively.
    pub fn resolve_tag_path(&self, path: &str) -> Result<Option<TagId>> {
        let segments = split_tag_path(path)?;
        let mut parent: Option<TagId> = None;
        for seg in segments {
            let found: Option<String> = match parent {
                None => self
                    .conn
                    .query_row(
                        "SELECT id FROM tags WHERE parent_id IS NULL AND name = ?1 COLLATE NOCASE AND deleted = 0",
                        params![seg],
                        |r| r.get(0),
                    )
                    .optional()?,
                Some(pid) => self
                    .conn
                    .query_row(
                        "SELECT id FROM tags WHERE parent_id = ?1 AND name = ?2 COLLATE NOCASE AND deleted = 0",
                        params![pid.to_string(), seg],
                        |r| r.get(0),
                    )
                    .optional()?,
            };
            let Some(id_s) = found else {
                return Ok(None);
            };
            parent = Some(TagId::from_str(&id_s).unwrap());
        }
        Ok(parent)
    }

    /// Resolve all tag IDs whose leaf name matches `name` (case-insensitive).
    pub fn find_tags_by_leaf_name(&self, name: &str) -> Result<Vec<TagId>> {
        let mut stmt = self.conn.prepare(
            "SELECT id FROM tags WHERE name = ?1 COLLATE NOCASE AND deleted = 0 ORDER BY id",
        )?;
        let rows = stmt.query_map(params![name], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(TagId::from_str(&row?).unwrap());
        }
        Ok(out)
    }

    /// Ensure a tag path like `"foo/bar/baz"` exists, creating any missing segments.
    pub fn ensure_tag_path(&mut self, path: &str) -> Result<TagId> {
        let segments = split_tag_path(path)?;
        let mut parent: Option<TagId> = None;
        for seg in segments {
            let existing: Option<String> = match parent {
                None => self
                    .conn
                    .query_row(
                        "SELECT id FROM tags WHERE parent_id IS NULL AND name = ?1 COLLATE NOCASE AND deleted = 0",
                        params![seg],
                        |r| r.get(0),
                    )
                    .optional()?,
                Some(pid) => self
                    .conn
                    .query_row(
                        "SELECT id FROM tags WHERE parent_id = ?1 AND name = ?2 COLLATE NOCASE AND deleted = 0",
                        params![pid.to_string(), seg],
                        |r| r.get(0),
                    )
                    .optional()?,
            };
            parent = Some(match existing {
                Some(id_s) => TagId::from_str(&id_s).unwrap(),
                None => self.create_tag(parent, &seg, None)?,
            });
        }
        Ok(parent.unwrap())
    }

    /// Return the full canonical path `"foo/bar/baz"` for a tag ID.
    pub fn tag_full_path(&self, tag_id: TagId) -> Result<String> {
        let mut stmt = self.conn.prepare(
            "SELECT t.name
             FROM tag_closure tc
             JOIN tags t ON t.id = tc.ancestor_id
             WHERE tc.descendant_id = ?1 AND t.deleted = 0
             ORDER BY tc.depth DESC",
        )?;
        let parts: Vec<String> = stmt
            .query_map(params![tag_id.to_string()], |r| r.get(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        if parts.is_empty() {
            return Err(TaggyError::TagNotFound(tag_id));
        }
        Ok(parts.join("/"))
    }

    pub fn rename_tag(&mut self, tag_id: TagId, new_name: &str) -> Result<()> {
        let current = self.get_tag(tag_id)?;
        let name = validate_tag_name(new_name)?;
        self.ensure_no_sibling_collision(current.parent_id, &name, Some(tag_id))?;

        let op = self.make_op(OpKind::RenameTag {
            tag_id,
            name: name.clone(),
        });
        let hlc_s = op.hlc.to_string();
        self.conn.execute(
            "UPDATE tags SET name = ?1, name_hlc = ?2, updated_hlc = ?2 WHERE id = ?3",
            params![name, hlc_s, tag_id.to_string()],
        )?;
        self.persist_ops_and_cursor(&[op])?;
        Ok(())
    }

    pub fn recolor_tag(&mut self, tag_id: TagId, color: Option<String>) -> Result<()> {
        self.get_tag(tag_id)?;
        let op = self.make_op(OpKind::RecolorTag {
            tag_id,
            color: color.clone(),
        });
        let hlc_s = op.hlc.to_string();
        self.conn.execute(
            "UPDATE tags SET color = ?1, color_hlc = ?2, updated_hlc = ?2 WHERE id = ?3",
            params![color, hlc_s, tag_id.to_string()],
        )?;
        self.persist_ops_and_cursor(&[op])?;
        Ok(())
    }

    pub fn move_tag(&mut self, tag_id: TagId, new_parent_id: Option<TagId>) -> Result<()> {
        let current = self.get_tag(tag_id)?;
        if let Some(pid) = new_parent_id {
            self.get_tag(pid)?;
            if is_ancestor_or_self(&self.conn, tag_id, pid)? {
                return Err(TaggyError::CycleDetected);
            }
        }
        if current.parent_id == new_parent_id {
            return Ok(());
        }
        self.ensure_no_sibling_collision(new_parent_id, &current.name, Some(tag_id))?;

        let op = self.make_op(OpKind::MoveTag {
            tag_id,
            new_parent_id,
        });
        let hlc_s = op.hlc.to_string();

        let tx = self.conn.transaction()?;
        tx.execute(
            "UPDATE tags SET parent_id = ?1, parent_hlc = ?2, updated_hlc = ?2 WHERE id = ?3",
            params![
                new_parent_id.map(|p| p.to_string()),
                hlc_s,
                tag_id.to_string()
            ],
        )?;
        rebuild_tag_closure(&tx)?;
        canonicalize_all_entry_tags(&tx)?;
        tx.commit()?;
        self.persist_ops_and_cursor(&[op])?;
        Ok(())
    }

    pub fn delete_tag(&mut self, tag_id: TagId, mode: DeleteTagMode) -> Result<()> {
        let current = self.get_tag(tag_id)?;
        let op = self.make_op(OpKind::DeleteTag { tag_id, mode });
        let hlc_s = op.hlc.to_string();

        let tx = self.conn.transaction()?;
        match mode {
            DeleteTagMode::PromoteChildren => {
                // Collect children and detect sibling name conflicts under the promoted parent.
                let mut stmt = tx.prepare(
                    "SELECT id, name FROM tags WHERE parent_id = ?1 AND deleted = 0",
                )?;
                let children: Vec<(String, String)> = stmt
                    .query_map(params![tag_id.to_string()], |r| {
                        Ok((r.get(0)?, r.get(1)?))
                    })?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                drop(stmt);

                for (cid, cname) in children {
                    let cid_t = TagId::from_str(&cid).unwrap();
                    if Self::has_sibling_collision_tx(&tx, current.parent_id, &cname, Some(cid_t))? {
                        return Err(TaggyError::DuplicateTagName(cname));
                    }
                    tx.execute(
                        "UPDATE tags SET parent_id = ?1, parent_hlc = ?2, updated_hlc = ?2 WHERE id = ?3",
                        params![current.parent_id.map(|p| p.to_string()), hlc_s, cid],
                    )?;
                }
                tx.execute(
                    "UPDATE tags SET deleted = 1, updated_hlc = ?1 WHERE id = ?2",
                    params![hlc_s, tag_id.to_string()],
                )?;
                tx.execute(
                    "DELETE FROM entry_tags WHERE tag_id = ?1",
                    params![tag_id.to_string()],
                )?;
            }
            DeleteTagMode::Cascade => {
                let mut stmt = tx.prepare(
                    "SELECT descendant_id FROM tag_closure WHERE ancestor_id = ?1",
                )?;
                let subtree: Vec<String> = stmt
                    .query_map(params![tag_id.to_string()], |r| r.get(0))?
                    .collect::<std::result::Result<Vec<_>, _>>()?;
                drop(stmt);
                for id in subtree {
                    tx.execute(
                        "UPDATE tags SET deleted = 1, updated_hlc = ?1 WHERE id = ?2",
                        params![hlc_s, id],
                    )?;
                    tx.execute("DELETE FROM entry_tags WHERE tag_id = ?1", params![id])?;
                }
            }
        }
        rebuild_tag_closure(&tx)?;
        tx.commit()?;
        self.persist_ops_and_cursor(&[op])?;
        Ok(())
    }

    pub fn tag_counts(&self) -> Result<HashMap<TagId, TagCounts>> {
        let mut counts: HashMap<TagId, TagCounts> = HashMap::new();
        for tag in self.list_tags()? {
            counts.insert(tag.id, TagCounts::default());
        }

        // Direct (unrefined) counts
        {
            let mut stmt = self.conn.prepare(
                "SELECT et.tag_id, COUNT(DISTINCT et.entry_id)
                 FROM entry_tags et
                 JOIN tags t ON t.id = et.tag_id AND t.deleted = 0
                 GROUP BY et.tag_id",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
            for row in rows {
                let (tid_s, c) = row?;
                if let Ok(tid) = TagId::from_str(&tid_s) {
                    counts.entry(tid).or_default().direct = c.max(0) as usize;
                }
            }
        }

        // Subtree counts (using closure table)
        {
            let mut stmt = self.conn.prepare(
                "SELECT tc.ancestor_id, COUNT(DISTINCT et.entry_id)
                 FROM tag_closure tc
                 JOIN entry_tags et ON et.tag_id = tc.descendant_id
                 JOIN tags t ON t.id = tc.ancestor_id AND t.deleted = 0
                 GROUP BY tc.ancestor_id",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
            for row in rows {
                let (tid_s, c) = row?;
                if let Ok(tid) = TagId::from_str(&tid_s) {
                    counts.entry(tid).or_default().subtree = c.max(0) as usize;
                }
            }
        }

        Ok(counts)
    }

    fn ensure_no_sibling_collision(
        &self,
        parent_id: Option<TagId>,
        name: &str,
        exclude: Option<TagId>,
    ) -> Result<()> {
        let exclude_s = exclude.map(|e| e.to_string()).unwrap_or_default();
        let exists: bool = match parent_id {
            None => self.conn.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM tags
                    WHERE parent_id IS NULL AND name = ?1 COLLATE NOCASE AND deleted = 0 AND id != ?2
                )",
                params![name, exclude_s],
                |r| r.get(0),
            )?,
            Some(pid) => self.conn.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM tags
                    WHERE parent_id = ?1 AND name = ?2 COLLATE NOCASE AND deleted = 0 AND id != ?3
                )",
                params![pid.to_string(), name, exclude_s],
                |r| r.get(0),
            )?,
        };
        if exists {
            Err(TaggyError::DuplicateTagName(name.to_string()))
        } else {
            Ok(())
        }
    }

    fn has_sibling_collision_tx(
        tx: &rusqlite::Transaction<'_>,
        parent_id: Option<TagId>,
        name: &str,
        exclude: Option<TagId>,
    ) -> Result<bool> {
        let exclude_s = exclude.map(|e| e.to_string()).unwrap_or_default();
        let exists: bool = match parent_id {
            None => tx.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM tags
                    WHERE parent_id IS NULL AND name = ?1 COLLATE NOCASE AND deleted = 0 AND id != ?2
                )",
                params![name, exclude_s],
                |r| r.get(0),
            )?,
            Some(pid) => tx.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM tags
                    WHERE parent_id = ?1 AND name = ?2 COLLATE NOCASE AND deleted = 0 AND id != ?3
                )",
                params![pid.to_string(), name, exclude_s],
                |r| r.get(0),
            )?,
        };
        Ok(exists)
    }

    // -------------------------------------------------------------------------
    // Entries & Canonical Antichain Tagging
    // -------------------------------------------------------------------------

    /// Ensure an entry row exists for a relative path on disk (unmanaged if new).
    pub fn ensure_entry_for_path(
        &mut self,
        rel_path: &str,
        kind: EntryKind,
        size: Option<u64>,
        mtime_ms: Option<i64>,
    ) -> Result<EntryId> {
        let norm = normalize_rel_str(rel_path)?;
        let existing: Option<String> = self
            .conn
            .query_row(
                "SELECT id FROM entries WHERE rel_path = ?1 AND status = 'present'",
                params![norm],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(id_s) = existing {
            return Ok(EntryId::from_str(&id_s).unwrap());
        }
        let id = EntryId::new_v7();
        let hlc_s = self.clock.now().to_string();
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO entries (id, kind, rel_path, managed, size, mtime_ms, status, created_hlc, updated_hlc)
             VALUES (?1, ?2, ?3, 0, ?4, ?5, 'present', ?6, ?6)",
            params![id.to_string(), kind.as_str(), norm, size.map(|v| v as i64), mtime_ms, hlc_s],
        )?;
        upsert_fts_entry(&tx, &id.to_string(), &norm)?;
        tx.commit()?;
        Ok(id)
    }

    /// Tag an entry using Canonical Antichain semantics:
    /// - If the entry already has `tag_id` or any descendant of `tag_id`, this is a no-op.
    /// - Otherwise, removes any existing strict ancestors of `tag_id` and inserts `tag_id`.
    /// - Promotes an unmanaged entry to managed and emits `UpsertEntry` before `TagEntry`.
    pub fn tag_entry(&mut self, entry_id: EntryId, tag_id: TagId) -> Result<()> {
        self.get_tag(tag_id)?;
        struct RawEntry {
            kind: String,
            rel_path: String,
            managed: i64,
            size: Option<i64>,
            mtime_ms: Option<i64>,
            quick_hash: Option<String>,
            content_hash: Option<String>,
            dir_sig: Option<String>,
        }
        let raw = self
            .conn
            .query_row(
                "SELECT kind, rel_path, managed, size, mtime_ms, quick_hash, content_hash, dir_sig
                 FROM entries WHERE id = ?1",
                params![entry_id.to_string()],
                |r| {
                    Ok(RawEntry {
                        kind: r.get(0)?,
                        rel_path: r.get(1)?,
                        managed: r.get(2)?,
                        size: r.get(3)?,
                        mtime_ms: r.get(4)?,
                        quick_hash: r.get(5)?,
                        content_hash: r.get(6)?,
                        dir_sig: r.get(7)?,
                    })
                },
            )
            .optional()?
            .ok_or(TaggyError::EntryNotFound(entry_id))?;
        let RawEntry {
            kind,
            rel_path,
            managed,
            size,
            mtime_ms,
            mut quick_hash,
            mut content_hash,
            mut dir_sig,
        } = raw;

        // Check if entry already holds tag_id or any descendant (no-op to avoid downgrading).
        let covered: bool = self.conn.query_row(
            "SELECT EXISTS(
                SELECT 1
                FROM entry_tags et
                JOIN tag_closure tc ON tc.descendant_id = et.tag_id
                WHERE et.entry_id = ?1 AND tc.ancestor_id = ?2
            )",
            params![entry_id.to_string(), tag_id.to_string()],
            |r| r.get(0),
        )?;
        if covered {
            return Ok(());
        }

        let entry_kind = EntryKind::parse(&kind);
        let mut os_file_id: Option<OsFileId> = None;
        let mut ops = Vec::new();
        if managed == 0 {
            let abs = join_rel_path(&self.root, &rel_path);
            if abs.exists() {
                os_file_id = OsFileId::from_path(&abs).ok();
                match entry_kind {
                    EntryKind::File => {
                        let actual_size = size.map(|v| v as u64).or_else(|| {
                            std::fs::metadata(&abs).ok().map(|m| m.len())
                        });
                        if quick_hash.is_none() {
                            quick_hash = compute_quick_hash(&abs).ok();
                        }
                        if content_hash.is_none()
                            && actual_size.is_some_and(|s| s <= self.config.eager_hash_max_bytes)
                        {
                            content_hash = compute_full_hash(&abs).ok();
                        }
                    }
                    EntryKind::Dir => {
                        if dir_sig.is_none() {
                            dir_sig = DirSignature::from_dir(&abs)
                                .ok()
                                .and_then(|s| s.to_json().ok());
                        }
                    }
                }
            }
            ops.push(self.make_op(OpKind::UpsertEntry {
                entry_id,
                entry_kind,
                rel_path,
                size: size.map(|v| v as u64),
                mtime_ms,
                quick_hash: quick_hash.clone(),
                content_hash: content_hash.clone(),
                dir_sig: dir_sig.clone(),
            }));
        }

        // Collect strict ancestors currently held explicitly so oplog records their removal cleanly.
        let ancestors_to_remove: Vec<TagId> = {
            let mut stmt = self.conn.prepare(
                "SELECT et.tag_id
                 FROM entry_tags et
                 JOIN tag_closure tc ON tc.ancestor_id = et.tag_id
                 WHERE et.entry_id = ?1 AND tc.descendant_id = ?2 AND tc.depth > 0",
            )?;
            let rows = stmt.query_map(
                params![entry_id.to_string(), tag_id.to_string()],
                |r| r.get::<_, String>(0),
            )?;
            rows.filter_map(|r| r.ok())
                .filter_map(|s| TagId::from_str(&s).ok())
                .collect()
        };
        for anc in &ancestors_to_remove {
            ops.push(self.make_op(OpKind::UntagEntry {
                entry_id,
                tag_id: *anc,
            }));
        }
        let tag_op = self.make_op(OpKind::TagEntry { entry_id, tag_id });
        let tag_hlc = tag_op.hlc.to_string();
        ops.push(tag_op);

        let tx = self.conn.transaction()?;
        if managed == 0 {
            tx.execute(
                "UPDATE entries
                 SET managed = 1,
                     quick_hash = COALESCE(?1, quick_hash),
                     content_hash = COALESCE(?2, content_hash),
                     dir_sig = COALESCE(?3, dir_sig),
                     updated_hlc = ?4
                 WHERE id = ?5",
                params![
                    quick_hash,
                    content_hash,
                    dir_sig,
                    tag_hlc,
                    entry_id.to_string()
                ],
            )?;
            if let Some(fid) = os_file_id {
                let now_ms = crate::hlc::current_wall_ms() as i64;
                tx.execute(
                    "DELETE FROM local_file_ids WHERE volume_id = ?1 AND file_id = ?2",
                    params![fid.volume_id, fid.file_id],
                )?;
                tx.execute(
                    "INSERT OR REPLACE INTO local_file_ids (entry_id, volume_id, file_id, updated_at)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![entry_id.to_string(), fid.volume_id, fid.file_id, now_ms],
                )?;
            }
        }
        tx.execute(
            "INSERT OR REPLACE INTO entry_tags (entry_id, tag_id, updated_hlc) VALUES (?1, ?2, ?3)",
            params![entry_id.to_string(), tag_id.to_string(), tag_hlc],
        )?;
        canonicalize_entry_tags(&tx, &entry_id.to_string())?;
        tx.commit()?;

        self.persist_ops_and_cursor(&ops)?;
        Ok(())
    }

    pub fn untag_entry(&mut self, entry_id: EntryId, tag_id: TagId) -> Result<()> {
        let op = self.make_op(OpKind::UntagEntry { entry_id, tag_id });
        self.conn.execute(
            "DELETE FROM entry_tags WHERE entry_id = ?1 AND tag_id = ?2",
            params![entry_id.to_string(), tag_id.to_string()],
        )?;
        self.persist_ops_and_cursor(&[op])?;
        Ok(())
    }

    /// Replace an explicit child tag on an entry with its parent tag (if it has one).
    pub fn promote_entry_tag_to_parent(&mut self, entry_id: EntryId, tag_id: TagId) -> Result<()> {
        let tag = self.get_tag(tag_id)?;
        let untag_op = self.make_op(OpKind::UntagEntry { entry_id, tag_id });
        let mut ops = vec![untag_op];

        let tx = self.conn.transaction()?;
        tx.execute(
            "DELETE FROM entry_tags WHERE entry_id = ?1 AND tag_id = ?2",
            params![entry_id.to_string(), tag_id.to_string()],
        )?;
        tx.commit()?;

        if let Some(parent_id) = tag.parent_id {
            // Check if parent is already covered by another descendant on this entry.
            let covered: bool = self.conn.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM entry_tags et
                    JOIN tag_closure tc ON tc.descendant_id = et.tag_id
                    WHERE et.entry_id = ?1 AND tc.ancestor_id = ?2
                )",
                params![entry_id.to_string(), parent_id.to_string()],
                |r| r.get(0),
            )?;
            if !covered {
                let retag_op = self.make_op(OpKind::TagEntry {
                    entry_id,
                    tag_id: parent_id,
                });
                let hlc_s = retag_op.hlc.to_string();
                let tx = self.conn.transaction()?;
                tx.execute(
                    "INSERT OR REPLACE INTO entry_tags (entry_id, tag_id, updated_hlc) VALUES (?1, ?2, ?3)",
                    params![entry_id.to_string(), parent_id.to_string(), hlc_s],
                )?;
                canonicalize_entry_tags(&tx, &entry_id.to_string())?;
                tx.commit()?;
                ops.push(retag_op);
            }
        }
        self.persist_ops_and_cursor(&ops)?;
        Ok(())
    }

    pub fn entry_explicit_tags(&self, entry_id: EntryId) -> Result<Vec<TagId>> {
        let mut stmt = self.conn.prepare(
            "SELECT et.tag_id
             FROM entry_tags et
             JOIN tags t ON t.id = et.tag_id AND t.deleted = 0
             WHERE et.entry_id = ?1
             ORDER BY t.name COLLATE NOCASE ASC, et.tag_id ASC",
        )?;
        let rows = stmt.query_map(params![entry_id.to_string()], |r| r.get::<_, String>(0))?;
        Ok(rows
            .collect::<std::result::Result<Vec<_>, _>>()?
            .into_iter()
            .map(|s| TagId::from_str(&s).unwrap())
            .collect())
    }

    /// Return all explicit tags plus all implied ancestor tags.
    pub fn entry_effective_tags(&self, entry_id: EntryId) -> Result<HashSet<TagId>> {
        let mut stmt = self.conn.prepare(
            "SELECT DISTINCT tc.ancestor_id
             FROM entry_tags et
             JOIN tag_closure tc ON tc.descendant_id = et.tag_id
             JOIN tags t ON t.id = tc.ancestor_id AND t.deleted = 0
             WHERE et.entry_id = ?1",
        )?;
        let rows = stmt.query_map(params![entry_id.to_string()], |r| r.get::<_, String>(0))?;
        Ok(rows
            .collect::<std::result::Result<Vec<_>, _>>()?
            .into_iter()
            .map(|s| TagId::from_str(&s).unwrap())
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn multi_root_and_cross_level_duplicate_names() {
        let dir = tempdir().unwrap();
        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        let foo = ws.create_tag(None, "foo", None).unwrap();
        let bar = ws.create_tag(None, "bar", None).unwrap();
        let foo_bar = ws.create_tag(Some(foo), "bar", None).unwrap();
        let bar_foo = ws.create_tag(Some(bar), "foo", None).unwrap();

        assert_ne!(foo_bar, bar_foo);
        assert_eq!(ws.tag_full_path(foo_bar).unwrap(), "foo/bar");
        assert_eq!(ws.tag_full_path(bar_foo).unwrap(), "bar/foo");
        assert_eq!(ws.resolve_tag_path("foo/bar").unwrap(), Some(foo_bar));
        assert_eq!(ws.resolve_tag_path("bar/foo").unwrap(), Some(bar_foo));
        assert!(matches!(
            ws.create_tag(None, "FOO", None),
            Err(TaggyError::DuplicateTagName(_))
        ));
    }

    #[test]
    fn antichain_semantics_and_promote_to_parent() {
        let dir = tempdir().unwrap();
        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        let foo = ws.ensure_tag_path("foo").unwrap();
        let bar = ws.ensure_tag_path("foo/bar").unwrap();
        let e = ws
            .ensure_entry_for_path("a.wav", EntryKind::File, Some(100), None)
            .unwrap();

        // Tag foo -> [foo]
        ws.tag_entry(e, foo).unwrap();
        assert_eq!(ws.entry_explicit_tags(e).unwrap(), vec![foo]);

        // Tag foo/bar -> replaces foo with foo/bar
        ws.tag_entry(e, bar).unwrap();
        assert_eq!(ws.entry_explicit_tags(e).unwrap(), vec![bar]);
        assert!(ws.entry_effective_tags(e).unwrap().contains(&foo));
        assert!(ws.entry_effective_tags(e).unwrap().contains(&bar));

        // Tag foo again -> no-op (never downgrades)
        ws.tag_entry(e, foo).unwrap();
        assert_eq!(ws.entry_explicit_tags(e).unwrap(), vec![bar]);

        // Counts: foo has subtree=1, direct=0; bar has subtree=1, direct=1
        let counts = ws.tag_counts().unwrap();
        assert_eq!(counts[&foo], TagCounts { subtree: 1, direct: 0 });
        assert_eq!(counts[&bar], TagCounts { subtree: 1, direct: 1 });

        // Promote back to parent -> [foo]
        ws.promote_entry_tag_to_parent(e, bar).unwrap();
        assert_eq!(ws.entry_explicit_tags(e).unwrap(), vec![foo]);
        let counts = ws.tag_counts().unwrap();
        assert_eq!(counts[&foo], TagCounts { subtree: 1, direct: 1 });
        assert_eq!(counts[&bar], TagCounts { subtree: 0, direct: 0 });
    }

    #[test]
    fn move_tag_rejects_cycles_and_recanonicalizes() {
        let dir = tempdir().unwrap();
        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        let a = ws.ensure_tag_path("a").unwrap();
        let a1 = ws.ensure_tag_path("a/1").unwrap();
        let b = ws.ensure_tag_path("b").unwrap();

        assert!(matches!(ws.move_tag(a, Some(a1)), Err(TaggyError::CycleDetected)));

        let e = ws
            .ensure_entry_for_path("track.wav", EntryKind::File, Some(50), None)
            .unwrap();
        ws.tag_entry(e, a).unwrap();
        ws.tag_entry(e, b).unwrap();
        assert_eq!(ws.entry_explicit_tags(e).unwrap().len(), 2);

        // Moving b under a must drop explicit a from e
        ws.move_tag(b, Some(a)).unwrap();
        assert_eq!(ws.entry_explicit_tags(e).unwrap(), vec![b]);
        assert_eq!(ws.tag_full_path(b).unwrap(), "a/b");
    }

    #[test]
    fn folder_tags_do_not_inherit_to_children() {
        let dir = tempdir().unwrap();
        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        let stem = ws.ensure_tag_path("stem").unwrap();
        let d = ws
            .ensure_entry_for_path("vocals", EntryKind::Dir, None, None)
            .unwrap();
        let f = ws
            .ensure_entry_for_path("vocals/lead.wav", EntryKind::File, Some(10), None)
            .unwrap();

        ws.tag_entry(d, stem).unwrap();
        assert_eq!(ws.entry_explicit_tags(d).unwrap(), vec![stem]);
        assert!(ws.entry_explicit_tags(f).unwrap().is_empty());
        assert!(ws.entry_effective_tags(f).unwrap().is_empty());
    }

    #[test]
    fn compact_snapshot_rebuilds_deleted_local_db_with_delta_ops() {
        let dir = tempdir().unwrap();
        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        let foo = ws.ensure_tag_path("foo").unwrap();
        let bar = ws.ensure_tag_path("foo/bar").unwrap();
        let e1 = ws
            .ensure_entry_for_path("a.wav", EntryKind::File, Some(10), None)
            .unwrap();
        ws.tag_entry(e1, bar).unwrap();

        let snap = ws.compact_snapshot().unwrap();
        assert!(snap.is_file());

        // Add delta ops AFTER snapshot compaction.
        let baz = ws.ensure_tag_path("baz").unwrap();
        let e2 = ws
            .ensure_entry_for_path("b.wav", EntryKind::File, Some(20), None)
            .unwrap();
        ws.tag_entry(e2, baz).unwrap();
        drop(ws);

        // Delete local SQLite index completely and rebuild from snapshot + delta oplog.
        let db_path = crate::workspace_fs::index_db_path(dir.path());
        std::fs::remove_file(&db_path).unwrap();

        let ws2 = Workspace::open(dir.path()).unwrap();
        assert_eq!(ws2.resolve_tag_path("foo").unwrap(), Some(foo));
        assert_eq!(ws2.resolve_tag_path("foo/bar").unwrap(), Some(bar));
        assert_eq!(ws2.resolve_tag_path("baz").unwrap(), Some(baz));
        assert_eq!(ws2.entry_explicit_tags(e1).unwrap(), vec![bar]);
        assert_eq!(ws2.entry_explicit_tags(e2).unwrap(), vec![baz]);
    }

    #[test]
    fn merge_tags_transfers_entries_children_and_enforces_antichain() {
        let dir = tempdir().unwrap();
        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        let sfx = ws.ensure_tag_path("sfx").unwrap();
        let sfx_dup = ws.ensure_tag_path("sfx_dup").unwrap();
        let boom = ws.create_tag(Some(sfx_dup), "boom", None).unwrap();

        let e1 = ws
            .ensure_entry_for_path("hit.wav", EntryKind::File, Some(10), None)
            .unwrap();
        let e2 = ws
            .ensure_entry_for_path("both.wav", EntryKind::File, Some(20), None)
            .unwrap();
        ws.tag_entry(e1, sfx_dup).unwrap();
        ws.tag_entry(e2, sfx).unwrap();
        ws.tag_entry(e2, sfx_dup).unwrap();

        ws.merge_tags(sfx_dup, sfx).unwrap();

        assert!(ws.get_tag(sfx_dup).is_err());
        assert_eq!(ws.tag_full_path(boom).unwrap(), "sfx/boom");
        assert_eq!(ws.entry_explicit_tags(e1).unwrap(), vec![sfx]);
        assert_eq!(ws.entry_explicit_tags(e2).unwrap(), vec![sfx]);
    }
}

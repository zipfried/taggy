use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use rusqlite::{Connection, OptionalExtension, params};

use crate::config::WorkspaceConfig;
use crate::db::{
    canonicalize_all_entry_tags, canonicalize_entry_tags, delete_fts_entry,
    insert_closure_for_new_tag, is_ancestor_or_self, open_db, rebuild_tag_closure, upsert_fts_entry,
};
use crate::error::{Result, TaggyError};
use crate::hash::{DirSignature, compute_full_hash, compute_quick_hash};
use crate::hlc::{Hlc, HlcClock};
use crate::id::{DeviceId, EntryId, OpId, TagGroupId, TagId};
use crate::oplog::{
    DeleteTagMode, EntryKind, EntryStatus, Op, OpKind, SnapshotHeader, append_ops,
    has_pending_oplog_changes, read_all_ops, replay_ops_into_db,
};
use crate::os_id::OsFileId;
use crate::path::{
    TAGGY_DIR, join_rel_path, normalize_rel_path, normalize_rel_str, split_tag_path,
    validate_tag_group_name, validate_tag_name,
};
use crate::query::SortOrder;
use crate::workspace_fs::{
    index_db_path, init_workspace, is_nested_workspace_dir, load_or_init_device_id,
    load_workspace_config,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SidebarItemId {
    Tag(TagId),
    Group(TagGroupId),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagGroupRecord {
    pub id: TagGroupId,
    pub parent_tag_id: Option<TagId>,
    pub parent_group_id: Option<TagGroupId>,
    pub name: String,
    pub sort_order: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagRecord {
    pub id: TagId,
    pub parent_id: Option<TagId>,
    pub group_id: Option<TagGroupId>,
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

/// Unified item for lazy directory browsing, tag filtering, and search results.
/// Plain disk files have `entry_id: None` and are never written to SQLite until tagged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowseItem {
    pub entry_id: Option<EntryId>,
    pub kind: EntryKind,
    pub rel_path: String,
    pub size: Option<u64>,
    pub mtime_ms: Option<i64>,
    pub status: EntryStatus,
    pub explicit_tags: Vec<TagId>,
}

impl From<EntryRecord> for BrowseItem {
    fn from(r: EntryRecord) -> Self {
        Self {
            entry_id: Some(r.id),
            kind: r.kind,
            rel_path: r.rel_path,
            size: r.size,
            mtime_ms: r.mtime_ms,
            status: r.status,
            explicit_tags: r.explicit_tags,
        }
    }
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

        // Active tag groups in topological depth order (shallowest parent_group_id first).
        struct SnapGroup {
            group_id: TagGroupId,
            parent_tag_id: Option<TagId>,
            parent_group_id: Option<TagGroupId>,
            name: String,
            sort_order: i64,
            hlc: Hlc,
        }
        let mut groups: Vec<SnapGroup> = {
            let mut stmt = self.conn.prepare(
                "SELECT id, parent_tag_id, parent_group_id, name, sort_order, updated_hlc
                 FROM tag_groups
                 WHERE deleted = 0
                 ORDER BY sort_order ASC, id ASC",
            )?;
            let rows = stmt.query_map([], |r| {
                let id_s: String = r.get(0)?;
                let pt_s: Option<String> = r.get(1)?;
                let pg_s: Option<String> = r.get(2)?;
                let name: String = r.get(3)?;
                let sort_order: i64 = r.get(4)?;
                let hlc_s: String = r.get(5)?;
                Ok(SnapGroup {
                    group_id: TagGroupId::from_str(&id_s).unwrap(),
                    parent_tag_id: pt_s.map(|s| TagId::from_str(&s).unwrap()),
                    parent_group_id: pg_s.map(|s| TagGroupId::from_str(&s).unwrap()),
                    name,
                    sort_order,
                    hlc: Hlc::from_str(&hlc_s).unwrap_or(snap_hlc),
                })
            })?;
            rows.collect::<std::result::Result<Vec<_>, _>>()?
        };
        let group_parents: HashMap<TagGroupId, Option<TagGroupId>> = groups
            .iter()
            .map(|g| (g.group_id, g.parent_group_id))
            .collect();
        let group_depth = |gid: TagGroupId| -> usize {
            let mut d = 0usize;
            let mut cur = group_parents.get(&gid).copied().flatten();
            let mut seen = HashSet::new();
            while let Some(pg) = cur {
                if !seen.insert(pg) {
                    break;
                }
                d += 1;
                cur = group_parents.get(&pg).copied().flatten();
            }
            d
        };
        groups.sort_by_key(|g| (group_depth(g.group_id), g.sort_order, g.group_id));
        for g in groups {
            let op = Op {
                hlc: g.hlc,
                op_id: OpId::new_v7(),
                kind: OpKind::CreateTagGroup {
                    group_id: g.group_id,
                    parent_tag_id: g.parent_tag_id,
                    parent_group_id: g.parent_group_id,
                    name: g.name,
                    sort_order: g.sort_order,
                },
            };
            lines.push(serde_json::to_string(&op)?);
        }

        // Active tags in topological order (shallowest depth first).
        struct SnapTag {
            tag_id: TagId,
            parent_id: Option<TagId>,
            group_id: Option<TagGroupId>,
            name: String,
            color: Option<String>,
            sort_order: i64,
            hlc: Hlc,
        }
        let tags: Vec<SnapTag> = {
            let mut stmt = self.conn.prepare(
                "SELECT t.id, t.parent_id, t.group_id, t.name, t.color, t.sort_order, t.updated_hlc,
                        COALESCE((SELECT MAX(depth) FROM tag_closure tc WHERE tc.descendant_id = t.id), 0) AS lvl
                 FROM tags t
                 WHERE t.deleted = 0
                 ORDER BY lvl ASC, t.sort_order ASC, t.id ASC",
            )?;
            let rows = stmt.query_map([], |r| {
                let id_s: String = r.get(0)?;
                let parent_s: Option<String> = r.get(1)?;
                let group_s: Option<String> = r.get(2)?;
                let name: String = r.get(3)?;
                let color: Option<String> = r.get(4)?;
                let sort_order: i64 = r.get(5)?;
                let hlc_s: String = r.get(6)?;
                Ok(SnapTag {
                    tag_id: TagId::from_str(&id_s).unwrap(),
                    parent_id: parent_s.map(|s| TagId::from_str(&s).unwrap()),
                    group_id: group_s.map(|s| TagGroupId::from_str(&s).unwrap()),
                    name,
                    color,
                    sort_order,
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
                    group_id: t.group_id,
                    name: t.name,
                    color: t.color,
                    sort_order: t.sort_order,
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
                    hlc: Hlc::new(e.hlc.wall_ms, e.hlc.counter.saturating_add(1), e.hlc.device_id),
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
                "UPDATE tags SET parent_id = ?1, parent_hlc = ?2, group_id = NULL, group_hlc = ?2, updated_hlc = ?2 WHERE id = ?3",
                params![target.to_string(), hlc_s, cid.to_string()],
            )?;
        }
        tx.execute(
            "UPDATE tag_groups SET deleted = 1, updated_hlc = ?1 WHERE parent_tag_id = ?2 AND deleted = 0",
            params![hlc_s, source.to_string()],
        )?;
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
    // Tag Group CRUD & Unified Container Ordering (visual grouping at any level)
    // -------------------------------------------------------------------------

    pub fn list_tag_groups(&self) -> Result<Vec<TagGroupRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, parent_tag_id, parent_group_id, name, sort_order
             FROM tag_groups
             WHERE deleted = 0
             ORDER BY sort_order ASC, name COLLATE NOCASE ASC, id ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            let id_s: String = r.get(0)?;
            let pt_s: Option<String> = r.get(1)?;
            let pg_s: Option<String> = r.get(2)?;
            Ok(TagGroupRecord {
                id: TagGroupId::from_str(&id_s).unwrap(),
                parent_tag_id: pt_s.map(|s| TagId::from_str(&s).unwrap()),
                parent_group_id: pg_s.map(|s| TagGroupId::from_str(&s).unwrap()),
                name: r.get(3)?,
                sort_order: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    pub fn get_tag_group(&self, group_id: TagGroupId) -> Result<TagGroupRecord> {
        self.conn
            .query_row(
                "SELECT id, parent_tag_id, parent_group_id, name, sort_order
                 FROM tag_groups WHERE id = ?1 AND deleted = 0",
                params![group_id.to_string()],
                |r| {
                    let id_s: String = r.get(0)?;
                    let pt_s: Option<String> = r.get(1)?;
                    let pg_s: Option<String> = r.get(2)?;
                    Ok(TagGroupRecord {
                        id: TagGroupId::from_str(&id_s).unwrap(),
                        parent_tag_id: pt_s.map(|s| TagId::from_str(&s).unwrap()),
                        parent_group_id: pg_s.map(|s| TagGroupId::from_str(&s).unwrap()),
                        name: r.get(3)?,
                        sort_order: r.get(4)?,
                    })
                },
            )
            .optional()?
            .ok_or(TaggyError::TagGroupNotFound(group_id))
    }

    fn ensure_no_group_name_collision(
        &self,
        parent_tag_id: Option<TagId>,
        parent_group_id: Option<TagGroupId>,
        name: &str,
        exclude: Option<TagGroupId>,
    ) -> Result<()> {
        let pt_s = parent_tag_id.map(|p| p.to_string()).unwrap_or_default();
        let pg_s = parent_group_id.map(|p| p.to_string()).unwrap_or_default();
        let exclude_s = exclude.map(|e| e.to_string()).unwrap_or_default();
        let exists: bool = self.conn.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM tag_groups
                WHERE COALESCE(parent_tag_id, '') = ?1
                  AND COALESCE(parent_group_id, '') = ?2
                  AND name = ?3 COLLATE NOCASE
                  AND deleted = 0
                  AND id != ?4
            )",
            params![pt_s, pg_s, name, exclude_s],
            |r| r.get(0),
        )?;
        if exists {
            Err(TaggyError::DuplicateTagGroupName(name.to_string()))
        } else {
            Ok(())
        }
    }

    fn is_group_ancestor_or_self(
        &self,
        candidate_ancestor: TagGroupId,
        node: TagGroupId,
    ) -> Result<bool> {
        let mut cur = Some(node);
        let mut seen = HashSet::new();
        while let Some(gid) = cur {
            if gid == candidate_ancestor {
                return Ok(true);
            }
            if !seen.insert(gid) {
                return Ok(true);
            }
            let next: Option<Option<String>> = self
                .conn
                .query_row(
                    "SELECT parent_group_id FROM tag_groups WHERE id = ?1 AND deleted = 0",
                    params![gid.to_string()],
                    |r| r.get(0),
                )
                .optional()?;
            cur = next.flatten().map(|s| TagGroupId::from_str(&s).unwrap());
        }
        Ok(false)
    }

    fn container_items(
        &self,
        parent_tag_id: Option<TagId>,
        parent_group_id: Option<TagGroupId>,
        exclude: Option<SidebarItemId>,
    ) -> Result<Vec<(SidebarItemId, i64)>> {
        let pt_s = parent_tag_id.map(|p| p.to_string()).unwrap_or_default();
        let pg_s = parent_group_id.map(|p| p.to_string()).unwrap_or_default();
        let mut items: Vec<(i64, String, u8, String, SidebarItemId)> = Vec::new();

        {
            let mut stmt = self.conn.prepare(
                "SELECT id, name, sort_order FROM tags
                 WHERE COALESCE(parent_id, '') = ?1
                   AND COALESCE(group_id, '') = ?2
                   AND deleted = 0",
            )?;
            let rows = stmt.query_map(params![pt_s, pg_s], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })?;
            for row in rows {
                let (id_s, name, sort_order) = row?;
                let id = SidebarItemId::Tag(TagId::from_str(&id_s).unwrap());
                if exclude != Some(id) {
                    items.push((sort_order, name.to_lowercase(), 1, id_s, id));
                }
            }
        }
        {
            let mut stmt = self.conn.prepare(
                "SELECT id, name, sort_order FROM tag_groups
                 WHERE COALESCE(parent_tag_id, '') = ?1
                   AND COALESCE(parent_group_id, '') = ?2
                   AND deleted = 0",
            )?;
            let rows = stmt.query_map(params![pt_s, pg_s], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })?;
            for row in rows {
                let (id_s, name, sort_order) = row?;
                let id = SidebarItemId::Group(TagGroupId::from_str(&id_s).unwrap());
                if exclude != Some(id) {
                    items.push((sort_order, name.to_lowercase(), 0, id_s, id));
                }
            }
        }

        items.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.cmp(&b.2))
                .then_with(|| a.3.cmp(&b.3))
        });
        Ok(items.into_iter().map(|(order, _, _, _, id)| (id, order)).collect())
    }

    fn next_container_sort_order(
        &self,
        parent_tag_id: Option<TagId>,
        parent_group_id: Option<TagGroupId>,
    ) -> Result<i64> {
        let items = self.container_items(parent_tag_id, parent_group_id, None)?;
        let max_order = items.into_iter().map(|(_, order)| order).max();
        Ok(max_order.unwrap_or(-1000).saturating_add(1000))
    }

    fn compute_reordered_items(
        siblings: &[(SidebarItemId, i64)],
        moving_id: SidebarItemId,
        moving_old_order: i64,
        force_moving: bool,
        before: Option<SidebarItemId>,
        after: Option<SidebarItemId>,
    ) -> Vec<(SidebarItemId, i64)> {
        let insert_idx = if let Some(bid) = before {
            siblings
                .iter()
                .position(|(id, _)| *id == bid)
                .unwrap_or(siblings.len())
        } else if let Some(aid) = after {
            siblings
                .iter()
                .position(|(id, _)| *id == aid)
                .map(|i| i + 1)
                .unwrap_or(siblings.len())
        } else {
            siblings.len()
        };

        let computed: Option<i64> = if siblings.is_empty() {
            Some(0)
        } else if insert_idx == 0 {
            Some(siblings[0].1.saturating_sub(1000))
        } else if insert_idx == siblings.len() {
            Some(siblings[siblings.len() - 1].1.saturating_add(1000))
        } else {
            let prev = siblings[insert_idx - 1].1;
            let next = siblings[insert_idx].1;
            if next.saturating_sub(prev) >= 2 {
                Some(prev + (next - prev) / 2)
            } else {
                None
            }
        };

        let mut reorders = Vec::new();
        if let Some(new_order) = computed {
            if force_moving || moving_old_order != new_order {
                reorders.push((moving_id, new_order));
            }
        } else {
            let mut full: Vec<(SidebarItemId, i64)> = Vec::with_capacity(siblings.len() + 1);
            full.extend_from_slice(&siblings[..insert_idx]);
            full.push((moving_id, moving_old_order));
            full.extend_from_slice(&siblings[insert_idx..]);
            for (idx, (id, old_order)) in full.into_iter().enumerate() {
                let target_order = (idx as i64) * 1000;
                if id == moving_id || old_order != target_order {
                    reorders.push((id, target_order));
                }
            }
        }
        reorders
    }

    fn apply_reorder_ops(
        tx: &rusqlite::Transaction<'_>,
        reorder_ops: &[(SidebarItemId, i64, Op)],
    ) -> Result<()> {
        for (item_id, order, op) in reorder_ops {
            let hlc_s = op.hlc.to_string();
            match item_id {
                SidebarItemId::Tag(tid) => {
                    tx.execute(
                        "UPDATE tags SET sort_order = ?1, sort_order_hlc = ?2, updated_hlc = ?2 WHERE id = ?3",
                        params![order, hlc_s, tid.to_string()],
                    )?;
                }
                SidebarItemId::Group(gid) => {
                    tx.execute(
                        "UPDATE tag_groups SET sort_order = ?1, sort_order_hlc = ?2, updated_hlc = ?2 WHERE id = ?3",
                        params![order, hlc_s, gid.to_string()],
                    )?;
                }
            }
        }
        Ok(())
    }

    pub fn create_tag_group(&mut self, name: &str) -> Result<TagGroupId> {
        self.create_tag_group_in(None, None, name)
    }

    pub fn create_tag_group_in(
        &mut self,
        parent_tag_id: Option<TagId>,
        parent_group_id: Option<TagGroupId>,
        name: &str,
    ) -> Result<TagGroupId> {
        let name = validate_tag_group_name(name)?;
        if let Some(pid) = parent_tag_id {
            self.get_tag(pid)?;
        }
        if let Some(pgid) = parent_group_id {
            let pg = self.get_tag_group(pgid)?;
            if pg.parent_tag_id != parent_tag_id {
                return Err(TaggyError::CycleDetected);
            }
        }
        self.ensure_no_group_name_collision(parent_tag_id, parent_group_id, &name, None)?;
        let sort_order = self.next_container_sort_order(parent_tag_id, parent_group_id)?;
        let group_id = TagGroupId::new_v7();
        let op = self.make_op(OpKind::CreateTagGroup {
            group_id,
            parent_tag_id,
            parent_group_id,
            name: name.clone(),
            sort_order,
        });
        let hlc_s = op.hlc.to_string();
        self.conn.execute(
            "INSERT INTO tag_groups (id, parent_tag_id, parent_group_id, name, sort_order, deleted, name_hlc, parent_group_hlc, sort_order_hlc, updated_hlc)
             VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6, ?6, ?6, ?6)",
            params![
                group_id.to_string(),
                parent_tag_id.map(|p| p.to_string()),
                parent_group_id.map(|p| p.to_string()),
                name,
                sort_order,
                hlc_s,
            ],
        )?;
        self.persist_ops_and_cursor(&[op])?;
        Ok(group_id)
    }

    pub fn rename_tag_group(&mut self, group_id: TagGroupId, new_name: &str) -> Result<()> {
        let current = self.get_tag_group(group_id)?;
        let name = validate_tag_group_name(new_name)?;
        self.ensure_no_group_name_collision(
            current.parent_tag_id,
            current.parent_group_id,
            &name,
            Some(group_id),
        )?;
        let op = self.make_op(OpKind::RenameTagGroup {
            group_id,
            name: name.clone(),
        });
        let hlc_s = op.hlc.to_string();
        self.conn.execute(
            "UPDATE tag_groups SET name = ?1, name_hlc = ?2, updated_hlc = ?2 WHERE id = ?3",
            params![name, hlc_s, group_id.to_string()],
        )?;
        self.persist_ops_and_cursor(&[op])?;
        Ok(())
    }

    /// Soft-delete a tag group and promote its direct member tags and direct sub-groups
    /// to the enclosing group without deleting any tags or entries.
    pub fn delete_tag_group(&mut self, group_id: TagGroupId) -> Result<()> {
        let current = self.get_tag_group(group_id)?;
        let child_groups: Vec<(TagGroupId, String)> = {
            let mut stmt = self.conn.prepare(
                "SELECT id, name FROM tag_groups WHERE parent_group_id = ?1 AND deleted = 0",
            )?;
            let rows = stmt.query_map(params![group_id.to_string()], |r| {
                Ok((
                    TagGroupId::from_str(&r.get::<_, String>(0)?).unwrap(),
                    r.get::<_, String>(1)?,
                ))
            })?;
            rows.collect::<std::result::Result<Vec<_>, _>>()?
        };
        for (cid, cname) in &child_groups {
            self.ensure_no_group_name_collision(
                current.parent_tag_id,
                current.parent_group_id,
                cname,
                Some(*cid),
            )?;
        }

        let op = self.make_op(OpKind::DeleteTagGroup { group_id });
        let hlc_s = op.hlc.to_string();
        let target_pg_s = current.parent_group_id.map(|g| g.to_string());
        let tx = self.conn.transaction()?;
        tx.execute(
            "UPDATE tag_groups SET parent_group_id = ?1, parent_group_hlc = ?2, updated_hlc = ?2
             WHERE parent_group_id = ?3 AND deleted = 0",
            params![target_pg_s, hlc_s, group_id.to_string()],
        )?;
        tx.execute(
            "UPDATE tags SET group_id = ?1, group_hlc = ?2, updated_hlc = ?2
             WHERE group_id = ?3 AND deleted = 0",
            params![target_pg_s, hlc_s, group_id.to_string()],
        )?;
        tx.execute(
            "UPDATE tag_groups SET deleted = 1, updated_hlc = ?1 WHERE id = ?2",
            params![hlc_s, group_id.to_string()],
        )?;
        tx.commit()?;
        self.persist_ops_and_cursor(&[op])?;
        Ok(())
    }

    pub fn move_tag_group(
        &mut self,
        group_id: TagGroupId,
        new_parent_group_id: Option<TagGroupId>,
    ) -> Result<()> {
        let current = self.get_tag_group(group_id)?;
        if current.parent_group_id == new_parent_group_id {
            return Ok(());
        }
        self.reorder_tag_group_in(group_id, new_parent_group_id, None, None)
    }

    /// Reorder (and optionally nest/unnest) `group_id` within the unified container
    /// `(current.parent_tag_id, new_parent_group_id)`.
    pub fn reorder_tag_group_in(
        &mut self,
        group_id: TagGroupId,
        new_parent_group_id: Option<TagGroupId>,
        before: Option<SidebarItemId>,
        after: Option<SidebarItemId>,
    ) -> Result<()> {
        let current = self.get_tag_group(group_id)?;
        let reparenting = current.parent_group_id != new_parent_group_id;
        if let Some(pgid) = new_parent_group_id {
            let pg = self.get_tag_group(pgid)?;
            if pg.parent_tag_id != current.parent_tag_id
                || self.is_group_ancestor_or_self(group_id, pgid)?
            {
                return Err(TaggyError::CycleDetected);
            }
        }
        if reparenting {
            self.ensure_no_group_name_collision(
                current.parent_tag_id,
                new_parent_group_id,
                &current.name,
                Some(group_id),
            )?;
        }

        let moving = SidebarItemId::Group(group_id);
        let siblings =
            self.container_items(current.parent_tag_id, new_parent_group_id, Some(moving))?;
        let reorders = Self::compute_reordered_items(
            &siblings,
            moving,
            current.sort_order,
            reparenting,
            before,
            after,
        );
        if !reparenting && reorders.is_empty() {
            return Ok(());
        }

        let mut ops = Vec::new();
        let move_op = if reparenting {
            let op = self.make_op(OpKind::MoveTagGroup {
                group_id,
                new_parent_group_id,
            });
            ops.push(op.clone());
            Some(op)
        } else {
            None
        };
        let reorder_ops: Vec<(SidebarItemId, i64, Op)> = reorders
            .into_iter()
            .map(|(item, order)| {
                let kind = match item {
                    SidebarItemId::Tag(tid) => OpKind::ReorderTag {
                        tag_id: tid,
                        sort_order: order,
                    },
                    SidebarItemId::Group(gid) => OpKind::ReorderTagGroup {
                        group_id: gid,
                        sort_order: order,
                    },
                };
                let op = self.make_op(kind);
                ops.push(op.clone());
                (item, order, op)
            })
            .collect();

        let tx = self.conn.transaction()?;
        if let Some(mop) = move_op {
            let hlc_s = mop.hlc.to_string();
            tx.execute(
                "UPDATE tag_groups SET parent_group_id = ?1, parent_group_hlc = ?2, updated_hlc = ?2 WHERE id = ?3",
                params![
                    new_parent_group_id.map(|g| g.to_string()),
                    hlc_s,
                    group_id.to_string()
                ],
            )?;
        }
        Self::apply_reorder_ops(&tx, &reorder_ops)?;
        tx.commit()?;
        self.persist_ops_and_cursor(&ops)?;
        Ok(())
    }

    /// Reorder `group_id` relative to a sibling tag group.
    pub fn reorder_tag_group(
        &mut self,
        group_id: TagGroupId,
        before_group_id: Option<TagGroupId>,
        after_group_id: Option<TagGroupId>,
    ) -> Result<()> {
        let target_pg = if let Some(anchor) = before_group_id.or(after_group_id) {
            self.get_tag_group(anchor)?.parent_group_id
        } else {
            self.get_tag_group(group_id)?.parent_group_id
        };
        self.reorder_tag_group_in(
            group_id,
            target_pg,
            before_group_id.map(SidebarItemId::Group),
            after_group_id.map(SidebarItemId::Group),
        )
    }

    pub fn nudge_tag_group_order(&mut self, group_id: TagGroupId, delta: isize) -> Result<()> {
        if delta == 0 {
            return Ok(());
        }
        let current = self.get_tag_group(group_id)?;
        let siblings =
            self.container_items(current.parent_tag_id, current.parent_group_id, None)?;
        let needle = SidebarItemId::Group(group_id);
        let Some(pos) = siblings.iter().position(|(id, _)| *id == needle) else {
            return Ok(());
        };
        let target = (pos as isize + delta).clamp(0, siblings.len() as isize - 1) as usize;
        if target == pos {
            return Ok(());
        }
        if target < pos {
            self.reorder_tag_group_in(group_id, current.parent_group_id, Some(siblings[target].0), None)
        } else {
            self.reorder_tag_group_in(group_id, current.parent_group_id, None, Some(siblings[target].0))
        }
    }

    // -------------------------------------------------------------------------
    // Tag CRUD & Hierarchy
    // -------------------------------------------------------------------------

    pub fn list_tags(&self) -> Result<Vec<TagRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, parent_id, group_id, name, color, sort_order
             FROM tags
             WHERE deleted = 0
             ORDER BY sort_order ASC, name COLLATE NOCASE ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            let id_s: String = r.get(0)?;
            let parent_s: Option<String> = r.get(1)?;
            let group_s: Option<String> = r.get(2)?;
            Ok(TagRecord {
                id: TagId::from_str(&id_s).unwrap(),
                parent_id: parent_s.map(|s| TagId::from_str(&s).unwrap()),
                group_id: group_s.map(|s| TagGroupId::from_str(&s).unwrap()),
                name: r.get(3)?,
                color: r.get(4)?,
                sort_order: r.get(5)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    pub fn get_tag(&self, tag_id: TagId) -> Result<TagRecord> {
        self.conn
            .query_row(
                "SELECT id, parent_id, group_id, name, color, sort_order
                 FROM tags WHERE id = ?1 AND deleted = 0",
                params![tag_id.to_string()],
                |r| {
                    let id_s: String = r.get(0)?;
                    let parent_s: Option<String> = r.get(1)?;
                    let group_s: Option<String> = r.get(2)?;
                    Ok(TagRecord {
                        id: TagId::from_str(&id_s).unwrap(),
                        parent_id: parent_s.map(|s| TagId::from_str(&s).unwrap()),
                        group_id: group_s.map(|s| TagGroupId::from_str(&s).unwrap()),
                        name: r.get(3)?,
                        color: r.get(4)?,
                        sort_order: r.get(5)?,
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
        self.create_tag_inner(parent_id, None, name, color)
    }

    pub fn create_tag_in_group(
        &mut self,
        group_id: Option<TagGroupId>,
        name: &str,
        color: Option<String>,
    ) -> Result<TagId> {
        let parent_id = match group_id {
            Some(gid) => self.get_tag_group(gid)?.parent_tag_id,
            None => None,
        };
        self.create_tag_inner(parent_id, group_id, name, color)
    }

    fn create_tag_inner(
        &mut self,
        parent_id: Option<TagId>,
        group_id: Option<TagGroupId>,
        name: &str,
        color: Option<String>,
    ) -> Result<TagId> {
        let name = validate_tag_name(name)?;
        if let Some(pid) = parent_id {
            self.get_tag(pid)?;
        }
        if let Some(gid) = group_id {
            let g = self.get_tag_group(gid)?;
            if g.parent_tag_id != parent_id {
                return Err(TaggyError::TagGroupNotFound(gid));
            }
        }
        self.ensure_no_sibling_collision(parent_id, &name, None)?;

        let sort_order = self.next_container_sort_order(parent_id, group_id)?;
        let tag_id = TagId::new_v7();
        let op = self.make_op(OpKind::CreateTag {
            tag_id,
            parent_id,
            group_id,
            name: name.clone(),
            color: color.clone(),
            sort_order,
        });
        let hlc_s = op.hlc.to_string();

        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO tags (id, parent_id, group_id, name, color, sort_order, deleted, name_hlc, parent_hlc, group_hlc, color_hlc, sort_order_hlc, updated_hlc)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7, ?7, ?7, ?7, ?7, ?7)",
            params![
                tag_id.to_string(),
                parent_id.map(|p| p.to_string()),
                group_id.map(|g| g.to_string()),
                name,
                color,
                sort_order,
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

    /// Ensure a tag path relative to `group_id`'s parent tag exists, creating missing segments.
    /// If the first segment doesn't exist yet under `group.parent_tag_id`, assigns it to `group_id`.
    pub fn ensure_tag_path_in_group(&mut self, group_id: TagGroupId, path: &str) -> Result<TagId> {
        let group = self.get_tag_group(group_id)?;
        let segments = split_tag_path(path)?;
        let mut parent: Option<TagId> = group.parent_tag_id;
        for (idx, seg) in segments.into_iter().enumerate() {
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
                None if idx == 0 => self.create_tag_inner(group.parent_tag_id, Some(group_id), &seg, None)?,
                None => self.create_tag(parent, &seg, None)?,
            });
        }
        Ok(parent.unwrap())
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
        if current.parent_id == new_parent_id && current.group_id.is_none() {
            return Ok(());
        }
        self.reorder_tag_in_container(tag_id, new_parent_id, None, None, None)
    }

    /// Assign a tag to a tag group (matching the group's parent tag), or `None` to ungroup
    /// while preserving the tag's current parent tag.
    pub fn set_tag_group(&mut self, tag_id: TagId, group_id: Option<TagGroupId>) -> Result<()> {
        let current = self.get_tag(tag_id)?;
        let target_parent_id = match group_id {
            Some(gid) => self.get_tag_group(gid)?.parent_tag_id,
            None => current.parent_id,
        };
        if current.parent_id == target_parent_id && current.group_id == group_id {
            return Ok(());
        }
        self.reorder_tag_in_container(tag_id, target_parent_id, group_id, None, None)
    }

    /// Reorder (and optionally reparent) `tag_id` relative to a sibling tag under `new_parent_id`.
    pub fn reorder_tag(
        &mut self,
        tag_id: TagId,
        new_parent_id: Option<TagId>,
        before_tag_id: Option<TagId>,
        after_tag_id: Option<TagId>,
    ) -> Result<()> {
        let target_group_id = if let Some(anchor_id) = before_tag_id.or(after_tag_id) {
            let anchor = self.get_tag(anchor_id)?;
            if anchor.parent_id == new_parent_id {
                anchor.group_id
            } else {
                None
            }
        } else {
            let current = self.get_tag(tag_id)?;
            if current.parent_id == new_parent_id {
                current.group_id
            } else {
                None
            }
        };
        self.reorder_tag_in_container(
            tag_id,
            new_parent_id,
            target_group_id,
            before_tag_id.map(SidebarItemId::Tag),
            after_tag_id.map(SidebarItemId::Tag),
        )
    }

    /// Reorder (and optionally reparent or move between groups) `tag_id` relative to a sibling tag.
    pub fn reorder_tag_in_group(
        &mut self,
        tag_id: TagId,
        new_parent_id: Option<TagId>,
        new_group_id: Option<TagGroupId>,
        before_tag_id: Option<TagId>,
        after_tag_id: Option<TagId>,
    ) -> Result<()> {
        self.reorder_tag_in_container(
            tag_id,
            new_parent_id,
            new_group_id,
            before_tag_id.map(SidebarItemId::Tag),
            after_tag_id.map(SidebarItemId::Tag),
        )
    }

    /// Reorder (and optionally reparent or regroup) `tag_id` within the unified container
    /// `(new_parent_id, new_group_id)` relative to any sibling tag or group.
    pub fn reorder_tag_in_container(
        &mut self,
        tag_id: TagId,
        new_parent_id: Option<TagId>,
        new_group_id: Option<TagGroupId>,
        before: Option<SidebarItemId>,
        after: Option<SidebarItemId>,
    ) -> Result<()> {
        let current = self.get_tag(tag_id)?;
        if let Some(gid) = new_group_id {
            let g = self.get_tag_group(gid)?;
            if g.parent_tag_id != new_parent_id {
                return Err(TaggyError::TagGroupNotFound(gid));
            }
        }
        let reparenting = current.parent_id != new_parent_id;
        let regrouping = current.group_id != new_group_id;
        if reparenting {
            if let Some(pid) = new_parent_id {
                self.get_tag(pid)?;
                if is_ancestor_or_self(&self.conn, tag_id, pid)? {
                    return Err(TaggyError::CycleDetected);
                }
            }
            self.ensure_no_sibling_collision(new_parent_id, &current.name, Some(tag_id))?;
        }

        let moving = SidebarItemId::Tag(tag_id);
        let siblings = self.container_items(new_parent_id, new_group_id, Some(moving))?;
        let reorders = Self::compute_reordered_items(
            &siblings,
            moving,
            current.sort_order,
            reparenting || regrouping,
            before,
            after,
        );
        if !reparenting && !regrouping && reorders.is_empty() {
            return Ok(());
        }

        let mut ops: Vec<Op> = Vec::new();
        let move_op = if reparenting {
            let op = self.make_op(OpKind::MoveTag {
                tag_id,
                new_parent_id,
            });
            ops.push(op.clone());
            Some(op)
        } else {
            None
        };
        let group_op = if regrouping {
            let op = self.make_op(OpKind::SetTagGroup {
                tag_id,
                group_id: new_group_id,
            });
            ops.push(op.clone());
            Some(op)
        } else {
            None
        };
        let reorder_ops: Vec<(SidebarItemId, i64, Op)> = reorders
            .into_iter()
            .map(|(item, order)| {
                let kind = match item {
                    SidebarItemId::Tag(tid) => OpKind::ReorderTag {
                        tag_id: tid,
                        sort_order: order,
                    },
                    SidebarItemId::Group(gid) => OpKind::ReorderTagGroup {
                        group_id: gid,
                        sort_order: order,
                    },
                };
                let op = self.make_op(kind);
                ops.push(op.clone());
                (item, order, op)
            })
            .collect();

        let tx = self.conn.transaction()?;
        if let Some(mop) = move_op {
            let hlc_s = mop.hlc.to_string();
            tx.execute(
                "UPDATE tags SET parent_id = ?1, parent_hlc = ?2, updated_hlc = ?2 WHERE id = ?3",
                params![
                    new_parent_id.map(|p| p.to_string()),
                    hlc_s,
                    tag_id.to_string()
                ],
            )?;
        }
        if let Some(gop) = group_op {
            let hlc_s = gop.hlc.to_string();
            tx.execute(
                "UPDATE tags SET group_id = ?1, group_hlc = ?2, updated_hlc = ?2 WHERE id = ?3",
                params![
                    new_group_id.map(|g| g.to_string()),
                    hlc_s,
                    tag_id.to_string()
                ],
            )?;
        }
        Self::apply_reorder_ops(&tx, &reorder_ops)?;
        if reparenting {
            rebuild_tag_closure(&tx)?;
            canonicalize_all_entry_tags(&tx)?;
        }
        tx.commit()?;
        self.persist_ops_and_cursor(&ops)?;
        Ok(())
    }

    /// Move `tag_id` up (`delta < 0`) or down (`delta > 0`) among siblings in its container
    /// (including interleaving across sibling tag groups).
    pub fn nudge_tag_order(&mut self, tag_id: TagId, delta: isize) -> Result<()> {
        if delta == 0 {
            return Ok(());
        }
        let current = self.get_tag(tag_id)?;
        let siblings = self.container_items(current.parent_id, current.group_id, None)?;
        let needle = SidebarItemId::Tag(tag_id);
        let Some(pos) = siblings.iter().position(|(id, _)| *id == needle) else {
            return Ok(());
        };
        let target = (pos as isize + delta).clamp(0, siblings.len() as isize - 1) as usize;
        if target == pos {
            return Ok(());
        }
        if target < pos {
            self.reorder_tag_in_container(
                tag_id,
                current.parent_id,
                current.group_id,
                Some(siblings[target].0),
                None,
            )
        } else {
            self.reorder_tag_in_container(
                tag_id,
                current.parent_id,
                current.group_id,
                None,
                Some(siblings[target].0),
            )
        }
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

                tx.execute(
                    "UPDATE tag_groups SET deleted = 1, updated_hlc = ?1 WHERE parent_tag_id = ?2 AND deleted = 0",
                    params![hlc_s, tag_id.to_string()],
                )?;
                for (cid, cname) in children {
                    let cid_t = TagId::from_str(&cid).unwrap();
                    if Self::has_sibling_collision_tx(&tx, current.parent_id, &cname, Some(cid_t))? {
                        return Err(TaggyError::DuplicateTagName(cname));
                    }
                    tx.execute(
                        "UPDATE tags SET parent_id = ?1, parent_hlc = ?2, group_id = ?3, group_hlc = ?2, updated_hlc = ?2 WHERE id = ?4",
                        params![
                            current.parent_id.map(|p| p.to_string()),
                            hlc_s,
                            current.group_id.map(|g| g.to_string()),
                            cid,
                        ],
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
                        "UPDATE tag_groups SET deleted = 1, updated_hlc = ?1 WHERE parent_tag_id = ?2 AND deleted = 0",
                        params![hlc_s, id],
                    )?;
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
            mut size,
            mut mtime_ms,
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

        const SYNC_FULL_HASH_MAX_BYTES: u64 = 1024 * 1024;
        let entry_kind = EntryKind::parse(&kind);
        let mut os_file_id: Option<OsFileId> = None;
        let mut ops = Vec::new();
        if managed == 0 {
            let abs = join_rel_path(&self.root, &rel_path);
            if let Ok(meta) = std::fs::symlink_metadata(&abs)
                && !meta.file_type().is_symlink()
            {
                if entry_kind == EntryKind::File && size.is_none() {
                    size = Some(meta.len() as i64);
                }
                if mtime_ms.is_none() {
                    mtime_ms = meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|d| d.as_millis() as i64);
                }
                os_file_id = OsFileId::from_path(&abs).ok();
                match entry_kind {
                    EntryKind::File => {
                        let actual_size = size.map(|v| v as u64).unwrap_or_else(|| meta.len());
                        if quick_hash.is_none() {
                            quick_hash = compute_quick_hash(&abs).ok();
                        }
                        if content_hash.is_none()
                            && actual_size <= self.config.eager_hash_max_bytes
                            && actual_size <= SYNC_FULL_HASH_MAX_BYTES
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
                     size = COALESCE(?1, size),
                     mtime_ms = COALESCE(?2, mtime_ms),
                     quick_hash = COALESCE(?3, quick_hash),
                     content_hash = COALESCE(?4, content_hash),
                     dir_sig = COALESCE(?5, dir_sig),
                     updated_hlc = ?6
                 WHERE id = ?7",
                params![
                    size,
                    mtime_ms,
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
        let mut ops = vec![self.make_op(OpKind::UntagEntry { entry_id, tag_id })];
        let es = entry_id.to_string();
        let tx = self.conn.transaction()?;
        tx.execute(
            "DELETE FROM entry_tags WHERE entry_id = ?1 AND tag_id = ?2",
            params![es, tag_id.to_string()],
        )?;
        let remaining: i64 = tx.query_row(
            "SELECT COUNT(*) FROM entry_tags et
             JOIN tags t ON t.id = et.tag_id AND t.deleted = 0
             WHERE et.entry_id = ?1",
            params![es],
            |r| r.get(0),
        )?;
        if remaining == 0 {
            delete_fts_entry(&tx, &es)?;
            tx.execute("DELETE FROM local_file_ids WHERE entry_id = ?1", params![es])?;
            tx.execute("DELETE FROM entries WHERE id = ?1", params![es])?;
        }
        tx.commit()?;
        if remaining == 0 {
            ops.push(self.make_op(OpKind::DeleteEntry { entry_id }));
        }
        self.persist_ops_and_cursor(&ops)?;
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

    /// Load explicit tags only for the given entry IDs (chunked IN clauses to stay under
    /// SQLite's parameter limit and avoid full-table scans on `entry_tags`).
    pub(crate) fn tags_for_entry_ids(
        &self,
        ids: &[EntryId],
    ) -> Result<HashMap<EntryId, Vec<TagId>>> {
        let mut by_id: HashMap<EntryId, Vec<TagId>> = HashMap::new();
        if ids.is_empty() {
            return Ok(by_id);
        }
        const CHUNK: usize = 500;
        for chunk in ids.chunks(CHUNK) {
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!(
                "SELECT et.entry_id, et.tag_id
                 FROM entry_tags et
                 JOIN tags t ON t.id = et.tag_id AND t.deleted = 0
                 WHERE et.entry_id IN ({placeholders})
                 ORDER BY t.name COLLATE NOCASE ASC"
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let params_iter = chunk.iter().map(|id| id.to_string());
            let rows = stmt.query_map(rusqlite::params_from_iter(params_iter), |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (es, ts) = row?;
                if let (Ok(eid), Ok(tid)) = (EntryId::from_str(&es), TagId::from_str(&ts)) {
                    by_id.entry(eid).or_default().push(tid);
                }
            }
        }
        Ok(by_id)
    }

    /// Map each active tag ID to the set of its ancestor tag IDs (including self).
    pub fn tag_closure_ancestors(&self) -> Result<HashMap<TagId, HashSet<TagId>>> {
        let mut map: HashMap<TagId, HashSet<TagId>> = HashMap::new();
        let mut stmt = self.conn.prepare(
            "SELECT tc.descendant_id, tc.ancestor_id
             FROM tag_closure tc
             JOIN tags td ON td.id = tc.descendant_id AND td.deleted = 0
             JOIN tags ta ON ta.id = tc.ancestor_id AND ta.deleted = 0",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (ds, as_) = row?;
            if let (Ok(did), Ok(aid)) = (TagId::from_str(&ds), TagId::from_str(&as_)) {
                map.entry(did).or_default().insert(aid);
            }
        }
        Ok(map)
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

    // -------------------------------------------------------------------------
    // Lazy Directory Browsing & Path-Based Operations
    // -------------------------------------------------------------------------

    /// Single-level `read_dir` on `dir_rel` (or workspace root when `None`),
    /// merged with tags for any managed entries directly inside that directory.
    /// Does NOT touch SQLite for unmanaged files.
    pub fn read_dir_merged(
        &self,
        dir_rel: Option<&str>,
        sort: SortOrder,
    ) -> Result<Vec<BrowseItem>> {
        let norm_dir = match dir_rel.filter(|d| !d.trim().is_empty()) {
            Some(d) => Some(normalize_rel_str(d)?),
            None => None,
        };
        let abs_dir = match &norm_dir {
            Some(d) => join_rel_path(&self.root, d),
            None => self.root.clone(),
        };

        // Load only managed entries whose parent directory equals `norm_dir`.
        let mut managed_here: HashMap<String, EntryRecord> = HashMap::new();
        {
            let mut stmt = match &norm_dir {
                None => self.conn.prepare(
                    "SELECT id, kind, rel_path, managed, size, mtime_ms, status
                     FROM entries
                     WHERE managed = 1 AND instr(rel_path, '/') = 0",
                )?,
                Some(_) => self.conn.prepare(
                    "SELECT id, kind, rel_path, managed, size, mtime_ms, status
                     FROM entries
                     WHERE managed = 1
                       AND rel_path >= ?1
                       AND rel_path < ?2
                       AND instr(substr(rel_path, length(?1) + 1), '/') = 0",
                )?,
            };
            let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<EntryRecord> {
                Ok(EntryRecord {
                    id: EntryId::from_str(&r.get::<_, String>(0)?).unwrap(),
                    kind: EntryKind::parse(&r.get::<_, String>(1)?),
                    rel_path: r.get(2)?,
                    managed: r.get::<_, i64>(3)? != 0,
                    size: r.get::<_, Option<i64>>(4)?.map(|v| v.max(0) as u64),
                    mtime_ms: r.get(5)?,
                    status: EntryStatus::parse(&r.get::<_, String>(6)?),
                    explicit_tags: Vec::new(),
                })
            };
            let rows: Vec<EntryRecord> = match &norm_dir {
                None => stmt
                    .query_map([], map_row)?
                    .collect::<std::result::Result<Vec<_>, _>>()?,
                Some(d) => {
                    let (lo, hi) = path_prefix_bounds(d);
                    stmt.query_map(params![lo, hi], map_row)?
                        .collect::<std::result::Result<Vec<_>, _>>()?
                }
            };
            for rec in rows {
                managed_here.insert(rec.rel_path.clone(), rec);
            }
        }

        if !managed_here.is_empty() {
            let ids: Vec<EntryId> = managed_here.values().map(|r| r.id).collect();
            let mut by_id = self.tags_for_entry_ids(&ids)?;
            for rec in managed_here.values_mut() {
                if let Some(tags) = by_id.remove(&rec.id) {
                    rec.explicit_tags = tags;
                }
            }
        }

        let mut items = Vec::new();
        if abs_dir.is_dir() {
            for entry in std::fs::read_dir(&abs_dir)? {
                let Ok(entry) = entry else { continue };
                let path = entry.path();
                let name = entry.file_name().to_string_lossy().into_owned();
                if name == TAGGY_DIR || self.config.should_ignore_name(&name) {
                    continue;
                }
                let Ok(ft) = entry.file_type() else {
                    continue;
                };
                if ft.is_symlink() {
                    continue;
                }
                let kind = if ft.is_dir() {
                    if is_nested_workspace_dir(&self.root, &path) {
                        continue;
                    }
                    EntryKind::Dir
                } else if ft.is_file() {
                    EntryKind::File
                } else {
                    continue;
                };
                let Ok(meta) = std::fs::symlink_metadata(&path) else {
                    continue;
                };
                let Ok(rel_path) = normalize_rel_path(&self.root, &path) else {
                    continue;
                };
                let size = if kind == EntryKind::File {
                    Some(meta.len())
                } else {
                    None
                };
                let mtime_ms = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as i64);

                if let Some(rec) = managed_here.remove(&rel_path) {
                    items.push(BrowseItem {
                        entry_id: Some(rec.id),
                        kind,
                        rel_path,
                        size,
                        mtime_ms,
                        status: EntryStatus::Present,
                        explicit_tags: rec.explicit_tags,
                    });
                } else {
                    items.push(BrowseItem {
                        entry_id: None,
                        kind,
                        rel_path,
                        size,
                        mtime_ms,
                        status: EntryStatus::Present,
                        explicit_tags: Vec::new(),
                    });
                }
            }
        }

        // Append any missing managed entries that belong to this directory.
        for rec in managed_here.into_values() {
            if rec.status == EntryStatus::Missing {
                items.push(BrowseItem::from(rec));
            }
        }

        sort_browse_items(&mut items, sort);
        Ok(items)
    }

    /// Return sorted immediate child subdirectory relative paths (single-level `read_dir`).
    pub fn list_child_dirs(&self, parent_rel: Option<&str>) -> Result<Vec<String>> {
        let norm_parent = match parent_rel.filter(|d| !d.trim().is_empty()) {
            Some(d) => Some(normalize_rel_str(d)?),
            None => None,
        };
        let abs = match &norm_parent {
            Some(d) => join_rel_path(&self.root, d),
            None => self.root.clone(),
        };
        let mut out = Vec::new();
        if !abs.is_dir() {
            return Ok(out);
        }
        for entry in std::fs::read_dir(&abs)? {
            let Ok(entry) = entry else { continue };
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == TAGGY_DIR || self.config.should_ignore_name(&name) {
                continue;
            }
            let Ok(ft) = entry.file_type() else { continue };
            if !ft.is_dir() || is_nested_workspace_dir(&self.root, &path) {
                continue;
            }
            if let Ok(rel) = normalize_rel_path(&self.root, &path) {
                out.push(rel);
            }
        }
        out.sort_by_key(|a| a.to_lowercase());
        Ok(out)
    }

    /// Tag a path on disk directly, promoting it into SQLite/oplog only when tagged.
    pub fn tag_path(&mut self, rel_path: &str, kind: EntryKind, tag_id: TagId) -> Result<EntryId> {
        let norm = normalize_rel_str(rel_path)?;
        let abs = join_rel_path(&self.root, &norm);
        let (size, mtime_ms) = if let Ok(meta) = std::fs::symlink_metadata(&abs) {
            if meta.file_type().is_symlink() {
                return Err(TaggyError::InvalidPath(format!(
                    "symlinks are not supported: {norm}"
                )));
            }
            let sz = if kind == EntryKind::File {
                Some(meta.len())
            } else {
                None
            };
            let mt = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64);
            (sz, mt)
        } else {
            (None, None)
        };
        let id = self.ensure_entry_for_path(&norm, kind, size, mtime_ms)?;
        self.tag_entry(id, tag_id)?;
        Ok(id)
    }

    /// Rename a file or directory on disk, updating any managed entry/descendants in SQLite.
    pub fn rename_path(&mut self, rel_path: &str, new_name: &str) -> Result<String> {
        let old_rel = normalize_rel_str(rel_path)?;
        let seg = new_name.trim();
        if seg.is_empty() || seg.contains('/') || seg.contains('\\') || seg == "." || seg == ".." {
            return Err(TaggyError::InvalidPath(format!("invalid name: {new_name}")));
        }
        let new_rel = match crate::path::rel_parent(&old_rel) {
            Some(parent) => normalize_rel_str(&format!("{parent}/{seg}"))?,
            None => normalize_rel_str(seg)?,
        };
        self.move_path_internal(&old_rel, &new_rel)?;
        Ok(new_rel)
    }

    /// Move a file or directory on disk into `dest_dir_rel`, updating managed entries if any.
    pub fn move_path(&mut self, rel_path: &str, dest_dir_rel: Option<&str>) -> Result<String> {
        let old_rel = normalize_rel_str(rel_path)?;
        let name = crate::path::rel_name(&old_rel);
        let new_rel = match dest_dir_rel.filter(|p| !p.trim().is_empty()) {
            Some(dest) => normalize_rel_str(&format!("{dest}/{name}"))?,
            None => normalize_rel_str(name)?,
        };
        self.move_path_internal(&old_rel, &new_rel)?;
        Ok(new_rel)
    }

    fn move_path_internal(&mut self, old_rel: &str, new_rel: &str) -> Result<()> {
        if old_rel == new_rel {
            return Ok(());
        }
        let old_abs = join_rel_path(&self.root, old_rel);
        let new_abs = join_rel_path(&self.root, new_rel);
        let is_case_only_rename = old_rel.eq_ignore_ascii_case(new_rel);
        if !is_case_only_rename && std::fs::symlink_metadata(&new_abs).is_ok() {
            return Err(TaggyError::InvalidPath(format!("target exists: {new_rel}")));
        }
        if let Some(parent) = new_abs.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::rename(&old_abs, &new_abs)?;

        let (lo, hi) = path_prefix_bounds(old_rel);
        let to_update: Vec<(EntryId, String, bool)> = {
            let mut stmt = self.conn.prepare(
                "SELECT id, rel_path, managed FROM entries
                 WHERE status = 'present' AND (rel_path = ?1 OR (rel_path >= ?2 AND rel_path < ?3))",
            )?;
            let rows = stmt.query_map(params![old_rel, lo, hi], |r| {
                Ok((
                    EntryId::from_str(&r.get::<_, String>(0)?).unwrap(),
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)? != 0,
                ))
            })?;
            rows.collect::<std::result::Result<Vec<_>, _>>()?
        };
        if to_update.is_empty() {
            return Ok(());
        }

        let mut ops = Vec::new();
        let tx = self.conn.transaction()?;
        for (eid, cur_rel, managed) in to_update {
            let updated_rel = if cur_rel == old_rel {
                new_rel.to_string()
            } else if let Some(suffix) = cur_rel.strip_prefix(&lo) {
                format!("{new_rel}/{suffix}")
            } else {
                continue;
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

    /// Return deduplicated parent directories of all present managed entries.
    pub fn managed_parent_dirs(&self) -> Result<Vec<PathBuf>> {
        let mut dirs: HashSet<PathBuf> = HashSet::new();
        let mut stmt = self
            .conn
            .prepare("SELECT rel_path FROM entries WHERE managed = 1 AND status = 'present'")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        for row in rows {
            let rel = row?;
            let parent_abs = match crate::path::rel_parent(&rel) {
                Some(p) => join_rel_path(&self.root, p),
                None => self.root.clone(),
            };
            if parent_abs.is_dir() {
                dirs.insert(parent_abs);
            }
        }
        Ok(dirs.into_iter().collect())
    }

    /// Return deduplicated parent AND ancestor directories (up to workspace root) for all
    /// present managed entries, sorted shallow-first so external ancestor renames are caught.
    pub fn managed_watch_dirs(&self) -> Result<Vec<PathBuf>> {
        let mut dirs: HashSet<PathBuf> = HashSet::new();
        let mut stmt = self
            .conn
            .prepare("SELECT rel_path FROM entries WHERE managed = 1 AND status = 'present'")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        for row in rows {
            let rel = row?;
            let mut cur = crate::path::rel_parent(&rel);
            while let Some(p) = cur {
                let abs = join_rel_path(&self.root, p);
                if abs.is_dir() && !dirs.insert(abs) {
                    break;
                }
                cur = crate::path::rel_parent(p);
            }
        }
        let mut out: Vec<PathBuf> = dirs.into_iter().collect();
        out.sort_by_key(|p| (p.components().count(), p.as_os_str().len()));
        Ok(out)
    }

    /// Lookup map of `rel_path -> (EntryId, explicit_tags)` for all managed present entries.
    pub fn explicit_tags_by_path(&self) -> Result<HashMap<String, (EntryId, Vec<TagId>)>> {
        let mut map: HashMap<String, (EntryId, Vec<TagId>)> = HashMap::new();
        let mut by_id: HashMap<EntryId, String> = HashMap::new();
        {
            let mut stmt = self.conn.prepare(
                "SELECT id, rel_path FROM entries WHERE managed = 1 AND status = 'present'",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    EntryId::from_str(&r.get::<_, String>(0)?).unwrap(),
                    r.get::<_, String>(1)?,
                ))
            })?;
            for row in rows {
                let (id, rel) = row?;
                by_id.insert(id, rel.clone());
                map.insert(rel, (id, Vec::new()));
            }
        }
        if !by_id.is_empty() {
            let mut stmt = self.conn.prepare(
                "SELECT et.entry_id, et.tag_id
                 FROM entry_tags et
                 JOIN tags t ON t.id = et.tag_id AND t.deleted = 0
                 ORDER BY t.name COLLATE NOCASE ASC",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (es, ts) = row?;
                if let (Ok(eid), Ok(tid)) = (EntryId::from_str(&es), TagId::from_str(&ts))
                    && let Some(rel) = by_id.get(&eid)
                    && let Some((_, tags)) = map.get_mut(rel)
                {
                    tags.push(tid);
                }
            }
        }
        Ok(map)
    }

    /// Load cached local image dimensions (`rel_path -> (size, mtime_ms, dims)`).
    pub fn load_media_dims_cache(&self) -> Result<MediaDimsCache> {
        let mut map = HashMap::new();
        let mut stmt = self
            .conn
            .prepare("SELECT rel_path, size, mtime_ms, width, height FROM local_media_meta")?;
        let rows = stmt.query_map([], |r| {
            let rel: String = r.get(0)?;
            let sz: i64 = r.get(1)?;
            let mt: i64 = r.get(2)?;
            let w: Option<i64> = r.get(3)?;
            let h: Option<i64> = r.get(4)?;
            let dims = match (w, h) {
                (Some(w), Some(h)) if w > 0 && h > 0 => Some((w as u32, h as u32)),
                _ => None,
            };
            Ok((rel, (sz.max(0) as u64, mt, dims)))
        })?;
        for row in rows {
            let (rel, val) = row?;
            map.insert(rel, val);
        }
        Ok(map)
    }

    /// Batch upsert probed image dimensions into the local-only cache table.
    pub fn upsert_media_dims(&mut self, rows: &[MediaDimsRow]) -> Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        let tx = self.conn.transaction()?;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO local_media_meta (rel_path, size, mtime_ms, width, height)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(rel_path) DO UPDATE SET
                     size = excluded.size,
                     mtime_ms = excluded.mtime_ms,
                     width = excluded.width,
                     height = excluded.height",
            )?;
            for (rel, sz, mt, dims) in rows {
                let (w, h) = match dims {
                    Some((w, h)) => (Some(*w as i64), Some(*h as i64)),
                    None => (None, None),
                };
                stmt.execute(params![rel, *sz as i64, *mt, w, h])?;
            }
        }
        tx.commit()?;
        Ok(())
    }
}

pub type MediaDimsCache = HashMap<String, (u64, i64, Option<(u32, u32)>)>;
pub type MediaDimsRow = (String, u64, i64, Option<(u32, u32)>);

pub(crate) fn path_prefix_bounds(dir: &str) -> (String, String) {
    (format!("{dir}/"), format!("{dir}0"))
}

pub fn sort_browse_items(items: &mut [BrowseItem], sort: SortOrder) {
    match sort {
        SortOrder::NameAsc => items.sort_by(|a, b| {
            (a.kind == EntryKind::File, a.rel_path.to_lowercase())
                .cmp(&(b.kind == EntryKind::File, b.rel_path.to_lowercase()))
        }),
        SortOrder::NameDesc => items.sort_by(|a, b| {
            (
                a.kind == EntryKind::File,
                std::cmp::Reverse(a.rel_path.to_lowercase()),
            )
                .cmp(&(
                    b.kind == EntryKind::File,
                    std::cmp::Reverse(b.rel_path.to_lowercase()),
                ))
        }),
        SortOrder::SizeDesc => items.sort_by(|a, b| {
            (
                std::cmp::Reverse(a.size.unwrap_or(0)),
                a.rel_path.to_lowercase(),
            )
                .cmp(&(
                    std::cmp::Reverse(b.size.unwrap_or(0)),
                    b.rel_path.to_lowercase(),
                ))
        }),
        SortOrder::ModifiedDesc => items.sort_by(|a, b| {
            (
                std::cmp::Reverse(a.mtime_ms.unwrap_or(0)),
                a.rel_path.to_lowercase(),
            )
                .cmp(&(
                    std::cmp::Reverse(b.mtime_ms.unwrap_or(0)),
                    b.rel_path.to_lowercase(),
                ))
        }),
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

    #[test]
    fn lazy_browse_and_tag_path_keep_unmanaged_out_of_sqlite() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("plain.wav"), b"plain").unwrap();
        std::fs::create_dir_all(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("sub/child.wav"), b"child").unwrap();

        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        let root_items = ws.read_dir_merged(None, SortOrder::NameAsc).unwrap();
        assert_eq!(root_items.len(), 2);
        let db_count: i64 = ws
            .conn()
            .query_row("SELECT COUNT(*) FROM entries", [], |r| r.get(0))
            .unwrap();
        assert_eq!(db_count, 0);

        let tag = ws.ensure_tag_path("drums/kick").unwrap();
        let id = ws.tag_path("plain.wav", EntryKind::File, tag).unwrap();
        let db_count: i64 = ws
            .conn()
            .query_row("SELECT COUNT(*) FROM entries", [], |r| r.get(0))
            .unwrap();
        assert_eq!(db_count, 1);

        let root_items = ws.read_dir_merged(None, SortOrder::NameAsc).unwrap();
        let plain = root_items.iter().find(|i| i.rel_path == "plain.wav").unwrap();
        assert_eq!(plain.entry_id, Some(id));
        assert_eq!(plain.explicit_tags, vec![tag]);

        // rename_path updates managed entry and also works for unmanaged files
        ws.rename_path("plain.wav", "kick_01.wav").unwrap();
        assert_eq!(ws.entry_explicit_tags(id).unwrap(), vec![tag]);
        ws.rename_path("sub/child.wav", "child_2.wav").unwrap();
        assert!(dir.path().join("sub/child_2.wav").is_file());
    }

    #[test]
    fn wildcard_dirs_do_not_cross_match_and_overwrite_rejected() {
        let dir = tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("my_dir")).unwrap();
        std::fs::create_dir_all(dir.path().join("myXdir")).unwrap();
        std::fs::create_dir_all(dir.path().join("100%")).unwrap();
        std::fs::write(dir.path().join("my_dir/a.wav"), b"a").unwrap();
        std::fs::write(dir.path().join("myXdir/b.wav"), b"b").unwrap();
        std::fs::write(dir.path().join("100%/c.wav"), b"c").unwrap();
        std::fs::write(dir.path().join("existing.wav"), b"keep").unwrap();

        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        let t = ws.ensure_tag_path("sfx").unwrap();
        let ea = ws.tag_path("my_dir/a.wav", EntryKind::File, t).unwrap();
        let eb = ws.tag_path("myXdir/b.wav", EntryKind::File, t).unwrap();
        let ec = ws.tag_path("100%/c.wav", EntryKind::File, t).unwrap();

        // read_dir_merged must return only direct children of my_dir / 100%
        let items_my = ws.read_dir_merged(Some("my_dir"), SortOrder::NameAsc).unwrap();
        assert_eq!(items_my.len(), 1);
        assert_eq!(items_my[0].rel_path, "my_dir/a.wav");
        assert_eq!(items_my[0].entry_id, Some(ea));

        let items_pct = ws.read_dir_merged(Some("100%"), SortOrder::NameAsc).unwrap();
        assert_eq!(items_pct.len(), 1);
        assert_eq!(items_pct[0].rel_path, "100%/c.wav");
        assert_eq!(items_pct[0].entry_id, Some(ec));

        // Renaming my_dir must NOT touch myXdir/b.wav or panic
        ws.rename_path("my_dir", "my_renamed").unwrap();
        let b_rel: String = ws
            .conn()
            .query_row(
                "SELECT rel_path FROM entries WHERE id = ?1",
                params![eb.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(b_rel, "myXdir/b.wav");
        let a_rel: String = ws
            .conn()
            .query_row(
                "SELECT rel_path FROM entries WHERE id = ?1",
                params![ea.to_string()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(a_rel, "my_renamed/a.wav");

        // Renaming onto an existing file must fail without overwriting
        let err = ws.rename_path("my_renamed/a.wav", "../existing.wav");
        assert!(err.is_err());
        assert!(ws.move_path("my_renamed/a.wav", None).is_ok());
        assert!(ws.rename_path("a.wav", "existing.wav").is_err());
        assert_eq!(
            std::fs::read(dir.path().join("existing.wav")).unwrap(),
            b"keep"
        );
    }

    #[test]
    fn untag_last_tag_removes_managed_entry_and_snapshot_preserves_missing() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("a.wav"), b"audio").unwrap();
        std::fs::write(dir.path().join("gone.wav"), b"bye").unwrap();

        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.path().join("a.wav"), dir.path().join("link.wav")).unwrap();

        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        #[cfg(unix)]
        {
            let items = ws.read_dir_merged(None, SortOrder::NameAsc).unwrap();
            assert!(!items.iter().any(|i| i.rel_path == "link.wav"));
            let t_tmp = ws.ensure_tag_path("tmp").unwrap();
            assert!(ws.tag_path("link.wav", EntryKind::File, t_tmp).is_err());
        }

        let tag = ws.ensure_tag_path("drums").unwrap();
        let ea = ws.tag_path("a.wav", EntryKind::File, tag).unwrap();
        ws.untag_entry(ea, tag).unwrap();
        let count: i64 = ws
            .conn()
            .query_row("SELECT COUNT(*) FROM entries", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 0);

        // Missing entry must survive compact_snapshot -> delete DB -> reopen
        let eg = ws.tag_path("gone.wav", EntryKind::File, tag).unwrap();
        std::fs::remove_file(dir.path().join("gone.wav")).unwrap();
        ws.reconcile().unwrap();
        assert_eq!(ws.missing_count().unwrap(), 1);
        ws.compact_snapshot().unwrap();
        drop(ws);

        let db_path = crate::workspace_fs::index_db_path(dir.path());
        std::fs::remove_file(&db_path).unwrap();
        let ws2 = Workspace::open(dir.path()).unwrap();
        assert_eq!(ws2.missing_count().unwrap(), 1);
        assert_eq!(ws2.entry_explicit_tags(eg).unwrap(), vec![tag]);
    }

    #[test]
    fn reorder_and_nudge_tags_persist_across_snapshot_rebuild() {
        let dir = tempdir().unwrap();
        let mut ws = Workspace::init_and_open(dir.path()).unwrap();
        let a = ws.create_tag(None, "alpha", None).unwrap();
        let b = ws.create_tag(None, "beta", None).unwrap();
        let c = ws.create_tag(None, "gamma", None).unwrap();
        let names = |w: &Workspace| -> Vec<String> {
            w.list_tags()
                .unwrap()
                .into_iter()
                .filter(|t| t.parent_id.is_none())
                .map(|t| t.name)
                .collect()
        };
        assert_eq!(names(&ws), vec!["alpha", "beta", "gamma"]);

        // Move gamma before alpha
        ws.reorder_tag(c, None, Some(a), None).unwrap();
        assert_eq!(names(&ws), vec!["gamma", "alpha", "beta"]);

        // Force legacy equal sort_order=0 and ensure rebalance works
        ws.conn.execute("UPDATE tags SET sort_order = 0", []).unwrap();
        ws.reorder_tag(b, None, None, Some(c)).unwrap();
        assert_eq!(names(&ws), vec!["alpha", "gamma", "beta"]);

        // Nudge beta up once
        ws.nudge_tag_order(b, -1).unwrap();
        assert_eq!(names(&ws), vec!["alpha", "beta", "gamma"]);

        // Cross-parent reorder + cycle rejection
        let c_child = ws.create_tag(Some(c), "sub", None).unwrap();
        assert!(matches!(
            ws.reorder_tag(c, Some(c_child), None, None),
            Err(TaggyError::CycleDetected)
        ));
        ws.reorder_tag(a, Some(c), Some(c_child), None).unwrap();
        assert_eq!(ws.tag_full_path(a).unwrap(), "gamma/alpha");
        let c_kids: Vec<String> = ws
            .list_tags()
            .unwrap()
            .into_iter()
            .filter(|t| t.parent_id == Some(c))
            .map(|t| t.name)
            .collect();
        assert_eq!(c_kids, vec!["alpha", "sub"]);

        // Compact snapshot, wipe DB, reopen -> order preserved
        ws.compact_snapshot().unwrap();
        drop(ws);
        let db_path = crate::workspace_fs::index_db_path(dir.path());
        std::fs::remove_file(&db_path).unwrap();
        let ws2 = Workspace::open(dir.path()).unwrap();
        assert_eq!(names(&ws2), vec!["beta", "gamma"]);
        let c_kids2: Vec<String> = ws2
            .list_tags()
            .unwrap()
            .into_iter()
            .filter(|t| t.parent_id == Some(c))
            .map(|t| t.name)
            .collect();
        assert_eq!(c_kids2, vec!["alpha", "sub"]);
    }

    #[test]
    fn tag_groups_crud_ordering_snapshot_and_delete_preserves_tags() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("track.wav"), b"audio").unwrap();
        let mut ws = Workspace::init_and_open(dir.path()).unwrap();

        // Validation and duplicate rejection
        assert!(matches!(
            ws.create_tag_group("   "),
            Err(TaggyError::InvalidTagGroupName(_))
        ));
        let g1 = ws.create_tag_group("Mood").unwrap();
        assert!(matches!(
            ws.create_tag_group("mood"),
            Err(TaggyError::DuplicateTagGroupName(_))
        ));
        let g2 = ws.create_tag_group("Era").unwrap();
        ws.rename_tag_group(g2, "Decade").unwrap();

        let group_names = |w: &Workspace| -> Vec<String> {
            w.list_tag_groups().unwrap().into_iter().map(|g| g.name).collect()
        };
        assert_eq!(group_names(&ws), vec!["Mood", "Decade"]);

        // Reorder and nudge groups
        ws.reorder_tag_group(g2, Some(g1), None).unwrap();
        assert_eq!(group_names(&ws), vec!["Decade", "Mood"]);
        ws.nudge_tag_group_order(g1, -1).unwrap();
        assert_eq!(group_names(&ws), vec!["Mood", "Decade"]);

        // Create tags in group and ensure path in group
        let t_warm = ws.create_tag_in_group(Some(g1), "warm", None).unwrap();
        let t_sub = ws.ensure_tag_path_in_group(g1, "dark/heavy").unwrap();
        let t_dark = ws.get_tag(t_sub).unwrap().parent_id.unwrap();
        assert_eq!(ws.get_tag(t_dark).unwrap().group_id, Some(g1));
        assert_eq!(ws.get_tag(t_sub).unwrap().group_id, None);
        // Group name never prefixes tag full path
        assert_eq!(ws.tag_full_path(t_sub).unwrap(), "dark/heavy");
        // Root tag names stay globally unique across groups
        assert!(matches!(
            ws.create_tag_in_group(Some(g2), "WARM", None),
            Err(TaggyError::DuplicateTagName(_))
        ));

        // Tag an entry with grouped tag
        let eid = ws.tag_path("track.wav", EntryKind::File, t_warm).unwrap();

        // Moving a root tag under another tag clears its group
        let t_plain = ws.create_tag(None, "plain", None).unwrap();
        ws.set_tag_group(t_plain, Some(g2)).unwrap();
        assert_eq!(ws.get_tag(t_plain).unwrap().group_id, Some(g2));
        ws.move_tag(t_plain, Some(t_warm)).unwrap();
        assert_eq!(ws.get_tag(t_plain).unwrap().group_id, None);

        // Promoting a child tag into a group
        ws.set_tag_group(t_plain, Some(g1)).unwrap();
        assert_eq!(ws.get_tag(t_plain).unwrap().parent_id, None);
        assert_eq!(ws.get_tag(t_plain).unwrap().group_id, Some(g1));

        // Reorder scoped within group
        let g1_roots = |w: &Workspace| -> Vec<String> {
            w.list_tags()
                .unwrap()
                .into_iter()
                .filter(|t| t.parent_id.is_none() && t.group_id == Some(g1))
                .map(|t| t.name)
                .collect()
        };
        assert_eq!(g1_roots(&ws), vec!["warm", "dark", "plain"]);
        ws.nudge_tag_order(t_plain, -1).unwrap();
        assert_eq!(g1_roots(&ws), vec!["warm", "plain", "dark"]);

        // PromoteChildren deletion of root tag propagates its group to children
        ws.delete_tag(t_dark, DeleteTagMode::PromoteChildren).unwrap();
        assert_eq!(ws.get_tag(t_sub).unwrap().parent_id, None);
        assert_eq!(ws.get_tag(t_sub).unwrap().group_id, Some(g1));

        // Snapshot compaction + delete DB + reopen preserves groups & assignments
        ws.compact_snapshot().unwrap();
        drop(ws);
        let db_path = crate::workspace_fs::index_db_path(dir.path());
        std::fs::remove_file(&db_path).unwrap();
        let mut ws2 = Workspace::open(dir.path()).unwrap();
        assert_eq!(group_names(&ws2), vec!["Mood", "Decade"]);
        assert_eq!(ws2.get_tag(t_warm).unwrap().group_id, Some(g1));
        assert_eq!(ws2.get_tag(t_sub).unwrap().group_id, Some(g1));
        assert_eq!(ws2.entry_explicit_tags(eid).unwrap(), vec![t_warm]);

        // Deleting a group ungroups its tags without deleting tags or entry associations
        ws2.delete_tag_group(g1).unwrap();
        assert_eq!(group_names(&ws2), vec!["Decade"]);
        assert_eq!(ws2.get_tag(t_warm).unwrap().group_id, None);
        assert_eq!(ws2.get_tag(t_sub).unwrap().group_id, None);
        assert_eq!(ws2.entry_explicit_tags(eid).unwrap(), vec![t_warm]);
    }

    #[test]
    fn legacy_db_migrates_tag_groups_columns() {
        let dir = tempdir().unwrap();
        crate::workspace_fs::init_workspace(dir.path()).unwrap();
        let db_path = crate::workspace_fs::index_db_path(dir.path());
        // Create legacy tags table lacking sort_order_hlc, group_id, group_hlc and no tag_groups table
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE tags (
                id          TEXT PRIMARY KEY,
                parent_id   TEXT REFERENCES tags(id),
                name        TEXT NOT NULL,
                color       TEXT,
                sort_order  INTEGER NOT NULL DEFAULT 0,
                deleted     INTEGER NOT NULL DEFAULT 0,
                name_hlc    TEXT NOT NULL DEFAULT '',
                parent_hlc  TEXT NOT NULL DEFAULT '',
                color_hlc   TEXT NOT NULL DEFAULT '',
                updated_hlc TEXT NOT NULL
            );",
        )
        .unwrap();
        drop(conn);

        let mut ws = Workspace::open(dir.path()).unwrap();
        let gid = ws.create_tag_group("Misc").unwrap();
        let tid = ws.create_tag_in_group(Some(gid), "beta", None).unwrap();
        assert_eq!(ws.get_tag(tid).unwrap().group_id, Some(gid));
    }

    #[test]
    fn flat_groups_db_migrates_to_scoped_nested_schema() {
        let dir = tempdir().unwrap();
        crate::workspace_fs::init_workspace(dir.path()).unwrap();
        let db_path = crate::workspace_fs::index_db_path(dir.path());
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE tag_groups (
                id             TEXT PRIMARY KEY,
                name           TEXT NOT NULL,
                sort_order     INTEGER NOT NULL DEFAULT 0,
                deleted        INTEGER NOT NULL DEFAULT 0,
                name_hlc       TEXT NOT NULL DEFAULT '',
                sort_order_hlc TEXT NOT NULL DEFAULT '',
                updated_hlc    TEXT NOT NULL
            );
            CREATE UNIQUE INDEX idx_tag_groups_unique_name
                ON tag_groups(name COLLATE NOCASE)
                WHERE deleted = 0;
            CREATE TABLE tags (
                id             TEXT PRIMARY KEY,
                parent_id      TEXT REFERENCES tags(id),
                group_id       TEXT REFERENCES tag_groups(id),
                name           TEXT NOT NULL,
                color          TEXT,
                sort_order     INTEGER NOT NULL DEFAULT 0,
                deleted        INTEGER NOT NULL DEFAULT 0,
                name_hlc       TEXT NOT NULL DEFAULT '',
                parent_hlc     TEXT NOT NULL DEFAULT '',
                group_hlc      TEXT NOT NULL DEFAULT '',
                color_hlc      TEXT NOT NULL DEFAULT '',
                sort_order_hlc TEXT NOT NULL DEFAULT '',
                updated_hlc    TEXT NOT NULL
            );",
        )
        .unwrap();
        drop(conn);

        let mut ws = Workspace::open(dir.path()).unwrap();
        let g_root = ws.create_tag_group("Shared").unwrap();
        let p = ws.create_tag(None, "drums", None).unwrap();
        // Same group name allowed under different parent_tag_id after index migration
        let g_child = ws.create_tag_group_in(Some(p), None, "Shared").unwrap();
        assert_ne!(g_root, g_child);
        assert_eq!(ws.get_tag_group(g_child).unwrap().parent_tag_id, Some(p));
    }

    #[test]
    fn non_root_nested_groups_interleaving_deletion_and_snapshot() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("k.wav"), b"kick").unwrap();
        let mut ws = Workspace::init_and_open(dir.path()).unwrap();

        // Interleaved root layout: G1(A, B), C, G2(D), G4(F), E
        let g1 = ws.create_tag_group("G1").unwrap();
        let a = ws.create_tag_in_group(Some(g1), "A", None).unwrap();
        let b = ws.create_tag_in_group(Some(g1), "B", None).unwrap();
        let c = ws.create_tag(None, "C", None).unwrap();
        let g2 = ws.create_tag_group("G2").unwrap();
        let d = ws.create_tag_in_group(Some(g2), "D", None).unwrap();
        let g4 = ws.create_tag_group("G4").unwrap();
        let f = ws.create_tag_in_group(Some(g4), "F", None).unwrap();
        let e = ws.create_tag(None, "E", None).unwrap();

        let root_items = ws.container_items(None, None, None).unwrap();
        let root_ids: Vec<_> = root_items.into_iter().map(|(id, _)| id).collect();
        assert_eq!(
            root_ids,
            vec![
                SidebarItemId::Group(g1),
                SidebarItemId::Tag(c),
                SidebarItemId::Group(g2),
                SidebarItemId::Group(g4),
                SidebarItemId::Tag(e),
            ]
        );
        assert_eq!(ws.get_tag(a).unwrap().group_id, Some(g1));
        assert_eq!(ws.get_tag(b).unwrap().group_id, Some(g1));
        assert_eq!(ws.get_tag(d).unwrap().group_id, Some(g2));
        assert_eq!(ws.get_tag(f).unwrap().group_id, Some(g4));

        // Nested subgroup inside G1, cycle rejection, delete promotes tags & subgroups
        let g1a = ws.create_tag_group_in(None, Some(g1), "G1a").unwrap();
        assert!(matches!(
            ws.move_tag_group(g1, Some(g1a)),
            Err(TaggyError::CycleDetected)
        ));
        ws.set_tag_group(b, Some(g1a)).unwrap();
        assert_eq!(ws.get_tag(b).unwrap().group_id, Some(g1a));
        ws.delete_tag_group(g1a).unwrap();
        assert_eq!(ws.get_tag(b).unwrap().group_id, Some(g1));

        // Move group relative to ungrouped tag
        ws.reorder_tag_group_in(g4, None, Some(SidebarItemId::Tag(c)), None)
            .unwrap();
        let root_ids2: Vec<_> = ws
            .container_items(None, None, None)
            .unwrap()
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(
            root_ids2,
            vec![
                SidebarItemId::Group(g1),
                SidebarItemId::Group(g4),
                SidebarItemId::Tag(c),
                SidebarItemId::Group(g2),
                SidebarItemId::Tag(e),
            ]
        );

        // Non-root groups under `drums`
        let drums = ws.create_tag(None, "drums", None).unwrap();
        let g_ac = ws.create_tag_group_in(Some(drums), None, "Acoustic").unwrap();
        let g_ac_sub = ws.create_tag_group_in(Some(drums), Some(g_ac), "Warm").unwrap();
        let kick = ws.create_tag_in_group(Some(g_ac_sub), "kick", None).unwrap();
        let snare = ws.create_tag_in_group(Some(g_ac), "snare", None).unwrap();
        let rim = ws.create_tag(Some(drums), "rimshot", None).unwrap();

        assert_eq!(ws.get_tag(kick).unwrap().parent_id, Some(drums));
        assert_eq!(ws.get_tag(kick).unwrap().group_id, Some(g_ac_sub));
        assert_eq!(ws.tag_full_path(kick).unwrap(), "drums/kick");
        assert_eq!(ws.tag_full_path(snare).unwrap(), "drums/snare");

        // Ungrouping a child tag keeps its parent tag
        ws.set_tag_group(snare, None).unwrap();
        assert_eq!(ws.get_tag(snare).unwrap().parent_id, Some(drums));
        assert_eq!(ws.get_tag(snare).unwrap().group_id, None);

        // Cross-scope group assignment is rejected in create_tag_inner / reorder_tag_in_container
        assert!(matches!(
            ws.reorder_tag_in_container(rim, None, Some(g_ac), None, None),
            Err(TaggyError::TagGroupNotFound(_))
        ));

        // Compact snapshot -> wipe DB -> reopen preserves nested & non-root groups + interleaving
        ws.compact_snapshot().unwrap();
        drop(ws);
        let db_path = crate::workspace_fs::index_db_path(dir.path());
        std::fs::remove_file(&db_path).unwrap();
        let mut ws2 = Workspace::open(dir.path()).unwrap();
        assert_eq!(ws2.get_tag(kick).unwrap().parent_id, Some(drums));
        assert_eq!(ws2.get_tag(kick).unwrap().group_id, Some(g_ac_sub));
        assert_eq!(ws2.get_tag_group(g_ac_sub).unwrap().parent_group_id, Some(g_ac));
        let root_ids3: Vec<_> = ws2
            .container_items(None, None, None)
            .unwrap()
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(
            root_ids3,
            vec![
                SidebarItemId::Group(g1),
                SidebarItemId::Group(g4),
                SidebarItemId::Tag(c),
                SidebarItemId::Group(g2),
                SidebarItemId::Tag(e),
                SidebarItemId::Tag(drums),
            ]
        );

        // Deleting parent tag with PromoteChildren dissolves its child groups & keeps tags
        ws2.delete_tag(drums, DeleteTagMode::PromoteChildren).unwrap();
        assert_eq!(ws2.get_tag(kick).unwrap().parent_id, None);
        assert_eq!(ws2.get_tag(kick).unwrap().group_id, None);
        assert!(matches!(
            ws2.get_tag_group(g_ac),
            Err(TaggyError::TagGroupNotFound(_))
        ));
        assert!(matches!(
            ws2.get_tag_group(g_ac_sub),
            Err(TaggyError::TagGroupNotFound(_))
        ));

        // Cascade deletes subtree tags AND subtree groups
        let syn = ws2.create_tag(None, "synth", None).unwrap();
        let g_syn = ws2.create_tag_group_in(Some(syn), None, "Pads").unwrap();
        let _pad = ws2.create_tag_in_group(Some(g_syn), "pad", None).unwrap();
        ws2.delete_tag(syn, DeleteTagMode::Cascade).unwrap();
        assert!(matches!(
            ws2.get_tag_group(g_syn),
            Err(TaggyError::TagGroupNotFound(_))
        ));

        // merge_tags clears group_id on reparented children & removes source groups
        let src = ws2.create_tag(None, "src", None).unwrap();
        let dst = ws2.create_tag(None, "dst", None).unwrap();
        let g_src = ws2.create_tag_group_in(Some(src), None, "SrcGrp").unwrap();
        let child = ws2.create_tag_in_group(Some(g_src), "mv", None).unwrap();
        ws2.merge_tags(src, dst).unwrap();
        assert_eq!(ws2.get_tag(child).unwrap().parent_id, Some(dst));
        assert_eq!(ws2.get_tag(child).unwrap().group_id, None);
        assert!(matches!(
            ws2.get_tag_group(g_src),
            Err(TaggyError::TagGroupNotFound(_))
        ));
    }
}

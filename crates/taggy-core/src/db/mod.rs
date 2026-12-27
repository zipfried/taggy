use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

mod load;
mod local;
mod patch;
mod schema;

pub use load::{
    is_domain_empty, load_domain_state, load_domain_state_with_diagnostics, replace_domain_state,
};
pub use local::{
    delete_local_file_id, delete_media_meta, get_local_file_id_row, get_media_meta,
    load_local_file_ids, load_media_dims_cache, load_media_meta_cache, load_recent_tags,
    prune_orphan_media_meta, rename_media_meta, set_local_file_id, trim_recent_tags,
    upsert_media_dims, upsert_media_meta, upsert_recent_tag,
};
pub use patch::apply_domain_patch;
#[cfg(test)]
pub use schema::open_in_memory;
pub use schema::{open_db, query_data_version};

/// Diagnostic counts for corrupt or coerced rows encountered while loading `DomainState`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LoadDiagnostics {
    pub skipped_tags: usize,
    pub invalid_tag_parents: usize,
    pub skipped_entries: usize,
    pub invalid_entry_kinds: usize,
    pub invalid_entry_statuses: usize,
    pub skipped_entry_tags: usize,
    pub skipped_saved_views: usize,
    pub skipped_tag_aliases: usize,
}

impl LoadDiagnostics {
    pub fn total_issues(&self) -> usize {
        self.skipped_tags
            + self.invalid_tag_parents
            + self.skipped_entries
            + self.invalid_entry_kinds
            + self.invalid_entry_statuses
            + self.skipped_entry_tags
            + self.skipped_saved_views
            + self.skipped_tag_aliases
    }

    pub fn is_clean(&self) -> bool {
        self.total_issues() == 0
    }
}

pub const DB_VERSION: i32 = 6;
pub const MAX_RECENT_TAGS: usize = 50;

/// Unified local media metadata cache row for both images (dimensions) and videos (dimensions + duration).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MediaMeta {
    pub size: u64,
    pub mtime_ms: i64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub duration_ms: Option<u64>,
}

pub type MediaMetaCache = HashMap<String, MediaMeta>;

pub(crate) fn current_wall_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

#[cfg(test)]
mod tests;

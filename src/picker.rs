use std::sync::atomic::{AtomicU64, Ordering};

use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};

use crate::classify::{classify_content, ContentBadge};
use crate::db::{ClipboardEntry, ClipboardStore, SearchMode, MAX_HISTORY_ITEMS};

/// Monotonic revision counter incremented whenever clipboard history is mutated.
pub static HISTORY_REVISION: AtomicU64 = AtomicU64::new(1);

pub fn bump_history_revision() {
    HISTORY_REVISION.fetch_add(1, Ordering::Release);
}

/// In-memory cache of the bounded clipboard history paired with `nucleo-matcher`
/// fuzzy/exact/prefix filtering and keyboard selection state (zero SQLite queries per keystroke).
pub struct PickerState {
    entries: Vec<ClipboardEntry>,
    badges: Vec<ContentBadge>,
    filtered_indices: Vec<usize>,
    selected: usize,
    matcher: Option<Matcher>,
    utf32_buf: Vec<char>,
    search_mode: SearchMode,
    history_limit: usize,
}

impl Default for PickerState {
    fn default() -> Self {
        Self::new()
    }
}

impl PickerState {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            badges: Vec::new(),
            filtered_indices: Vec::new(),
            selected: 0,
            matcher: None,
            utf32_buf: Vec::new(),
            search_mode: SearchMode::Fuzzy,
            history_limit: MAX_HISTORY_ITEMS,
        }
    }

    pub fn set_search_mode(&mut self, mode: SearchMode) {
        self.search_mode = mode;
    }

    pub fn set_history_limit(&mut self, limit: usize) {
        self.history_limit = limit.max(1);
    }

    pub fn has_entries(&self) -> bool {
        !self.entries.is_empty()
    }

    /// Releases cached entries and `nucleo-matcher` slab memory when the panel hides.
    pub fn clear_for_idle(&mut self) {
        self.entries = Vec::new();
        self.badges = Vec::new();
        self.filtered_indices = Vec::new();
        self.utf32_buf = Vec::new();
        self.matcher = None;
        self.selected = 0;
    }

    fn rebuild_badges(&mut self) {
        self.badges = self
            .entries
            .iter()
            .map(|e| {
                if e.is_image {
                    ContentBadge::Plain
                } else {
                    classify_content(&e.content)
                }
            })
            .collect();
    }

    pub fn load_from_store(&mut self, store: &ClipboardStore, query: &str) -> Result<(), String> {
        self.entries = store.list_recent(self.history_limit)?;
        self.rebuild_badges();
        self.refilter(query);
        Ok(())
    }

    pub fn set_entries_for_test(&mut self, entries: Vec<ClipboardEntry>, query: &str) {
        self.entries = entries;
        self.rebuild_badges();
        self.refilter(query);
    }

    fn clamp_selection(&mut self) {
        self.selected = self
            .selected
            .min(self.filtered_indices.len().saturating_sub(1));
    }

    pub fn refilter(&mut self, query: &str) {
        self.filtered_indices.clear();
        let trimmed = query.trim();
        if trimmed.is_empty() {
            self.filtered_indices.extend(0..self.entries.len());
            self.clamp_selection();
            return;
        }

        let needle_lower = trimmed.to_lowercase();
        match self.search_mode {
            SearchMode::Fuzzy => {
                let matcher = self
                    .matcher
                    .get_or_insert_with(|| Matcher::new(Config::DEFAULT));
                let pattern = Pattern::parse(trimmed, CaseMatching::Smart, Normalization::Smart);
                let mut scored: Vec<(u32, usize)> = self
                    .entries
                    .iter()
                    .enumerate()
                    .filter_map(|(idx, entry)| {
                        if entry.is_image {
                            return image_matches_query(entry, &needle_lower).then_some((1, idx));
                        }
                        self.utf32_buf.clear();
                        let haystack = Utf32Str::new(&entry.content, &mut self.utf32_buf);
                        pattern.score(haystack, matcher).map(|score| (score, idx))
                    })
                    .collect();

                // Sort higher score first, breaking ties by smaller `original_index` (most recent first).
                scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
                self.filtered_indices
                    .extend(scored.into_iter().map(|(_, idx)| idx));
            }
            SearchMode::Exact => {
                for (idx, entry) in self.entries.iter().enumerate() {
                    let matched = if entry.is_image {
                        image_matches_query(entry, &needle_lower)
                    } else {
                        entry.content.to_lowercase().contains(&needle_lower)
                    };
                    if matched {
                        self.filtered_indices.push(idx);
                    }
                }
            }
            SearchMode::StartsWith => {
                for (idx, entry) in self.entries.iter().enumerate() {
                    let matched = if entry.is_image {
                        image_matches_query(entry, &needle_lower)
                    } else {
                        entry.content.to_lowercase().starts_with(&needle_lower)
                    };
                    if matched {
                        self.filtered_indices.push(idx);
                    }
                }
            }
        }
        self.clamp_selection();
    }

    pub fn move_selection(&mut self, delta: isize) {
        if self.filtered_indices.is_empty() {
            self.selected = 0;
            return;
        }
        let max_idx = self.filtered_indices.len() - 1;
        if delta < 0 {
            self.selected = self.selected.saturating_sub(delta.unsigned_abs());
        } else {
            self.selected = self.selected.saturating_add(delta as usize).min(max_idx);
        }
    }

    pub fn selected_index(&self) -> usize {
        self.selected
    }

    pub fn set_selected(&mut self, idx: usize) {
        if self.filtered_indices.is_empty() {
            self.selected = 0;
        } else {
            self.selected = idx.min(self.filtered_indices.len() - 1);
        }
    }

    pub fn filtered_entries(&self) -> impl Iterator<Item = (usize, &ClipboardEntry)> {
        self.filtered_indices
            .iter()
            .enumerate()
            .filter_map(|(row_idx, &entry_idx)| self.entries.get(entry_idx).map(|e| (row_idx, e)))
    }

    pub fn filtered_entry_with_badge(
        &self,
        row_idx: usize,
    ) -> Option<(&ClipboardEntry, ContentBadge)> {
        let &entry_idx = self.filtered_indices.get(row_idx)?;
        let entry = self.entries.get(entry_idx)?;
        let badge = self
            .badges
            .get(entry_idx)
            .copied()
            .unwrap_or_else(|| classify_content(&entry.content));
        Some((entry, badge))
    }

    pub fn filtered_len(&self) -> usize {
        self.filtered_indices.len()
    }

    pub fn selected_entry(&self) -> Option<&ClipboardEntry> {
        let &entry_idx = self.filtered_indices.get(self.selected)?;
        self.entries.get(entry_idx)
    }

    pub fn delete_selected(&mut self, store: &ClipboardStore, query: &str) -> Result<bool, String> {
        let Some(&entry_idx) = self.filtered_indices.get(self.selected) else {
            return Ok(false);
        };
        let entry_id = self.entries[entry_idx].id;
        let deleted = store.delete_by_id(entry_id)?;
        if deleted {
            self.entries.remove(entry_idx);
            if entry_idx < self.badges.len() {
                self.badges.remove(entry_idx);
            }
            self.refilter(query);
        }
        Ok(deleted)
    }

    /// Clears all in-memory cached entries and resets selection.
    pub fn clear(&mut self) {
        self.clear_for_idle();
    }
}

fn image_matches_query(entry: &ClipboardEntry, needle_lower: &str) -> bool {
    let ascii_dims = format!("{}x{}", entry.image_width, entry.image_height);
    let unicode_dims = format!("{}×{}", entry.image_width, entry.image_height);
    "image".contains(needle_lower)
        || "png".contains(needle_lower)
        || ascii_dims.contains(needle_lower)
        || unicode_dims.contains(needle_lower)
}

#[cfg(target_os = "macos")]
extern "C" {
    fn malloc_zone_pressure_relief(zone: *mut core::ffi::c_void, goal: usize) -> usize;
}

/// Releases freed heap pages / working set back to the OS after UI teardown drains.
pub fn reclaim_idle_memory() {
    #[cfg(target_os = "macos")]
    unsafe {
        let _ = malloc_zone_pressure_relief(core::ptr::null_mut(), 0);
    }
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::System::Memory::{GetProcessHeap, HeapCompact, HEAP_FLAGS};
        use windows::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
        // SAFETY: Standard Win32 heap compaction and working-set trim (`usize::MAX` = empty working set without capping future growth).
        unsafe {
            if let Ok(heap) = GetProcessHeap() {
                let _ = HeapCompact(heap, HEAP_FLAGS(0));
            }
            let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::EntryOrigin;

    fn make_entry(id: i64, content: &str, copied_at_ms: i64) -> ClipboardEntry {
        ClipboardEntry {
            id,
            content_hash: format!("h-{id}"),
            content: content.to_owned(),
            copied_at_ms,
            origin: "local".to_owned(),
            source_device: None,
            is_image: false,
            image_width: 0,
            image_height: 0,
        }
    }

    #[test]
    fn image_entries_filter_by_keyword_and_dimensions() {
        let mut picker = PickerState::new();
        let mut img = make_entry(1, "[Image]", 200);
        img.is_image = true;
        img.image_width = 1920;
        img.image_height = 1080;
        let txt = make_entry(2, "hello world", 100);
        picker.set_entries_for_test(vec![img, txt], "");
        assert_eq!(picker.filtered_len(), 2);

        for q in ["image", "PNG", "1920x1080", "1920×1080"] {
            picker.refilter(q);
            assert_eq!(picker.filtered_len(), 1, "query '{q}' should match image");
            assert!(picker.filtered_entries().next().unwrap().1.is_image);
        }

        picker.refilter("hello");
        assert_eq!(picker.filtered_len(), 1);
        assert!(!picker.filtered_entries().next().unwrap().1.is_image);
    }

    #[test]
    fn fuzzy_filter_ranks_matches_and_preserves_recency_on_empty_query() {
        let mut picker = PickerState::new();
        picker.set_entries_for_test(
            vec![
                make_entry(3, "cargo build --release", 300),
                make_entry(2, "git status", 200),
                make_entry(1, "cargo test --lib", 100),
            ],
            "",
        );

        let all: Vec<&str> = picker
            .filtered_entries()
            .map(|(_, e)| e.content.as_str())
            .collect();
        assert_eq!(
            all,
            vec!["cargo build --release", "git status", "cargo test --lib"]
        );

        picker.refilter("cargotest");
        let matched: Vec<&str> = picker
            .filtered_entries()
            .map(|(_, e)| e.content.as_str())
            .collect();
        assert_eq!(matched, vec!["cargo test --lib"]);
    }

    #[test]
    fn navigation_clamps_safely_including_empty_list() {
        let mut picker = PickerState::new();
        picker.move_selection(1);
        picker.move_selection(-1);
        assert_eq!(picker.selected_index(), 0);

        picker.set_entries_for_test(
            vec![make_entry(2, "first", 200), make_entry(1, "second", 100)],
            "",
        );
        picker.move_selection(-1);
        assert_eq!(picker.selected_index(), 0);
        picker.move_selection(1);
        assert_eq!(picker.selected_index(), 1);
        picker.move_selection(1);
        assert_eq!(picker.selected_index(), 1);
    }

    #[test]
    fn delete_selected_removes_from_sqlite_and_memory_cache() {
        let store = ClipboardStore::open_in_memory().unwrap();
        store
            .insert_entry("alpha", 100, EntryOrigin::Local)
            .unwrap();
        store.insert_entry("beta", 200, EntryOrigin::Local).unwrap();

        let mut picker = PickerState::new();
        picker.load_from_store(&store, "").unwrap();
        assert_eq!(picker.filtered_len(), 2);
        assert_eq!(picker.selected_entry().unwrap().content, "beta");

        assert!(picker.delete_selected(&store, "").unwrap());
        assert_eq!(store.count().unwrap(), 1);
        assert_eq!(picker.filtered_len(), 1);
        assert_eq!(picker.selected_entry().unwrap().content, "alpha");
    }

    #[test]
    fn filtered_entry_with_badge_returns_cached_classification() {
        let mut picker = PickerState::new();
        picker.set_entries_for_test(
            vec![
                make_entry(2, "https://example.com", 200),
                make_entry(1, "#33BB88", 100),
            ],
            "",
        );
        let (e0, b0) = picker.filtered_entry_with_badge(0).unwrap();
        assert_eq!(e0.id, 2);
        assert_eq!(b0, ContentBadge::Url);

        let (e1, b1) = picker.filtered_entry_with_badge(1).unwrap();
        assert_eq!(e1.id, 1);
        assert!(matches!(b1, ContentBadge::Color(_)));
        assert!(picker.filtered_entry_with_badge(2).is_none());
    }
}

use nucleo_matcher::pattern::{CaseMatching, Normalization, Pattern};
use nucleo_matcher::{Config, Matcher, Utf32Str};

use crate::db::{ClipboardEntry, ClipboardStore, SearchMode, MAX_HISTORY_ITEMS};

/// In-memory cache of the bounded clipboard history paired with `nucleo-matcher`
/// fuzzy/exact/prefix filtering and keyboard selection state (zero SQLite queries per keystroke).
pub struct PickerState {
    entries: Vec<ClipboardEntry>,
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

    /// Releases cached entries and `nucleo-matcher` slab memory when the panel hides.
    pub fn clear_for_idle(&mut self) {
        self.entries = Vec::new();
        self.filtered_indices = Vec::new();
        self.utf32_buf = Vec::new();
        self.matcher = None;
        self.selected = 0;
    }

    pub fn load_from_store(&mut self, store: &ClipboardStore, query: &str) -> Result<(), String> {
        self.entries = store.list_recent(self.history_limit)?;
        self.refilter(query);
        Ok(())
    }

    pub fn set_entries_for_test(&mut self, entries: Vec<ClipboardEntry>, query: &str) {
        self.entries = entries;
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
                let needle = trimmed.to_lowercase();
                for (idx, entry) in self.entries.iter().enumerate() {
                    if entry.content.to_lowercase().contains(&needle) {
                        self.filtered_indices.push(idx);
                    }
                }
            }
            SearchMode::StartsWith => {
                let needle = trimmed.to_lowercase();
                for (idx, entry) in self.entries.iter().enumerate() {
                    if entry.content.to_lowercase().starts_with(&needle) {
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
            self.refilter(query);
        }
        Ok(deleted)
    }

    /// Clears all in-memory cached entries and resets selection.
    pub fn clear(&mut self) {
        self.clear_for_idle();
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
        }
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
}

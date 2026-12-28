use crate::core::config::{SortKey, SortOrder};
use crate::core::decode::{is_jpeg_extension, is_raw_extension};
use crate::core::metadata::{ImageRatingMeta, PICK_ACCEPTED, PICK_NONE, PICK_REJECTED};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Individual checkable options in the multi-select gallery filter dropdown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FilterOption {
    // Flag / culling status
    Accepted,
    Rejected,
    Unassigned,
    // Star rating
    Unrated,
    Star1,
    Star2,
    Star3,
    Star4,
    Star5,
    // File format category
    RawFiles,
    JpegFiles,
    PngFiles,
    ModernFiles,
    OtherFiles,
}

impl FilterOption {
    pub fn label(self) -> &'static str {
        match self {
            Self::Accepted => "Accepted",
            Self::Rejected => "Rejected",
            Self::Unassigned => "Unassigned",
            Self::Unrated => "Unrated",
            Self::Star1 => "1★",
            Self::Star2 => "2★",
            Self::Star3 => "3★",
            Self::Star4 => "4★",
            Self::Star5 => "5★",
            Self::RawFiles => "RAW files",
            Self::JpegFiles => "JPEG",
            Self::PngFiles => "PNG / APNG",
            Self::ModernFiles => "Modern (WebP / JXL / AVIF / HEIC)",
            Self::OtherFiles => "Other (GIF / TIFF / PSD / …)",
        }
    }
}

/// Composable multi-select gallery filter.
/// Options within a group (Flag, Rating, Format) combine with OR; active groups combine with AND.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GalleryFilter {
    pub accepted: bool,
    pub rejected: bool,
    pub unassigned: bool,
    pub unrated: bool,
    pub stars: [bool; 5],
    pub raw_files: bool,
    pub jpeg_files: bool,
    pub png_files: bool,
    pub modern_files: bool,
    pub other_files: bool,
}

impl GalleryFilter {
    pub fn has_flag_filter(&self) -> bool {
        self.accepted || self.rejected || self.unassigned
    }

    pub fn has_rating_filter(&self) -> bool {
        self.unrated || self.stars.iter().any(|&s| s)
    }

    pub fn has_format_filter(&self) -> bool {
        self.raw_files || self.jpeg_files || self.png_files || self.modern_files || self.other_files
    }

    pub fn is_active(&self) -> bool {
        self.has_flag_filter() || self.has_rating_filter() || self.has_format_filter()
    }

    pub fn needs_metadata(&self) -> bool {
        self.has_flag_filter() || self.has_rating_filter()
    }

    pub fn active_count(&self) -> usize {
        usize::from(self.accepted)
            + usize::from(self.rejected)
            + usize::from(self.unassigned)
            + usize::from(self.unrated)
            + self.stars.iter().filter(|&&s| s).count()
            + usize::from(self.raw_files)
            + usize::from(self.jpeg_files)
            + usize::from(self.png_files)
            + usize::from(self.modern_files)
            + usize::from(self.other_files)
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn is_checked(&self, opt: FilterOption) -> bool {
        match opt {
            FilterOption::Accepted => self.accepted,
            FilterOption::Rejected => self.rejected,
            FilterOption::Unassigned => self.unassigned,
            FilterOption::Unrated => self.unrated,
            FilterOption::Star1 => self.stars[0],
            FilterOption::Star2 => self.stars[1],
            FilterOption::Star3 => self.stars[2],
            FilterOption::Star4 => self.stars[3],
            FilterOption::Star5 => self.stars[4],
            FilterOption::RawFiles => self.raw_files,
            FilterOption::JpegFiles => self.jpeg_files,
            FilterOption::PngFiles => self.png_files,
            FilterOption::ModernFiles => self.modern_files,
            FilterOption::OtherFiles => self.other_files,
        }
    }

    pub fn toggle(&mut self, opt: FilterOption) {
        match opt {
            FilterOption::Accepted => self.accepted = !self.accepted,
            FilterOption::Rejected => self.rejected = !self.rejected,
            FilterOption::Unassigned => self.unassigned = !self.unassigned,
            FilterOption::Unrated => self.unrated = !self.unrated,
            FilterOption::Star1 => self.stars[0] = !self.stars[0],
            FilterOption::Star2 => self.stars[1] = !self.stars[1],
            FilterOption::Star3 => self.stars[2] = !self.stars[2],
            FilterOption::Star4 => self.stars[3] = !self.stars[3],
            FilterOption::Star5 => self.stars[4] = !self.stars[4],
            FilterOption::RawFiles => self.raw_files = !self.raw_files,
            FilterOption::JpegFiles => self.jpeg_files = !self.jpeg_files,
            FilterOption::PngFiles => self.png_files = !self.png_files,
            FilterOption::ModernFiles => self.modern_files = !self.modern_files,
            FilterOption::OtherFiles => self.other_files = !self.other_files,
        }
    }

    pub fn matches(&self, path: &Path, meta: ImageRatingMeta) -> bool {
        if self.has_flag_filter() {
            let ok = (self.accepted && meta.pick_label == PICK_ACCEPTED)
                || (self.rejected && meta.pick_label == PICK_REJECTED)
                || (self.unassigned && meta.pick_label == PICK_NONE);
            if !ok {
                return false;
            }
        }
        if self.has_rating_filter() {
            let r = meta.rating;
            let ok = (self.unrated && r == 0)
                || ((1..=5).contains(&r) && self.stars[(r - 1) as usize]);
            if !ok {
                return false;
            }
        }
        if self.has_format_filter() {
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            let is_raw = is_raw_extension(path);
            let is_jpeg = is_jpeg_extension(path);
            let is_png = matches!(ext.as_str(), "png" | "apng");
            let is_modern = matches!(ext.as_str(), "webp" | "jxl" | "avif" | "heic" | "heif" | "hif");
            let is_other = !is_raw && !is_jpeg && !is_png && !is_modern;
            let ok = (self.raw_files && is_raw)
                || (self.jpeg_files && is_jpeg)
                || (self.png_files && is_png)
                || (self.modern_files && is_modern)
                || (self.other_files && is_other);
            if !ok {
                return false;
            }
        }
        true
    }

    pub fn summary_label(&self) -> String {
        let mut parts: Vec<&'static str> = Vec::new();
        for opt in [
            FilterOption::Accepted,
            FilterOption::Rejected,
            FilterOption::Unassigned,
            FilterOption::Unrated,
            FilterOption::Star1,
            FilterOption::Star2,
            FilterOption::Star3,
            FilterOption::Star4,
            FilterOption::Star5,
            FilterOption::RawFiles,
            FilterOption::JpegFiles,
            FilterOption::PngFiles,
            FilterOption::ModernFiles,
            FilterOption::OtherFiles,
        ] {
            if self.is_checked(opt) {
                parts.push(match opt {
                    FilterOption::RawFiles => "RAW",
                    FilterOption::PngFiles => "PNG",
                    FilterOption::ModernFiles => "Modern",
                    FilterOption::OtherFiles => "Other",
                    _ => opt.label(),
                });
            }
        }
        if parts.is_empty() {
            "All".to_string()
        } else if parts.len() <= 3 {
            parts.join(", ")
        } else {
            format!("{}, +{} more", parts[..2].join(", "), parts.len() - 2)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SearchToken {
    Exact(String),
    Fuzzy(String),
}

fn parse_search_tokens(query: &str) -> Vec<SearchToken> {
    let mut tokens = Vec::new();
    let mut chars = query.chars().peekable();
    while let Some(&ch) = chars.peek() {
        if ch.is_whitespace() {
            chars.next();
            continue;
        }
        if ch == '"' {
            chars.next(); // consume opening quote
            let mut buf = String::new();
            while let Some(c) = chars.next() {
                if c == '"' {
                    break;
                }
                buf.push(c);
            }
            let lower = buf.to_lowercase();
            if !lower.is_empty() {
                tokens.push(SearchToken::Exact(lower));
            }
        } else {
            let mut buf = String::new();
            while let Some(&c) = chars.peek() {
                if c.is_whitespace() || c == '"' {
                    break;
                }
                buf.push(c);
                chars.next();
            }
            let lower = buf.to_lowercase();
            if !lower.is_empty() {
                tokens.push(SearchToken::Fuzzy(lower));
            }
        }
    }
    tokens
}

fn fuzzy_subsequence_match(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let mut n_iter = needle.chars();
    let mut target = match n_iter.next() {
        Some(c) => c,
        None => return true,
    };
    for h in haystack.chars() {
        if h == target {
            match n_iter.next() {
                Some(next) => target = next,
                None => return true,
            }
        }
    }
    false
}

/// Matches `filename` against a user search query:
/// - Quoted segments (`"image.png"`, `".ARW"`) perform case-insensitive exact substring matching
///   (including an unclosed trailing quote while typing).
/// - Unquoted tokens (`.png`, `0550`, `DSC5`, `50`) perform case-insensitive fuzzy subsequence matching.
/// - Space-separated tokens combine with AND.
#[cfg(test)]
pub fn matches_search_query(filename: &str, query: &str) -> bool {
    let tokens = parse_search_tokens(query);
    if tokens.is_empty() {
        return true;
    }
    let hay = filename.to_lowercase();
    tokens.iter().all(|tok| match tok {
        SearchToken::Exact(s) => hay.contains(s.as_str()),
        SearchToken::Fuzzy(s) => fuzzy_subsequence_match(&hay, s),
    })
}

/// Manages the naturally sorted image list for the currently active folder,
/// with optional composable culling/format filter + live search query over `all_items`.
#[derive(Debug, Clone, Default)]
pub struct FolderIndex {
    pub folder: Option<PathBuf>,
    pub all_items: Vec<PathBuf>,
    pub items: Vec<PathBuf>,
    pub filter: GalleryFilter,
    pub search_query: String,
    pub current_index: Option<usize>,
    /// While the active image is not part of `items` (e.g. it was just rated and the filter now
    /// hides it), the slot in `items` it would occupy, so stepping continues from there.
    resume_index: usize,
}

impl FolderIndex {
    #[cfg(test)]
    pub fn set_items(&mut self, folder: PathBuf, items: Vec<PathBuf>, active_path: Option<&Path>) {
        self.folder = Some(folder);
        self.all_items = items.clone();
        self.items = items;
        self.filter = GalleryFilter::default();
        self.search_query.clear();
        self.current_index = active_path.and_then(|p| self.find_index(p));
    }

    pub fn set_items_with_filter(
        &mut self,
        folder: PathBuf,
        all_items: Vec<PathBuf>,
        filter: GalleryFilter,
        ratings: &HashMap<PathBuf, ImageRatingMeta>,
        active_path: Option<&Path>,
    ) {
        self.folder = Some(folder);
        self.all_items = all_items;
        self.apply_filter(filter, ratings, active_path);
    }

    pub fn has_active_filter_or_search(&self) -> bool {
        self.filter.is_active() || !self.search_query.trim().is_empty()
    }

    #[allow(dead_code)]
    pub fn set_search_query(
        &mut self,
        query: String,
        ratings: &HashMap<PathBuf, ImageRatingMeta>,
        active_path: Option<&Path>,
    ) {
        self.search_query = query;
        self.rebuild_filtered_items(ratings, active_path);
    }

    pub fn apply_filter(
        &mut self,
        filter: GalleryFilter,
        ratings: &HashMap<PathBuf, ImageRatingMeta>,
        active_path: Option<&Path>,
    ) {
        self.filter = filter;
        self.rebuild_filtered_items(ratings, active_path);
    }

    pub fn rebuild_filtered_items(
        &mut self,
        ratings: &HashMap<PathBuf, ImageRatingMeta>,
        active_path: Option<&Path>,
    ) {
        let tokens = parse_search_tokens(&self.search_query);
        let has_filter = self.filter.is_active();
        if !has_filter && tokens.is_empty() {
            self.items = self.all_items.clone();
        } else {
            let needs_meta = self.filter.needs_metadata();
            self.items = self
                .all_items
                .iter()
                .filter(|p| {
                    if has_filter {
                        // Never guess "unrated/unassigned" for unread or unreadable files: a locked
                        // 5-star photo could otherwise appear under "Unrated" and get batch-deleted.
                        let meta = if needs_meta {
                            let Some(&m) = ratings.get(*p) else {
                                return false;
                            };
                            m
                        } else {
                            ImageRatingMeta::default()
                        };
                        if !self.filter.matches(p, meta) {
                            return false;
                        }
                    }
                    if !tokens.is_empty() {
                        let fname = p
                            .file_name()
                            .map(|n| n.to_string_lossy().to_lowercase())
                            .unwrap_or_default();
                        let ok = tokens.iter().all(|tok| match tok {
                            SearchToken::Exact(s) => fname.contains(s.as_str()),
                            SearchToken::Fuzzy(s) => fuzzy_subsequence_match(&fname, s),
                        });
                        if !ok {
                            return false;
                        }
                    }
                    true
                })
                .cloned()
                .collect();
        }
        let previous = self.current_index.unwrap_or(self.resume_index);
        self.current_index = active_path.and_then(|p| self.find_index(p));
        if self.current_index.is_none() {
            self.resume_index = active_path
                .and_then(|p| self.insertion_index(p))
                .unwrap_or(previous)
                .min(self.items.len());
        }
    }

    /// Number of visible `items` that precede `path` in the unfiltered folder order.
    fn insertion_index(&self, path: &Path) -> Option<usize> {
        let end = self.all_items.iter().position(|p| p == path)?;
        // `items` is an ordered subset of `all_items`, so one forward walk is enough.
        let mut visible = 0usize;
        for p in &self.all_items[..end] {
            if self.items.get(visible) == Some(p) {
                visible += 1;
            }
        }
        Some(visible)
    }

    /// Index reached by moving `delta` items, or `None` past an end without `overflow`.
    fn target_index(&self, delta: isize, overflow: bool) -> Option<usize> {
        let len = self.items.len() as isize;
        if len == 0 {
            return None;
        }
        let target = match self.current_index {
            Some(cur) => cur as isize + delta,
            // The active image sits in the gap BEFORE `resume_index`.
            None if delta > 0 => self.resume_index as isize + delta - 1,
            None => self.resume_index as isize + delta,
        };
        if overflow {
            Some(target.rem_euclid(len) as usize)
        } else {
            (0..len).contains(&target).then_some(target as usize)
        }
    }

    /// Removes `path` from both `all_items` and `items` (e.g. after Recycle Bin delete),
    /// returning the next active path to display (or `None` if no images remain).
    #[cfg_attr(windows, allow(dead_code))]
    pub fn remove_path(&mut self, path: &Path) -> Option<PathBuf> {
        let removed_idx = self.find_index(path);
        #[cfg(windows)]
        let matches = {
            let target_name = path.file_name().map(|n| n.to_string_lossy().to_lowercase());
            move |p: &PathBuf| {
                p == path
                    || target_name.as_ref().is_some_and(|tn| {
                        p.file_name()
                            .is_some_and(|n| n.to_string_lossy().to_lowercase() == *tn)
                    })
            }
        };
        #[cfg(not(windows))]
        let matches = |p: &PathBuf| p == path;
        self.all_items.retain(|p| !matches(p));
        self.items.retain(|p| !matches(p));

        if self.items.is_empty() {
            self.current_index = None;
            return None;
        }
        let next_idx = removed_idx
            .or(self.current_index)
            .unwrap_or(self.resume_index)
            .min(self.items.len() - 1);
        self.current_index = Some(next_idx);
        self.items.get(next_idx).cloned()
    }

    /// Removes many files at once (one pass, however large the batch). Returns the image to show
    /// instead if the active one was among them, or `None` if no images remain.
    pub fn remove_paths(&mut self, removed: &HashSet<PathBuf>) -> Option<PathBuf> {
        #[cfg(windows)]
        let removed_lower: HashSet<String> = removed
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()))
            .collect();
        #[cfg(windows)]
        let is_removed = |p: &PathBuf| -> bool {
            removed.contains(p)
                || p.file_name()
                    .is_some_and(|n| removed_lower.contains(&n.to_string_lossy().to_lowercase()))
        };
        #[cfg(not(windows))]
        let is_removed = |p: &PathBuf| -> bool { removed.contains(p) };

        let anchor = self.current_index.unwrap_or(self.resume_index);
        let kept_before = self
            .items
            .iter()
            .take(anchor)
            .filter(|p| !is_removed(*p))
            .count();
        let current_kept = self
            .current_index
            .and_then(|i| self.items.get(i))
            .is_some_and(|p| !is_removed(p));
        self.all_items.retain(|p| !is_removed(p));
        self.items.retain(|p| !is_removed(p));
        self.resume_index = kept_before;
        self.current_index = current_kept.then_some(kept_before);
        self.items
            .get(kept_before)
            .or_else(|| self.items.last())
            .cloned()
    }

    pub fn clear(&mut self, folder: PathBuf) {
        self.folder = Some(folder);
        self.all_items.clear();
        self.items.clear();
        self.current_index = None;
        self.resume_index = 0;
    }

    pub fn set_active_path(&mut self, path: &Path) {
        self.current_index = self.find_index(path);
        if self.current_index.is_none() {
            self.resume_index = self.insertion_index(path).unwrap_or(0);
        }
    }

    pub fn find_index(&self, path: &Path) -> Option<usize> {
        if let Some(exact) = self.items.iter().position(|p| p == path) {
            return Some(exact);
        }
        // Case-insensitive filename match on Windows to handle Explorer/RustyFiles casing variations.
        #[cfg(windows)]
        {
            let target_name = path.file_name().map(|n| n.to_string_lossy().to_lowercase())?;
            return self.items.iter().position(|p| {
                p.file_name()
                    .is_some_and(|n| n.to_string_lossy().to_lowercase() == target_name)
            });
        }
        #[cfg(not(windows))]
        {
            None
        }
    }

    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.items.len()
    }

    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Returns `(1-based index, total)` for titlebar display (e.g., `2/8`).
    pub fn display_position(&self) -> Option<(usize, usize)> {
        let idx = self.current_index?;
        if self.items.is_empty() {
            return None;
        }
        Some((idx + 1, self.items.len()))
    }

    pub fn can_step(&self, delta: isize, overflow: bool) -> bool {
        self.target_index(delta, overflow).is_some()
    }

    pub fn jump_to(&mut self, target_idx: usize) -> Option<PathBuf> {
        if self.items.is_empty() {
            return None;
        }
        let idx = target_idx.min(self.items.len() - 1);
        self.current_index = Some(idx);
        self.items.get(idx).cloned()
    }

    pub fn step(&mut self, delta: isize, overflow: bool) -> Option<PathBuf> {
        let next = self.target_index(delta, overflow)?;
        self.current_index = Some(next);
        self.items.get(next).cloned()
    }

    /// Returns neighbor paths ordered by directional prefetch priority:
    /// `[N+dir, N-dir, N+2*dir, N+3*dir, ...]` (deduplicated, excluding `N`).
    /// Keeps both immediate neighbors ready for quick A<->B swapping while biasing deeper
    /// prefetch slots ahead in the direction of sustained scrubbing!
    pub fn prefetch_neighbors_directional(
        &self,
        ahead: usize,
        dir: i8,
        overflow: bool,
    ) -> Vec<PathBuf> {
        let len = self.items.len();
        let Some(cur) = self.current_index else {
            return Vec::new();
        };
        if len <= 1 || ahead == 0 {
            return Vec::new();
        }
        let step_dir: isize = if dir < 0 { -1 } else { 1 };
        let resolve = |delta: isize| -> Option<usize> {
            if overflow {
                Some((cur as isize + delta).rem_euclid(len as isize) as usize)
            } else {
                let t = cur as isize + delta;
                (t >= 0 && t < len as isize).then_some(t as usize)
            }
        };

        let mut out = Vec::with_capacity(ahead + 1);
        let mut seen = Vec::with_capacity(ahead + 2);
        seen.push(cur);

        let mut push_delta = |delta: isize| {
            if let Some(idx) = resolve(delta)
                && !seen.contains(&idx)
            {
                seen.push(idx);
                out.push(self.items[idx].clone());
            }
        };

        // Always prioritize immediate forward and immediate backward first (for instant A<->B swap).
        push_delta(step_dir);
        push_delta(-step_dir);
        // Then look ahead in the user's travel direction.
        for offset in 2..=ahead {
            push_delta(step_dir * (offset as isize));
        }
        out
    }

    /// Returns neighbor paths ordered strictly by prefetch priority:
    /// `[N+1, N-1, N+2, N-2, ...]` (deduplicated, excluding `N`).
    #[allow(dead_code)]
    pub fn prefetch_neighbors(&self, radius: usize, overflow: bool) -> Vec<PathBuf> {
        let len = self.items.len();
        let Some(cur) = self.current_index else {
            return Vec::new();
        };
        if len <= 1 || radius == 0 {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(radius * 2);
        let mut seen = Vec::with_capacity(radius * 2 + 1);
        seen.push(cur);

        for offset in 1..=radius {
            let fwd = if overflow {
                Some((cur + offset) % len)
            } else {
                cur.checked_add(offset).filter(|&i| i < len)
            };
            if let Some(fwd) = fwd
                && !seen.contains(&fwd)
            {
                seen.push(fwd);
                out.push(self.items[fwd].clone());
            }
            let bwd = if overflow {
                Some((cur + len - (offset % len)) % len)
            } else {
                cur.checked_sub(offset)
            };
            if let Some(bwd) = bwd
                && !seen.contains(&bwd)
            {
                seen.push(bwd);
                out.push(self.items[bwd].clone());
            }
        }
        out
    }
}

/// Re-orders a naturally sorted scan result. Ties keep their natural name order.
/// Date and size need one `stat` per file, so call this off the UI thread for large folders.
pub fn apply_sort_order(items: &mut Vec<PathBuf>, order: SortOrder) {
    if order.key != SortKey::Name {
        let mut keyed: Vec<(u128, PathBuf)> = items
            .drain(..)
            .map(|p| {
                let value = std::fs::metadata(&p).ok().map_or(0, |m| match order.key {
                    SortKey::Size => u128::from(m.len()),
                    _ => m
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map_or(0, |d| d.as_nanos()),
                });
                (value, p)
            })
            .collect();
        if order.descending {
            keyed.sort_by_key(|(v, _)| std::cmp::Reverse(*v));
        } else {
            keyed.sort_by_key(|(v, _)| *v);
        }
        items.extend(keyed.into_iter().map(|(_, p)| p));
    } else if order.descending {
        items.reverse();
    }
}

/// Scans `dir` for supported image/RAW files and sorts them with the pure-Rust natural comparator.
#[cfg_attr(windows, allow(dead_code))]
pub fn scan_folder_natural_portable(dir: &Path) -> Vec<PathBuf> {
    let Ok(read_dir) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries: Vec<(PathBuf, String)> = Vec::new();
    for entry in read_dir.flatten() {
        let path = entry.path();
        if !crate::core::decode::is_supported_extension(&path) {
            continue;
        }
        if let Ok(ft) = entry.file_type()
            && ft.is_dir()
        {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        entries.push((path, name));
    }
    entries.sort_by(|a, b| natural_cmp_fallback(&a.1, &b.1));
    entries.into_iter().map(|(p, _)| p).collect()
}

/// Pure-Rust natural string comparator (used on Linux and in portable unit tests;
/// Windows runtime uses native `StrCmpLogicalW` for exact Explorer parity).
#[cfg_attr(all(windows, not(test)), allow(dead_code))]
pub fn natural_cmp_fallback(a: &str, b: &str) -> std::cmp::Ordering {
    // Names differing only in case still need a fixed order, or it would change between scans.
    natural_cmp_ignore_case(a, b).then_with(|| a.cmp(b))
}

fn natural_cmp_ignore_case(mut a: &str, mut b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    fn split_digits(s: &str) -> (&str, &str) {
        s.split_at(s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len()))
    }
    loop {
        match (a.chars().next(), b.chars().next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(ac), Some(bc)) if ac.is_ascii_digit() && bc.is_ascii_digit() => {
                let ((an, a_rest), (bn, b_rest)) = (split_digits(a), split_digits(b));
                let a_trim = an.trim_start_matches('0');
                let b_trim = bn.trim_start_matches('0');
                let ord = a_trim
                    .len()
                    .cmp(&b_trim.len())
                    .then_with(|| a_trim.cmp(b_trim))
                    .then_with(|| an.len().cmp(&bn.len()));
                if ord != Ordering::Equal {
                    return ord;
                }
                (a, b) = (a_rest, b_rest);
            }
            (Some(ac), Some(bc)) => {
                let ord = ac.to_ascii_lowercase().cmp(&bc.to_ascii_lowercase());
                if ord != Ordering::Equal {
                    return ord;
                }
                (a, b) = (&a[ac.len_utf8()..], &b[bc.len_utf8()..]);
            }
        }
    }
}

/// Replaces the file name with the spelling stored on disk. Windows opens `dsc1.arw` for
/// `DSC1.ARW`, but caches and the folder listing are keyed by the exact path.
#[cfg(windows)]
pub fn with_on_disk_name(path: PathBuf) -> PathBuf {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows::Win32::Storage::FileSystem::{FindClose, FindFirstFileW, WIN32_FIND_DATAW};
    if path.file_name().is_none() {
        return path;
    }
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let mut data = WIN32_FIND_DATAW::default();
    let Ok(find) = (unsafe { FindFirstFileW(windows::core::PCWSTR(wide.as_ptr()), &mut data) })
    else {
        return path;
    };
    unsafe {
        let _ = FindClose(find);
    }
    let len = data.cFileName.iter().position(|&c| c == 0).unwrap_or(data.cFileName.len());
    path.with_file_name(std::ffi::OsString::from_wide(&data.cFileName[..len]))
}

#[cfg(not(windows))]
pub fn with_on_disk_name(path: PathBuf) -> PathBuf {
    path
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural_order_is_total_and_numeric() {
        let mut names = ["img_1.jpg", "IMG_10.jpg", "IMG_1.jpg", "img_02.jpg", "img_2.jpg", "é2"];
        names.sort_by(|a, b| natural_cmp_fallback(a, b));
        assert_eq!(names, ["IMG_1.jpg", "img_1.jpg", "img_2.jpg", "img_02.jpg", "IMG_10.jpg", "é2"]);
    }

    #[cfg(windows)]
    #[test]
    fn on_disk_name_restores_the_real_case() {
        let dir = std::env::temp_dir().join(format!("imgview_case_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("DSC1.ARW"), b"x").unwrap();
        assert_eq!(with_on_disk_name(dir.join("dsc1.arw")), dir.join("DSC1.ARW"));
        assert_eq!(with_on_disk_name(dir.join("missing.arw")), dir.join("missing.arw"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn removing_a_batch_moves_on_to_the_next_kept_image() {
        let img = |i: usize| PathBuf::from(format!("img{i}.jpg"));
        let index_at = |i: usize| {
            let mut idx = FolderIndex::default();
            idx.set_items(PathBuf::from("."), (0..6).map(img).collect(), Some(&img(i)));
            idx
        };
        let set = |v: &[usize]| v.iter().map(|&i| img(i)).collect::<HashSet<_>>();

        // The active image stays: same image, new position.
        let mut idx = index_at(4);
        idx.remove_paths(&set(&[0, 2, 5]));
        assert_eq!(idx.items, [img(1), img(3), img(4)]);
        assert_eq!(idx.all_items, idx.items);
        assert_eq!(idx.current_index, Some(2));

        // The active image goes: the next kept one takes over, or the last at the end.
        assert_eq!(index_at(2).remove_paths(&set(&[1, 2, 3])), Some(img(4)));
        assert_eq!(index_at(5).remove_paths(&set(&[4, 5])), Some(img(3)));
        assert_eq!(index_at(0).remove_paths(&set(&[0, 1, 2, 3, 4, 5])), None);

        // A rescan may already have dropped the files.
        let mut idx = index_at(3);
        idx.remove_paths(&set(&[3]));
        assert_eq!(idx.remove_paths(&set(&[3])), Some(img(4)));
    }

    #[test]
    fn step_wraps_and_neighbors_prioritize_forward_then_backward() {
        let mut idx = FolderIndex::default();
        let items: Vec<PathBuf> = (1..=5).map(|i| PathBuf::from(format!("img{i}.jpg"))).collect();
        idx.set_items(PathBuf::from("."), items, Some(Path::new("img1.jpg")));

        assert_eq!(idx.display_position(), Some((1, 5)));
        let neighbors = idx.prefetch_neighbors(2, true);
        assert_eq!(
            neighbors,
            vec![
                PathBuf::from("img2.jpg"),
                PathBuf::from("img5.jpg"),
                PathBuf::from("img3.jpg"),
                PathBuf::from("img4.jpg"),
            ]
        );

        assert_eq!(idx.step(-1, true), Some(PathBuf::from("img5.jpg")));
        assert_eq!(idx.display_position(), Some((5, 5)));
        assert_eq!(idx.step(1, true), Some(PathBuf::from("img1.jpg")));
    }

    #[test]
    fn directional_prefetch_biases_travel_direction_while_keeping_reverse_neighbor() {
        let mut idx = FolderIndex::default();
        let items: Vec<PathBuf> = (1..=8).map(|i| PathBuf::from(format!("img{i}.cr3"))).collect();
        idx.set_items(PathBuf::from("."), items, Some(Path::new("img4.cr3")));

        // Moving forward: +1, -1, +2, +3
        assert_eq!(
            idx.prefetch_neighbors_directional(3, 1, false),
            vec![
                PathBuf::from("img5.cr3"),
                PathBuf::from("img3.cr3"),
                PathBuf::from("img6.cr3"),
                PathBuf::from("img7.cr3"),
            ]
        );
        // Moving backward: -1, +1, -2, -3
        assert_eq!(
            idx.prefetch_neighbors_directional(3, -1, false),
            vec![
                PathBuf::from("img3.cr3"),
                PathBuf::from("img5.cr3"),
                PathBuf::from("img2.cr3"),
                PathBuf::from("img1.cr3"),
            ]
        );
    }

    #[test]
    fn step_and_neighbors_respect_disabled_overflow() {
        let mut idx = FolderIndex::default();
        let items: Vec<PathBuf> = (1..=5).map(|i| PathBuf::from(format!("img{i}.jpg"))).collect();
        idx.set_items(PathBuf::from("."), items, Some(Path::new("img1.jpg")));

        // At first image: cannot step backward, can step forward, prefetch does not wrap.
        assert!(!idx.can_step(-1, false));
        assert!(idx.can_step(1, false));
        assert_eq!(idx.step(-1, false), None);
        assert_eq!(idx.display_position(), Some((1, 5)));
        assert_eq!(
            idx.prefetch_neighbors(2, false),
            vec![PathBuf::from("img2.jpg"), PathBuf::from("img3.jpg")]
        );

        // Step inward succeeds.
        assert_eq!(idx.step(1, false), Some(PathBuf::from("img2.jpg")));
        assert_eq!(idx.display_position(), Some((2, 5)));
        assert_eq!(idx.step(-1, false), Some(PathBuf::from("img1.jpg")));

        // Jump to last image: cannot step forward, can step backward, prefetch does not wrap.
        idx.set_active_path(Path::new("img5.jpg"));
        assert!(idx.can_step(-1, false));
        assert!(!idx.can_step(1, false));
        assert_eq!(idx.step(1, false), None);
        assert_eq!(idx.display_position(), Some((5, 5)));
        assert_eq!(
            idx.prefetch_neighbors(2, false),
            vec![PathBuf::from("img4.jpg"), PathBuf::from("img3.jpg")]
        );
        assert_eq!(idx.step(-1, false), Some(PathBuf::from("img4.jpg")));
        assert_eq!(idx.display_position(), Some((4, 5)));
    }

    #[test]
    fn single_item_folder_cannot_step_without_overflow() {
        let mut idx = FolderIndex::default();
        idx.set_items(
            PathBuf::from("."),
            vec![PathBuf::from("only.jpg")],
            Some(Path::new("only.jpg")),
        );
        assert!(!idx.can_step(-1, false));
        assert!(!idx.can_step(1, false));
        assert_eq!(idx.step(-1, false), None);
        assert_eq!(idx.step(1, false), None);
        assert_eq!(idx.display_position(), Some((1, 1)));
    }

    #[test]
    fn natural_sort_orders_numbers_logically() {
        let mut names = vec!["img10.jpg", "img2.jpg", "img1.jpg", "IMG20.jpg"];
        names.sort_by(|a, b| natural_cmp_fallback(a, b));
        assert_eq!(names, vec!["img1.jpg", "img2.jpg", "img10.jpg", "IMG20.jpg"]);
    }

    #[test]
    fn large_2000_item_folder_natural_sort_and_prefetch_are_fast() {
        let mut items: Vec<PathBuf> = (0..2000)
            .rev()
            .map(|i| PathBuf::from(format!("DSC_{i}.JPG")))
            .collect();
        items.sort_by(|a, b| {
            natural_cmp_fallback(
                &a.file_name().unwrap().to_string_lossy(),
                &b.file_name().unwrap().to_string_lossy(),
            )
        });
        assert_eq!(items[0], PathBuf::from("DSC_0.JPG"));
        assert_eq!(items[10], PathBuf::from("DSC_10.JPG"));
        assert_eq!(items[1999], PathBuf::from("DSC_1999.JPG"));

        let mut idx = FolderIndex::default();
        idx.set_items(PathBuf::from("."), items, Some(Path::new("DSC_1000.JPG")));
        assert_eq!(idx.display_position(), Some((1001, 2000)));
        assert_eq!(idx.prefetch_neighbors(2, true).len(), 4);
    }

    #[test]
    fn gallery_filter_and_remove_path_work_cleanly() {
        let mut idx = FolderIndex::default();
        let items: Vec<PathBuf> = ["a.cr3", "b.jpg", "c.png", "d.jxl"]
            .into_iter()
            .map(PathBuf::from)
            .collect();
        idx.set_items(PathBuf::from("."), items, Some(Path::new("b.jpg")));

        let mut ratings = HashMap::new();
        ratings.insert(
            PathBuf::from("a.cr3"),
            ImageRatingMeta { rating: 4, pick_label: PICK_ACCEPTED },
        );
        ratings.insert(
            PathBuf::from("b.jpg"),
            ImageRatingMeta { rating: 1, pick_label: PICK_REJECTED },
        );
        ratings.insert(
            PathBuf::from("c.png"),
            ImageRatingMeta { rating: 3, pick_label: 0 },
        );
        ratings.insert(PathBuf::from("d.jxl"), ImageRatingMeta::default());

        // Accepted only
        let mut f = GalleryFilter::default();
        f.toggle(FilterOption::Accepted);
        idx.apply_filter(f, &ratings, Some(Path::new("b.jpg")));
        assert_eq!(idx.items, vec![PathBuf::from("a.cr3")]);
        assert_eq!(idx.current_index, None);

        // Accepted OR Unassigned (hides Rejected)
        f.toggle(FilterOption::Unassigned);
        idx.apply_filter(f, &ratings, Some(Path::new("a.cr3")));
        assert_eq!(
            idx.items,
            vec![PathBuf::from("a.cr3"), PathBuf::from("c.png"), PathBuf::from("d.jxl")]
        );
        assert_eq!(idx.current_index, Some(0));

        // Composable AND across groups: (Accepted OR Unassigned) AND (3★ OR 4★)
        f.toggle(FilterOption::Star3);
        f.toggle(FilterOption::Star4);
        idx.apply_filter(f, &ratings, Some(Path::new("a.cr3")));
        assert_eq!(idx.items, vec![PathBuf::from("a.cr3"), PathBuf::from("c.png")]);

        // Add RAW format filter -> narrows to a.cr3 only
        f.toggle(FilterOption::RawFiles);
        idx.apply_filter(f, &ratings, Some(Path::new("a.cr3")));
        assert_eq!(idx.items, vec![PathBuf::from("a.cr3")]);

        // Unrated + Modern format -> d.jxl
        let mut f2 = GalleryFilter::default();
        f2.toggle(FilterOption::Unrated);
        f2.toggle(FilterOption::ModernFiles);
        idx.apply_filter(f2, &ratings, Some(Path::new("a.cr3")));
        assert_eq!(idx.items, vec![PathBuf::from("d.jxl")]);

        // Reset filter to all, remove a.cr3 -> advances cleanly to b.jpg
        idx.apply_filter(GalleryFilter::default(), &ratings, Some(Path::new("a.cr3")));
        let next = idx.remove_path(Path::new("a.cr3"));
        assert_eq!(next, Some(PathBuf::from("b.jpg")));
        assert_eq!(idx.all_items.len(), 3);
    }

    #[test]
    fn unread_or_unreadable_files_never_match_metadata_filters() {
        let mut idx = FolderIndex::default();
        let items: Vec<PathBuf> = ["known_unrated.jpg", "unread_or_locked.jpg", "rated.jpg"]
            .into_iter()
            .map(PathBuf::from)
            .collect();
        idx.set_items(PathBuf::from("."), items, Some(Path::new("rated.jpg")));

        let mut ratings = HashMap::new();
        ratings.insert(PathBuf::from("known_unrated.jpg"), ImageRatingMeta::default());
        ratings.insert(
            PathBuf::from("rated.jpg"),
            ImageRatingMeta { rating: 5, pick_label: PICK_ACCEPTED },
        );
        // `unread_or_locked.jpg` is intentionally absent from `ratings`.

        let mut unrated = GalleryFilter::default();
        unrated.toggle(FilterOption::Unrated);
        idx.apply_filter(unrated, &ratings, None);
        assert_eq!(idx.items, vec![PathBuf::from("known_unrated.jpg")]);

        let mut unassigned = GalleryFilter::default();
        unassigned.toggle(FilterOption::Unassigned);
        idx.apply_filter(unassigned, &ratings, None);
        assert_eq!(idx.items, vec![PathBuf::from("known_unrated.jpg")]);

        // Format-only filters do not need metadata and still include unread files.
        let mut jpeg_only = GalleryFilter::default();
        jpeg_only.toggle(FilterOption::JpegFiles);
        idx.apply_filter(jpeg_only, &ratings, None);
        assert_eq!(idx.items.len(), 3);
    }

    #[test]
    fn stepping_continues_in_place_after_the_filter_hides_the_current_image() {
        let p = |i: usize| PathBuf::from(format!("img{i}.jpg"));
        let mut idx = FolderIndex::default();
        idx.set_items(PathBuf::from("."), (1..=6).map(p).collect(), Some(&p(4)));
        let mut ratings: HashMap<PathBuf, ImageRatingMeta> =
            (1..=6).map(|i| (p(i), ImageRatingMeta::default())).collect();
        let mut unassigned = GalleryFilter::default();
        unassigned.toggle(FilterOption::Unassigned);
        idx.apply_filter(unassigned, &ratings, Some(&p(4)));
        assert_eq!(idx.current_index, Some(3));

        // Accepting img4 hides it; Right must go to img5 and Left to img3, not back to the start.
        ratings.insert(p(4), ImageRatingMeta { rating: 0, pick_label: PICK_ACCEPTED });
        idx.apply_filter(unassigned, &ratings, Some(&p(4)));
        assert_eq!(idx.current_index, None);
        assert_eq!(idx.clone().step(1, false), Some(p(5)));
        assert_eq!(idx.clone().step(-1, false), Some(p(3)));
        assert_eq!(idx.clone().step(1, true), Some(p(5)));

        // Hiding the last image: no next without overflow, wraps to the first with it.
        idx.set_active_path(&p(6));
        ratings.insert(p(6), ImageRatingMeta { rating: 0, pick_label: PICK_REJECTED });
        idx.apply_filter(unassigned, &ratings, Some(&p(6)));
        assert!(!idx.can_step(1, false));
        assert_eq!(idx.clone().step(1, true), Some(p(1)));
        assert_eq!(idx.clone().step(-1, false), Some(p(5)));
    }

    #[test]
    fn sort_order_by_size_date_and_direction() {
        let dir = std::env::temp_dir().join(format!("imgview_sort_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let t0 = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        for (name, size, age) in [("a.jpg", 30, 2), ("b.jpg", 10, 3), ("c.jpg", 20, 1)] {
            let f = std::fs::File::create(dir.join(name)).unwrap();
            f.set_len(size).unwrap();
            f.set_modified(t0 + std::time::Duration::from_secs(age)).unwrap();
        }
        let sorted = |key, descending| {
            let mut items = scan_folder_natural_portable(&dir);
            apply_sort_order(&mut items, SortOrder { key, descending });
            items
                .iter()
                .map(|p| p.file_stem().unwrap().to_string_lossy().into_owned())
                .collect::<String>()
        };
        assert_eq!(sorted(SortKey::Name, false), "abc");
        assert_eq!(sorted(SortKey::Name, true), "cba");
        assert_eq!(sorted(SortKey::Size, false), "bca");
        assert_eq!(sorted(SortKey::Size, true), "acb");
        assert_eq!(sorted(SortKey::DateModified, true), "bac");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fuzzy_and_quoted_search_queries_work() {
        // Fuzzy subsequence matches
        assert!(matches_search_query("1L3A0550.CR3", "0550"));
        assert!(matches_search_query("1L3A0550.CR3", "50"));
        assert!(matches_search_query("DSC05828.JPG", "DSC5"));
        assert!(matches_search_query("DSC05828.JPG", "dsc58"));
        assert!(matches_search_query("Tropical-Floral.png", ".png"));
        assert!(!matches_search_query("DSC05828.JPG", ".png"));

        // Exact quoted matches
        assert!(matches_search_query("image.png", "\"image.png\""));
        assert!(matches_search_query("my_image.PNG", "\"image.png\""));
        assert!(!matches_search_query("image_2.png", "\"image.png\""));
        assert!(matches_search_query("DSC00910.ARW", "\".ARW\""));
        assert!(!matches_search_query("DSC00910.a_r_w", "\".ARW\""));

        // Unclosed trailing quote works live while typing
        assert!(matches_search_query("DSC05828.JPG", "\"DSC05"));
        assert!(!matches_search_query("DSC00910.ARW", "\"DSC05"));

        // Multi-token AND composition
        assert!(matches_search_query("DSC00910.ARW", "DSC \".arw\""));
        assert!(!matches_search_query("DSC05828.JPG", "DSC \".arw\""));
    }
}

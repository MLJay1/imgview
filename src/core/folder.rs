use crate::core::metadata::{ImageRatingMeta, PICK_ACCEPTED, PICK_REJECTED};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Culling filter applied to the gallery strip and navigation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GalleryFilter {
    #[default]
    All,
    AcceptedOnly,
    Unrejected,
    StarsAtLeast(u8),
}

impl GalleryFilter {
    pub fn next(self) -> Self {
        match self {
            Self::All => Self::AcceptedOnly,
            Self::AcceptedOnly => Self::Unrejected,
            Self::Unrejected => Self::StarsAtLeast(1),
            Self::StarsAtLeast(1) => Self::StarsAtLeast(3),
            Self::StarsAtLeast(3) => Self::StarsAtLeast(5),
            Self::StarsAtLeast(_) => Self::All,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::AcceptedOnly => "Accepted",
            Self::Unrejected => "Unrejected",
            Self::StarsAtLeast(1) => "1★+",
            Self::StarsAtLeast(3) => "3★+",
            Self::StarsAtLeast(5) => "5★",
            Self::StarsAtLeast(_) => "Filtered",
        }
    }

    pub fn matches(self, meta: ImageRatingMeta) -> bool {
        match self {
            Self::All => true,
            Self::AcceptedOnly => meta.pick_label == PICK_ACCEPTED,
            Self::Unrejected => meta.pick_label != PICK_REJECTED,
            Self::StarsAtLeast(min_stars) => meta.rating >= min_stars,
        }
    }
}

/// Manages the naturally sorted image list for the currently active folder,
/// with optional culling filter over `all_items`.
#[derive(Debug, Clone, Default)]
pub struct FolderIndex {
    pub folder: Option<PathBuf>,
    pub all_items: Vec<PathBuf>,
    pub items: Vec<PathBuf>,
    pub filter: GalleryFilter,
    pub current_index: Option<usize>,
}

impl FolderIndex {
    #[cfg(test)]
    pub fn set_items(&mut self, folder: PathBuf, items: Vec<PathBuf>, active_path: Option<&Path>) {
        self.folder = Some(folder);
        self.all_items = items.clone();
        self.items = items;
        self.filter = GalleryFilter::All;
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

    pub fn apply_filter(
        &mut self,
        filter: GalleryFilter,
        ratings: &HashMap<PathBuf, ImageRatingMeta>,
        active_path: Option<&Path>,
    ) {
        self.filter = filter;
        if filter == GalleryFilter::All {
            self.items = self.all_items.clone();
        } else {
            self.items = self
                .all_items
                .iter()
                .filter(|p| filter.matches(ratings.get(*p).copied().unwrap_or_default()))
                .cloned()
                .collect();
        }
        self.current_index = active_path.and_then(|p| self.find_index(p));
    }

    /// Removes `path` from both `all_items` and `items` (e.g. after Recycle Bin delete),
    /// returning the next active path to display (or `None` if no images remain).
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
            .unwrap_or(0)
            .min(self.items.len() - 1);
        self.current_index = Some(next_idx);
        self.items.get(next_idx).cloned()
    }

    pub fn clear(&mut self, folder: PathBuf) {
        self.folder = Some(folder);
        self.all_items.clear();
        self.items.clear();
        self.current_index = None;
    }

    pub fn set_active_path(&mut self, path: &Path) {
        self.current_index = self.find_index(path);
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
        if self.items.is_empty() {
            return false;
        }
        if overflow {
            return true;
        }
        match self.current_index {
            Some(cur) => {
                let target = cur as isize + delta;
                target >= 0 && target < self.items.len() as isize
            }
            None => true,
        }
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
        let len = self.items.len();
        if len == 0 {
            return None;
        }
        let next = if overflow {
            let cur = self.current_index.unwrap_or(0) as isize;
            (cur + delta).rem_euclid(len as isize) as usize
        } else {
            match self.current_index {
                Some(cur) => {
                    let target = cur as isize + delta;
                    if target < 0 || target >= len as isize {
                        return None;
                    }
                    target as usize
                }
                None => {
                    if delta >= 0 {
                        0
                    } else {
                        len - 1
                    }
                }
            }
        };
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
    let mut ai = a.chars().peekable();
    let mut bi = b.chars().peekable();

    loop {
        match (ai.peek(), bi.peek()) {
            (None, None) => return std::cmp::Ordering::Equal,
            (None, Some(_)) => return std::cmp::Ordering::Less,
            (Some(_), None) => return std::cmp::Ordering::Greater,
            (Some(&ac), Some(&bc)) if ac.is_ascii_digit() && bc.is_ascii_digit() => {
                let mut an = String::new();
                while let Some(&c) = ai.peek() {
                    if c.is_ascii_digit() {
                        an.push(c);
                        ai.next();
                    } else {
                        break;
                    }
                }
                let mut bn = String::new();
                while let Some(&c) = bi.peek() {
                    if c.is_ascii_digit() {
                        bn.push(c);
                        bi.next();
                    } else {
                        break;
                    }
                }
                let a_trim = an.trim_start_matches('0');
                let b_trim = bn.trim_start_matches('0');
                let ord = a_trim
                    .len()
                    .cmp(&b_trim.len())
                    .then_with(|| a_trim.cmp(b_trim))
                    .then_with(|| an.len().cmp(&bn.len()));
                if ord != std::cmp::Ordering::Equal {
                    return ord;
                }
            }
            (Some(&ac), Some(&bc)) => {
                let ord = ac.to_ascii_lowercase().cmp(&bc.to_ascii_lowercase());
                if ord != std::cmp::Ordering::Equal {
                    return ord;
                }
                ai.next();
                bi.next();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let items: Vec<PathBuf> = ["a.jpg", "b.jpg", "c.jpg", "d.jpg"]
            .into_iter()
            .map(PathBuf::from)
            .collect();
        idx.set_items(PathBuf::from("."), items, Some(Path::new("b.jpg")));

        let mut ratings = HashMap::new();
        ratings.insert(
            PathBuf::from("a.jpg"),
            ImageRatingMeta { rating: 4, pick_label: PICK_ACCEPTED },
        );
        ratings.insert(
            PathBuf::from("b.jpg"),
            ImageRatingMeta { rating: 1, pick_label: PICK_REJECTED },
        );
        ratings.insert(
            PathBuf::from("c.jpg"),
            ImageRatingMeta { rating: 3, pick_label: 0 },
        );

        idx.apply_filter(GalleryFilter::AcceptedOnly, &ratings, Some(Path::new("b.jpg")));
        assert_eq!(idx.items, vec![PathBuf::from("a.jpg")]);
        assert_eq!(idx.current_index, None);

        idx.apply_filter(GalleryFilter::Unrejected, &ratings, Some(Path::new("a.jpg")));
        assert_eq!(
            idx.items,
            vec![PathBuf::from("a.jpg"), PathBuf::from("c.jpg"), PathBuf::from("d.jpg")]
        );
        assert_eq!(idx.current_index, Some(0));

        idx.apply_filter(GalleryFilter::StarsAtLeast(3), &ratings, Some(Path::new("a.jpg")));
        assert_eq!(idx.items, vec![PathBuf::from("a.jpg"), PathBuf::from("c.jpg")]);

        // Removing a.jpg advances cleanly to c.jpg
        let next = idx.remove_path(Path::new("a.jpg"));
        assert_eq!(next, Some(PathBuf::from("c.jpg")));
        assert_eq!(idx.items, vec![PathBuf::from("c.jpg")]);
        assert_eq!(idx.all_items.len(), 3);
    }
}

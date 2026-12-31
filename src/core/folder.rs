use crate::core::catalog::{choose_nested, has_chosen_tags, short_hash};
use crate::core::config::{AppConfig, DateHeadings, SortKey, SortOrder};
use crate::core::dates::{self, Days, Section};
use crate::core::decode::{is_jpeg_extension, is_raw_extension};
use crate::core::duplicates::DuplicateView;
use crate::core::bursts::Stacks;
use crate::core::pairs::{combine_pairs, find_pairs};
use crate::core::metadata::{ImageRatingMeta, PICK_ACCEPTED, PICK_REJECTED};
use crate::core::tags::{tag_leaf, ColorLabel};
use crate::core::video::{is_listed, is_video};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

/// Individual checkable options in the multi-select gallery filter dropdown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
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
    /// Colour label: 0 is no label, `n` is `ColorLabel::ASSIGNABLE[n - 1]`.
    Label(u8),
    // File format category
    RawFiles,
    JpegFiles,
    PngFiles,
    ModernFiles,
    OtherFiles,
    Videos,
}

impl FilterOption {
    /// One option of each group has to apply, if any of it is checked.
    const GROUPS: [std::ops::Range<usize>; 4] = [0..3, 3..9, 9..15, 15..21];

    /// Everything but the tags, which are picked by name.
    pub const ALL: [Self; 21] = [
        Self::Accepted,
        Self::Rejected,
        Self::Unassigned,
        Self::Unrated,
        Self::Star1,
        Self::Star2,
        Self::Star3,
        Self::Star4,
        Self::Star5,
        Self::Label(0),
        Self::Label(1),
        Self::Label(2),
        Self::Label(3),
        Self::Label(4),
        Self::Label(5),
        Self::RawFiles,
        Self::JpegFiles,
        Self::PngFiles,
        Self::ModernFiles,
        Self::OtherFiles,
        Self::Videos,
    ];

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
            Self::Label(1) => "Red",
            Self::Label(2) => "Yellow",
            Self::Label(3) => "Green",
            Self::Label(4) => "Blue",
            Self::Label(5) => "Purple",
            Self::Label(_) => "No label",
            Self::RawFiles => "RAW files",
            Self::JpegFiles => "JPEG",
            Self::PngFiles => "PNG / APNG",
            Self::ModernFiles => "Modern (WebP / JXL / AVIF / HEIC)",
            Self::OtherFiles => "Other (GIF / TIFF / PSD / …)",
            Self::Videos => "Videos",
        }
    }

    fn is_file_type(self) -> bool {
        FilterOption::ALL[Self::GROUPS[3].clone()].contains(&self)
    }

    fn applies(self, path: &Path, meta: &ImageRatingMeta) -> bool {
        let is_one_of = |types: &[&str]| {
            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or_default();
            types.iter().any(|t| t.eq_ignore_ascii_case(ext))
        };
        match self {
            Self::Accepted => meta.pick_label == PICK_ACCEPTED,
            Self::Rejected => meta.pick_label == PICK_REJECTED,
            Self::Unassigned => meta.format_flag().is_none(),
            Self::Unrated => meta.rating == 0,
            Self::Star1 => meta.rating == 1,
            Self::Star2 => meta.rating == 2,
            Self::Star3 => meta.rating == 3,
            Self::Star4 => meta.rating == 4,
            Self::Star5 => meta.rating == 5,
            Self::Label(0) => meta.color.is_none(),
            Self::Label(n) => ColorLabel::ASSIGNABLE.get(usize::from(n) - 1) == Some(&meta.color),
            Self::RawFiles => is_raw_extension(path),
            Self::JpegFiles => is_jpeg_extension(path),
            Self::PngFiles => is_one_of(&["png", "apng"]),
            Self::ModernFiles => is_one_of(&["webp", "jxl", "avif", "heic", "heif", "hif"]),
            Self::Videos => is_video(path),
            Self::OtherFiles => {
                let named = [Self::RawFiles, Self::JpegFiles, Self::PngFiles, Self::ModernFiles, Self::Videos];
                !named.iter().any(|o| o.applies(path, meta))
            }
        }
    }
}

/// Composable multi-select gallery filter.
/// Options within a group (Flag, Rating, Label, Tags, Format) combine with OR; active groups
/// combine with AND. Nothing that is excluded is shown.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GalleryFilter {
    pub accepted: bool,
    pub rejected: bool,
    pub unassigned: bool,
    pub unrated: bool,
    pub stars: [bool; 5],
    pub labels: [bool; 6],
    /// Includes images carrying a tag below one of these.
    pub tags: Vec<String>,
    /// Images need all of the tags. Only with two or more of them.
    pub all_tags: bool,
    pub not: Vec<FilterOption>,
    pub not_tags: Vec<String>,
    pub raw_files: bool,
    pub jpeg_files: bool,
    pub png_files: bool,
    pub modern_files: bool,
    pub other_files: bool,
    pub videos: bool,
}

impl GalleryFilter {
    pub fn has_flag_filter(&self) -> bool {
        self.accepted || self.rejected || self.unassigned
    }

    pub fn has_rating_filter(&self) -> bool {
        self.unrated || self.stars.iter().any(|&s| s)
    }

    pub fn has_format_filter(&self) -> bool {
        self.raw_files
            || self.jpeg_files
            || self.png_files
            || self.modern_files
            || self.other_files
            || self.videos
    }

    fn has_label_filter(&self) -> bool {
        self.labels.contains(&true)
    }

    pub fn is_active(&self) -> bool {
        self.needs_metadata() || self.has_format_filter() || !self.not.is_empty()
    }

    pub fn needs_metadata(&self) -> bool {
        self.has_flag_filter()
            || self.has_rating_filter()
            || self.has_label_filter()
            || !self.tags.is_empty()
            || !self.not_tags.is_empty()
            || self.not.iter().any(|o| !o.is_file_type())
    }

    /// Whether anything is included or excluded in the filter menu.
    pub fn has_options(&self) -> bool {
        !self.not.is_empty() || self.options().next().is_some()
    }

    /// What is checked in the filter menu.
    pub fn options(&self) -> impl Iterator<Item = FilterOption> + '_ {
        FilterOption::ALL.into_iter().filter(|&o| self.is_checked(o))
    }

    /// Includes a tag, or takes back that it is included or excluded.
    pub fn toggle_tag(&mut self, tag: &str) {
        self.choose_tag(tag, false);
    }

    /// Includes or excludes a tag, or takes that back.
    pub fn choose_tag(&mut self, tag: &str, exclude: bool) {
        choose_nested(&mut self.tags, &mut self.not_tags, tag, exclude);
        self.all_tags &= self.tags.len() > 1;
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Unchecks everything in the filter menu. Tags are chosen elsewhere and stay.
    pub fn clear_options(&mut self) {
        let Self { tags, all_tags, not_tags, .. } = std::mem::take(self);
        *self = Self { tags, all_tags, not_tags, ..Self::default() };
    }

    /// What is chosen under *Browse*.
    pub fn clear_tags_and_labels(&mut self) {
        self.tags.clear();
        self.not_tags.clear();
        self.all_tags = false;
        self.labels = Default::default();
        self.not.retain(|o| !matches!(o, FilterOption::Label(_)));
    }

    pub fn has_tags_or_labels(&self) -> bool {
        let is_label_excluded = self.not.iter().any(|o| matches!(o, FilterOption::Label(_)));
        !self.tags.is_empty() || !self.not_tags.is_empty() || self.has_label_filter() || is_label_excluded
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
            FilterOption::Label(n) => self.labels[usize::from(n.min(5))],
            FilterOption::RawFiles => self.raw_files,
            FilterOption::JpegFiles => self.jpeg_files,
            FilterOption::PngFiles => self.png_files,
            FilterOption::ModernFiles => self.modern_files,
            FilterOption::OtherFiles => self.other_files,
            FilterOption::Videos => self.videos,
        }
    }

    fn slot(&mut self, opt: FilterOption) -> &mut bool {
        match opt {
            FilterOption::Accepted => &mut self.accepted,
            FilterOption::Rejected => &mut self.rejected,
            FilterOption::Unassigned => &mut self.unassigned,
            FilterOption::Unrated => &mut self.unrated,
            FilterOption::Star1 => &mut self.stars[0],
            FilterOption::Star2 => &mut self.stars[1],
            FilterOption::Star3 => &mut self.stars[2],
            FilterOption::Star4 => &mut self.stars[3],
            FilterOption::Star5 => &mut self.stars[4],
            FilterOption::Label(n) => &mut self.labels[usize::from(n.min(5))],
            FilterOption::RawFiles => &mut self.raw_files,
            FilterOption::JpegFiles => &mut self.jpeg_files,
            FilterOption::PngFiles => &mut self.png_files,
            FilterOption::ModernFiles => &mut self.modern_files,
            FilterOption::OtherFiles => &mut self.other_files,
            FilterOption::Videos => &mut self.videos,
        }
    }

    /// Includes an option, or takes back that it is included or excluded.
    pub fn toggle(&mut self, opt: FilterOption) {
        self.choose(opt, false);
    }

    /// Includes or excludes an option, or takes that back.
    pub fn choose(&mut self, opt: FilterOption, exclude: bool) {
        if self.not.contains(&opt) {
            self.not.retain(|o| *o != opt);
        } else if exclude {
            *self.slot(opt) = false;
            self.not.push(opt);
        } else {
            let slot = self.slot(opt);
            *slot = !*slot;
        }
    }

    /// Whether everything that is included applies.
    fn includes(&self, path: &Path, meta: &ImageRatingMeta) -> bool {
        FilterOption::GROUPS.into_iter().all(|group| {
            let mut checked = FilterOption::ALL[group].iter().filter(|o| self.is_checked(**o)).peekable();
            checked.peek().is_none() || checked.any(|o| o.applies(path, meta))
        }) && has_chosen_tags(&self.tags, self.all_tags, &meta.tags)
    }

    fn excludes(&self, path: &Path, meta: &ImageRatingMeta) -> bool {
        self.not.iter().any(|o| o.applies(path, meta)) || self.not_tags.iter().any(|t| meta.tags.is_under(t))
    }

    pub fn summary_label(&self) -> String {
        let name = |opt: FilterOption| match opt {
            FilterOption::RawFiles => "RAW",
            FilterOption::PngFiles => "PNG",
            FilterOption::ModernFiles => "Modern",
            FilterOption::OtherFiles => "Other",
            _ => opt.label(),
        };
        let mut parts: Vec<String> = self.options().map(|o| name(o).to_string()).collect();
        parts.extend(self.tags.iter().map(|t| tag_leaf(t).to_string()));
        parts.extend(self.not.iter().map(|o| not_label(name(*o))));
        parts.extend(self.not_tags.iter().map(|t| not_label(tag_leaf(t))));
        if parts.is_empty() {
            "All".to_string()
        } else if parts.len() <= 3 {
            parts.join(", ")
        } else {
            format!("{}, +{} more", parts[..2].join(", "), parts.len() - 2)
        }
    }
}

/// How something that is excluded is called.
pub fn not_label(name: &str) -> String {
    format!("Not {name}")
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SearchToken {
    Exact(String),
    Fuzzy(String),
    /// `#owl`: part of a tag instead of the file name.
    Tag(String),
}

impl SearchToken {
    /// Both texts are lower-case; an image whose tags are not known yet (`None`) matches no tag.
    fn matches(&self, file_name: &str, tags: Option<&str>) -> bool {
        match self {
            Self::Exact(s) => file_name.contains(s.as_str()),
            Self::Fuzzy(s) => fuzzy_subsequence_match(file_name, s),
            Self::Tag(s) => tags.is_some_and(|t| t.contains(s.as_str())),
        }
    }
}

/// The words of a search.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct SearchWords {
    /// All of them have to match,
    wanted: Vec<SearchToken>,
    /// and none of these, written with a `-` before them.
    unwanted: Vec<SearchToken>,
}

impl SearchWords {
    fn is_empty(&self) -> bool {
        self.wanted.is_empty() && self.unwanted.is_empty()
    }

    fn has_tags(&self) -> bool {
        self.wanted.iter().chain(&self.unwanted).any(|t| matches!(t, SearchToken::Tag(_)))
    }
}

fn parse_search(query: &str) -> SearchWords {
    let mut words = SearchWords::default();
    let mut chars = query.chars().peekable();
    while let Some(&ch) = chars.peek() {
        if ch.is_whitespace() {
            chars.next();
            continue;
        }
        let is_unwanted = ch == '-';
        if is_unwanted {
            chars.next();
        }
        let mut buf = String::new();
        let token = if chars.peek() == Some(&'"') {
            chars.next();
            buf.extend(chars.by_ref().take_while(|c| *c != '"'));
            SearchToken::Exact(buf.to_lowercase())
        } else {
            while let Some(c) = chars.next_if(|c| !c.is_whitespace() && *c != '"') {
                buf.push(c);
            }
            let lower = buf.to_lowercase();
            match lower.strip_prefix('#') {
                Some(tag) => SearchToken::Tag(tag.to_string()),
                // Letters that are only somewhere in the name would hide far too much.
                None if is_unwanted => SearchToken::Exact(lower),
                None => SearchToken::Fuzzy(lower),
            }
        };
        let (SearchToken::Exact(text) | SearchToken::Fuzzy(text) | SearchToken::Tag(text)) = &token;
        if !text.is_empty() {
            if is_unwanted { &mut words.unwanted } else { &mut words.wanted }.push(token);
        }
    }
    words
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
/// - Space-separated tokens combine with AND; `-word` must not be in the name.
#[cfg(test)]
pub fn matches_search_query(filename: &str, query: &str) -> bool {
    let words = parse_search(query);
    let hay = filename.to_lowercase();
    words.wanted.iter().all(|t| t.matches(&hay, None)) && !words.unwanted.iter().any(|t| t.matches(&hay, None))
}

/// Files, and what can be told from their names. That is found out once and forgotten with the
/// first change to the list.
#[derive(Debug, Clone, Default)]
pub struct FileList {
    files: Vec<PathBuf>,
    pairs: OnceLock<Arc<[(usize, usize)]>>,
    videos: OnceLock<usize>,
}

impl FileList {
    /// Places of the RAW+JPEG pairs; see `find_pairs`.
    fn pairs(&self) -> &[(usize, usize)] {
        self.pairs.get_or_init(|| find_pairs(&self.files).into())
    }

    pub fn videos(&self) -> usize {
        *self.videos.get_or_init(|| self.files.iter().filter(|p| is_video(p)).count())
    }
}

impl Deref for FileList {
    type Target = Vec<PathBuf>;

    fn deref(&self) -> &Vec<PathBuf> {
        &self.files
    }
}

impl DerefMut for FileList {
    fn deref_mut(&mut self) -> &mut Vec<PathBuf> {
        self.pairs.take();
        self.videos.take();
        &mut self.files
    }
}

impl From<Vec<PathBuf>> for FileList {
    fn from(files: Vec<PathBuf>) -> Self {
        Self { files, ..Default::default() }
    }
}

impl FromIterator<PathBuf> for FileList {
    fn from_iter<I: IntoIterator<Item = PathBuf>>(files: I) -> Self {
        files.into_iter().collect::<Vec<_>>().into()
    }
}

impl<'a> IntoIterator for &'a FileList {
    type Item = &'a PathBuf;
    type IntoIter = std::slice::Iter<'a, PathBuf>;

    fn into_iter(self) -> Self::IntoIter {
        self.files.iter()
    }
}

#[cfg(test)]
impl<T> PartialEq<T> for FileList
where
    Vec<PathBuf>: PartialEq<T>,
{
    fn eq(&self, other: &T) -> bool {
        self.files == *other
    }
}

/// Manages the naturally sorted image list for the currently active folder,
/// with optional composable culling/format filter + live search query over `all_items`.
#[derive(Debug, Clone, Default)]
pub struct FolderIndex {
    pub folder: Option<PathBuf>,
    pub all_items: FileList,
    pub items: FileList,
    pub filter: GalleryFilter,
    pub search_query: String,
    /// Show RAW+JPEG pairs as one image.
    pub stack_pairs: bool,
    /// Sort `items` by stars; `true` for the highest first. `all_items` are by name then.
    pub by_rating: Option<bool>,
    pub headings: DateHeadings,
    /// The dates the images are sorted by, if they are.
    pub days: Days,
    /// Where a new date begins in `items`.
    pub sections: Arc<[Section]>,
    /// Shown file -> its hidden partner (see `core::pairs`).
    pub pairs: HashMap<PathBuf, PathBuf>,
    /// Bursts shown as one image; only in the library.
    pub stacks: Stacks,
    /// Set while a grid is open. A single image is viewed without the videos next to it.
    pub show_videos: bool,
    /// Videos in `all_items` that are left out because of that.
    pub hidden_videos: usize,
    /// Auto-hide rejected photos (synced from `AppCore` before rebuilding).
    pub hide_rejected: bool,
    /// Paths kept visible during the 3-second grace period.
    pub keep_rejected: HashSet<PathBuf>,
    /// Rejected items currently hidden by auto-hide.
    pub hidden_rejected: usize,
    /// Exact set of hidden rejected paths so `remove_paths` keeps `hidden_rejected` accurate.
    hidden_rejected_set: HashSet<PathBuf>,
    /// Rejected items currently visible (e.g. during temporary Show Rejected or grace period).
    pub visible_rejected: usize,
    /// Only show these, in groups.
    pub duplicates: Option<DuplicateView>,
    pub current_index: Option<usize>,
    /// While the active image is not part of `items` (e.g. it was just rated and the filter now
    /// hides it), the slot in `items` it would occupy, so stepping continues from there.
    resume_index: usize,
}

impl FolderIndex {
    #[cfg(test)]
    pub fn set_items(&mut self, folder: PathBuf, items: Vec<PathBuf>, active_path: Option<&Path>) {
        self.folder = Some(folder);
        self.all_items = items.clone().into();
        self.items = items.into();
        self.filter = GalleryFilter::default();
        self.search_query.clear();
        self.current_index = active_path.and_then(|p| self.find_index(p));
    }

    pub fn set_items_with_filter(
        &mut self,
        folder: PathBuf,
        (all_items, days): (Vec<PathBuf>, Days),
        filter: GalleryFilter,
        ratings: &HashMap<PathBuf, ImageRatingMeta>,
        active_path: Option<&Path>,
    ) {
        self.folder = Some(folder);
        self.all_items = all_items.into();
        self.days = days;
        self.apply_filter(filter, ratings, active_path);
    }

    pub fn has_active_filter_or_search(&self) -> bool {
        self.filter.is_active()
            || !self.search_query.trim().is_empty()
            || self.duplicates.is_some()
    }

    /// Whether the visible list depends on what is stored in the files.
    pub fn needs_metadata(&self) -> bool {
        self.filter.needs_metadata()
            || (self.search_query.contains('#')
                && parse_search(&self.search_query).has_tags())
    }

    /// Whether the ratings of all images are of use, even if none is left out because of them.
    pub fn wants_ratings(&self) -> bool {
        self.needs_metadata() || self.by_rating.is_some()
    }

    /// Takes over the settings the list depends on. It has to be rebuilt afterwards.
    pub fn follow_config(&mut self, config: &AppConfig) {
        self.stack_pairs = config.stack_pairs;
        self.by_rating = (config.sort_key == SortKey::Rating).then_some(config.sort_descending);
        self.headings = config.date_headings;
    }

    fn update_sections(&mut self) {
        let by_date = self.by_rating.is_none() && self.duplicates.is_none() && !self.days.is_empty();
        let headings = if by_date { self.headings } else { DateHeadings::Off };
        let days = self.items.iter().map(|p| self.days.get(&short_hash(p)).copied().unwrap_or(0));
        self.sections = dates::sections(days, headings).into();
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
        let words = parse_search(&self.search_query);
        let has_filter = self.filter.is_active();
        let needs_meta = self.needs_metadata();
        let all = &self.all_items;
        let pairs = if self.stack_pairs {
            combine_pairs(all, all.pairs(), ratings, needs_meta, active_path)
        } else {
            Vec::new()
        };
        // By place in the list: hashing the paths of a big library takes longer than all the rest.
        let mut hidden = vec![false; all.len()];
        let mut partners: Vec<Option<&PathBuf>> = vec![None; if pairs.is_empty() { 0 } else { all.len() }];
        for &(shown, behind) in &pairs {
            hidden[behind] = true;
            partners[shown] = Some(&all[behind]);
        }
        self.hidden_videos = 0;
        if !self.show_videos && all.videos() > 0 {
            for (hidden, _) in hidden.iter_mut().zip(all.iter()).filter(|(_, p)| is_video(p)) {
                *hidden = true;
            }
            self.hidden_videos = all.videos();
        }
        self.hidden_rejected = 0;
        self.hidden_rejected_set.clear();
        self.visible_rejected = 0;
        if self.hide_rejected {
            let active_key = active_path.map(crate::core::albums::path_key);
            let keep_keys: HashSet<String> = self
                .keep_rejected
                .iter()
                .map(|p| crate::core::albums::path_key(p))
                .collect();
            for (i, p) in all.iter().enumerate() {
                if hidden[i] {
                    continue;
                }
                // Not known is not rejected: unread files stay visible.
                if ratings.get(p).is_some_and(|m| m.pick_label == PICK_REJECTED) {
                    let key = crate::core::albums::path_key(p);
                    let partner_kept = partners
                        .get(i)
                        .copied()
                        .flatten()
                        .is_some_and(|partner| keep_keys.contains(&crate::core::albums::path_key(partner)));
                    let kept = active_key.as_deref() == Some(key.as_str())
                        || keep_keys.contains(&key)
                        || partner_kept;
                    if !kept {
                        hidden[i] = true;
                        self.hidden_rejected_set.insert(p.clone());
                    }
                }
            }
            self.hidden_rejected = self.hidden_rejected_set.len();
        }
        let visible = all.iter().enumerate().filter(|(i, _)| !hidden[*i]);
        if !has_filter && words.is_empty() {
            self.items = visible.map(|(_, p)| p.clone()).collect();
        } else {
            let unread = ImageRatingMeta::default();
            self.items = visible
                .filter(|(i, p)| {
                    // Never guess "unrated/unassigned" for unread or unreadable files: a locked
                    // 5-star photo could otherwise appear under "Unrated" and get batch-deleted.
                    let meta = match ratings.get(*p) {
                        Some(meta) => meta,
                        None if needs_meta => return false,
                        None => &unread,
                    };
                    let tags = words.has_tags().then(|| meta.tags.join("\n").to_lowercase());
                    let name = |p: &Path| {
                        let name = p.file_name().filter(|_| !words.is_empty()).unwrap_or_default();
                        name.to_string_lossy().to_lowercase()
                    };
                    let is_wanted = |p: &Path| {
                        self.filter.includes(p, meta) && {
                            let name = name(p);
                            words.wanted.iter().all(|t| t.matches(&name, tags.as_deref()))
                        }
                    };
                    let is_unwanted = |p: &Path| {
                        self.filter.excludes(p, meta) || !words.unwanted.is_empty() && {
                            let name = name(p);
                            words.unwanted.iter().any(|t| t.matches(&name, tags.as_deref()))
                        }
                    };
                    // A pair is found by the type and name of either file, but only by the rating
                    // of the one that is shown.
                    let pair = || [Some(p.as_path()), partners.get(*i).copied().flatten().map(PathBuf::as_path)];
                    pair().into_iter().flatten().any(is_wanted) && !pair().into_iter().flatten().any(is_unwanted)
                })
                .map(|(_, p)| p.clone())
                .collect();
        }
        self.pairs = pairs.iter().map(|&(shown, behind)| (all[shown].clone(), all[behind].clone())).collect();
        if let Some(highest_first) = self.by_rating {
            self.items.sort_by_cached_key(|p| {
                let stars = ratings.get(p).map_or(0, |m| m.rating.min(5));
                if highest_first { 5 - stars } else { stars }
            });
        }
        self.show_duplicates_only();
        self.stack_bursts(ratings, active_path);
        self.visible_rejected = self
            .items
            .iter()
            .filter(|p| ratings.get(*p).is_some_and(|m| m.pick_label == PICK_REJECTED))
            .count();
        self.update_sections();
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
        if self.by_rating.is_some() {
            return None;
        }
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

    /// Removes many files at once (one pass, however large the batch). Returns the image to show
    /// instead if the active one was among them, or `None` if no images remain.
    pub fn remove_paths(&mut self, removed: &HashSet<PathBuf>) -> Option<PathBuf> {
        #[cfg(windows)]
        let removed_lower: HashSet<String> =
            removed.iter().map(|p| p.to_string_lossy().to_lowercase()).collect();
        // The whole path, not just the name: by the time a batch has finished, the list may show
        // another folder with files of the same names.
        #[cfg(windows)]
        let is_removed = |p: &PathBuf| -> bool {
            removed.contains(p) || removed_lower.contains(&p.to_string_lossy().to_lowercase())
        };
        #[cfg(not(windows))]
        let is_removed = |p: &PathBuf| -> bool { removed.contains(p) };

        self.stacks.drop_removed(&mut self.items, is_removed);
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
        if self.hidden_videos > 0 {
            self.hidden_videos = self.all_items.videos();
        }
        if !self.hidden_rejected_set.is_empty() {
            self.hidden_rejected_set.retain(|p| !is_removed(p));
            self.hidden_rejected = self.hidden_rejected_set.len();
        }
        self.pairs.retain(|shown, hidden| !is_removed(shown) && !is_removed(hidden));
        self.update_sections();
        self.resume_index = kept_before;
        self.current_index = current_kept.then_some(kept_before);
        let (before, after) = self.items.split_at(kept_before.min(self.items.len()));
        let mut others = after.iter().chain(before.iter().rev());
        others.find(|p| !is_video(p)).cloned()
    }

    pub fn clear(&mut self, folder: PathBuf) {
        self.folder = Some(folder);
        self.all_items.clear();
        self.items.clear();
        self.pairs.clear();
        self.stacks = Stacks::default();
        self.days.clear();
        self.sections = Arc::default();
        self.duplicates = None;
        self.hidden_videos = 0;
        self.hidden_rejected = 0;
        self.hidden_rejected_set.clear();
        self.visible_rejected = 0;
        self.current_index = None;
        self.resume_index = 0;
    }

    pub fn set_active_path(&mut self, path: &Path) {
        self.current_index = self.find_index(path);
        if self.current_index.is_none()
            && let Some(shown) = self.pairs.iter().find(|(_, h)| *h == path).map(|(s, _)| s.clone())
            && let Some(slot) = self.items.iter().position(|p| *p == shown)
        {
            // The hidden half of a pair was opened: it takes the place of the other one.
            self.pairs.remove(&shown);
            self.pairs.insert(path.to_path_buf(), shown);
            self.items[slot] = path.to_path_buf();
            self.current_index = Some(slot);
        }
        if self.current_index.is_none()
            && let Some(shown) = self.stacks.bring_to_front(path)
            && let Some(slot) = self.items.iter().position(|p| *p == shown)
        {
            self.items[slot] = path.to_path_buf();
            self.current_index = Some(slot);
        }
        if self.current_index.is_none() {
            self.resume_index = self.insertion_index(path).unwrap_or(0);
        }
    }

    pub fn find_index(&self, path: &Path) -> Option<usize> {
        // Stepping through the images has set this already.
        if let Some(cur) = self.current_index.filter(|&i| self.items.get(i).is_some_and(|p| p == path)) {
            return Some(cur);
        }
        if let Some(exact) = self.items.iter().position(|p| p == path) {
            return Some(exact);
        }
        // Explorer and RustyFiles may spell the path in another case. The folder counts too: the
        // library shows files of the same name from several folders.
        #[cfg(windows)]
        {
            let target = path.to_string_lossy().to_lowercase();
            return self.items.iter().position(|p| {
                p.as_os_str().len() == path.as_os_str().len()
                    && p.to_string_lossy().to_lowercase() == target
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

fn sort_by_keys<K: Ord>(keyed: &mut [(K, PathBuf)], descending: bool) {
    if descending {
        keyed.sort_by(|a, b| b.0.cmp(&a.0));
    } else {
        keyed.sort_by(|a, b| a.0.cmp(&b.0));
    }
}

/// Sorts the images of a folder, which are in natural order, and passes them on together with the
/// dates if they are by date. Reading when they were taken may need a while; until then there is a
/// first result by file date. Call this off the UI thread.
pub fn sort_scanned(
    mut items: Vec<PathBuf>,
    order: SortOrder,
    mut send: impl FnMut(Vec<PathBuf>, Days),
) {
    let by_date = |paths: Vec<PathBuf>, dates: &[String]| {
        let mut keyed: Vec<(&String, PathBuf)> = dates.iter().zip(paths).collect();
        sort_by_keys(&mut keyed, order.descending);
        let days = keyed.iter().map(|(d, p)| (short_hash(p), dates::day_number(d))).collect();
        (keyed.into_iter().map(|(_, p)| p).collect(), days)
    };
    match order.key {
        SortKey::DateTaken => {
            let dates = dates::dates_taken(&items, |known| {
                let (items, days) = by_date(items.clone(), known);
                send(items, days);
            });
            let (items, days) = by_date(items, &dates);
            send(items, days);
        }
        SortKey::DateModified => {
            let keys = apply_sort_order(&mut items, order);
            let day = |nanos: &u128| dates::day_number(&dates::file_date(*nanos));
            let days = items.iter().zip(&keys).map(|(p, k)| (short_hash(p), day(k))).collect();
            send(items, days);
        }
        SortKey::Name | SortKey::Size | SortKey::Rating => {
            apply_sort_order(&mut items, order);
            send(items, Days::new());
        }
    }
}

/// Re-orders a naturally sorted scan result and returns the date or size of each file. Ties keep
/// their natural name order. Date and size need one `stat` per file, so call this off the UI thread
/// for large folders. No file is opened: the file date stands in for the date taken, and sorting by
/// rating is left to `FolderIndex`.
pub fn apply_sort_order(items: &mut Vec<PathBuf>, order: SortOrder) -> Vec<u128> {
    if matches!(order.key, SortKey::DateTaken | SortKey::DateModified | SortKey::Size) {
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
        sort_by_keys(&mut keyed, order.descending);
        let (keys, sorted) = keyed.into_iter().unzip();
        *items = sorted;
        return keys;
    }
    if order.key == SortKey::Name && order.descending {
        items.reverse();
    }
    Vec::new()
}

/// Scans `dir` for supported image/RAW files (and videos if wanted) and sorts them with the pure-Rust natural comparator.
#[cfg_attr(windows, allow(dead_code))]
pub fn scan_folder_natural_portable(dir: &Path, videos: bool) -> Vec<PathBuf> {
    let Ok(read_dir) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries: Vec<(PathBuf, String)> = Vec::new();
    for entry in read_dir.flatten() {
        let path = entry.path();
        if !is_listed(&path, videos) {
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

/// Strips Windows verbatim prefixes (`\\?\` / `\\?\UNC\`) that Win32 shell APIs and external
/// file managers do not accept.
#[cfg(windows)]
pub fn strip_verbatim_prefix(path: &Path) -> String {
    let s = path.to_string_lossy();
    if let Some(stripped) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{stripped}")
    } else if let Some(stripped) = s.strip_prefix(r"\\?\") {
        stripped.to_string()
    } else {
        s.into_owned()
    }
}

/// First image of `dir` in the user's sort order (for opening a folder instead of a file).
pub fn first_image_in_folder(
    dir: &Path,
    order: SortOrder,
    scan: fn(&Path, bool) -> Vec<PathBuf>,
) -> Option<PathBuf> {
    let mut items = scan(dir, false);
    apply_sort_order(&mut items, order);
    items.into_iter().next()
}

/// What a folder watcher has seen since its last report.
#[derive(Default)]
pub struct PendingChanges {
    files: BTreeSet<PathBuf>,
    /// The system dropped some names, so the whole folder has to be read again.
    incomplete: bool,
}

impl PendingChanges {
    pub fn add(&mut self, file: PathBuf) {
        self.files.insert(file);
    }

    pub fn lost_some(&mut self) {
        self.incomplete = true;
    }

    /// Hands over the changed files. An empty list stands for "read the folder again".
    pub fn report(&mut self, on_change: impl Fn(Vec<PathBuf>)) {
        if std::mem::take(&mut self.incomplete) {
            on_change(Vec::new());
        }
        if !self.files.is_empty() {
            on_change(std::mem::take(&mut self.files).into_iter().collect());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lost_names_cause_a_rescan_even_beside_known_ones() {
        let seen = std::cell::RefCell::new(Vec::new());
        let mut pending = PendingChanges::default();
        pending.add("a.xmp".into());
        pending.lost_some();
        pending.report(|files| seen.borrow_mut().push(files));
        assert_eq!(*seen.borrow(), [vec![], vec![PathBuf::from("a.xmp")]]);
        pending.report(|_| panic!("already reported"));
    }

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
    fn sorting_by_rating_and_date_taken() {
        let p = |name: &str| PathBuf::from(name);
        let config = |sort_key, sort_descending| AppConfig { sort_key, sort_descending, ..Default::default() };
        let names = |idx: &FolderIndex| -> String {
            idx.items.iter().map(|p| p.file_stem().unwrap().to_string_lossy()).collect()
        };
        let mut ratings: HashMap<PathBuf, ImageRatingMeta> = HashMap::new();
        for (name, rating) in [("b.jpg", 5), ("c.jpg", 2), ("d.jpg", 5)] {
            ratings.insert(p(name), ImageRatingMeta { rating, ..Default::default() });
        }
        let mut idx = FolderIndex::new(&config(SortKey::Rating, true));
        idx.all_items = ["a.jpg", "b.jpg", "c.jpg", "d.jpg"].map(p).to_vec().into();
        idx.rebuild_filtered_items(&ratings, Some(&p("c.jpg")));
        assert_eq!((names(&idx).as_str(), idx.current_index), ("bdca", Some(2)));
        assert!(idx.wants_ratings() && !idx.needs_metadata() && idx.sections.is_empty());
        idx.follow_config(&config(SortKey::Rating, false));
        idx.rebuild_filtered_items(&ratings, None);
        assert_eq!(names(&idx), "acbd");

        // Without a date taken the file date counts.
        let dir = std::env::temp_dir().join(format!("imgview_taken_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let day = std::time::Duration::from_secs(86_400);
        let files: Vec<PathBuf> = ["a.png", "b.png", "c.png"].map(|n| dir.join(n)).to_vec();
        for (i, path) in files.iter().enumerate() {
            std::fs::write(path, "x").unwrap();
            let file = std::fs::File::options().write(true).open(path).unwrap();
            file.set_modified(std::time::UNIX_EPOCH + day * [400, 40, 41][i]).unwrap();
        }
        for key in [SortKey::DateTaken, SortKey::DateModified] {
            let mut results = Vec::new();
            sort_scanned(files.clone(), SortOrder { key, descending: true }, |items, days| {
                results.push((items, days));
            });
            let (items, days) = results.pop().unwrap();
            assert!(results.is_empty());
            let mut idx = FolderIndex::new(&config(key, true));
            idx.set_items_with_filter(dir.clone(), (items, days), Default::default(), &ratings, None);
            assert_eq!(names(&idx), "acb");
            let titles: Vec<String> = idx.sections.iter().map(|s| s.title()).collect();
            assert_eq!(titles, ["5 February 1971", "11 February 1970", "10 February 1970"]);
            idx.remove_paths(&HashSet::from([files[2].clone()]));
            assert_eq!(idx.sections.iter().map(|s| s.start).collect::<Vec<_>>(), [0, 1]);
            idx.headings = DateHeadings::Off;
            idx.rebuild_filtered_items(&ratings, None);
            assert!(idx.sections.is_empty());
        }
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
        assert_eq!(idx.all_items, *idx.items);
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
            ImageRatingMeta { rating: 4, pick_label: PICK_ACCEPTED, ..Default::default() },
        );
        ratings.insert(
            PathBuf::from("b.jpg"),
            ImageRatingMeta { rating: 1, pick_label: PICK_REJECTED, ..Default::default() },
        );
        ratings.insert(
            PathBuf::from("c.png"),
            ImageRatingMeta { rating: 3, pick_label: 0, ..Default::default() },
        );
        ratings.insert(PathBuf::from("d.jxl"), ImageRatingMeta::default());

        // Accepted only
        let mut f = GalleryFilter::default();
        f.toggle(FilterOption::Accepted);
        idx.apply_filter(f.clone(), &ratings, Some(Path::new("b.jpg")));
        assert_eq!(idx.items, vec![PathBuf::from("a.cr3")]);
        assert_eq!(idx.current_index, None);

        // Accepted OR Unassigned (hides Rejected)
        f.toggle(FilterOption::Unassigned);
        idx.apply_filter(f.clone(), &ratings, Some(Path::new("a.cr3")));
        assert_eq!(
            idx.items,
            vec![PathBuf::from("a.cr3"), PathBuf::from("c.png"), PathBuf::from("d.jxl")]
        );
        assert_eq!(idx.current_index, Some(0));

        // Composable AND across groups: (Accepted OR Unassigned) AND (3★ OR 4★)
        f.toggle(FilterOption::Star3);
        f.toggle(FilterOption::Star4);
        idx.apply_filter(f.clone(), &ratings, Some(Path::new("a.cr3")));
        assert_eq!(idx.items, vec![PathBuf::from("a.cr3"), PathBuf::from("c.png")]);

        // Add RAW format filter -> narrows to a.cr3 only
        f.toggle(FilterOption::RawFiles);
        idx.apply_filter(f.clone(), &ratings, Some(Path::new("a.cr3")));
        assert_eq!(idx.items, vec![PathBuf::from("a.cr3")]);

        // Unrated + Modern format -> d.jxl
        let mut f2 = GalleryFilter::default();
        f2.toggle(FilterOption::Unrated);
        f2.toggle(FilterOption::ModernFiles);
        idx.apply_filter(f2, &ratings, Some(Path::new("a.cr3")));
        assert_eq!(idx.items, vec![PathBuf::from("d.jxl")]);

        // Reset filter to all, remove a.cr3 -> advances cleanly to b.jpg
        idx.apply_filter(GalleryFilter::default(), &ratings, Some(Path::new("a.cr3")));
        let next = idx.remove_paths(&HashSet::from([PathBuf::from("a.cr3")]));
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
            ImageRatingMeta { rating: 5, pick_label: PICK_ACCEPTED, ..Default::default() },
        );
        // `unread_or_locked.jpg` is intentionally absent from `ratings`.

        let mut unrated = GalleryFilter::default();
        unrated.toggle(FilterOption::Unrated);
        idx.apply_filter(unrated, &ratings, None);
        assert_eq!(idx.items, vec![PathBuf::from("known_unrated.jpg")]);

        let mut unassigned = GalleryFilter::default();
        unassigned.toggle(FilterOption::Unassigned);
        idx.apply_filter(unassigned.clone(), &ratings, None);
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
        idx.apply_filter(unassigned.clone(), &ratings, Some(&p(4)));
        assert_eq!(idx.current_index, Some(3));

        // Accepting img4 hides it; Right must go to img5 and Left to img3, not back to the start.
        ratings.insert(p(4), ImageRatingMeta { rating: 0, pick_label: PICK_ACCEPTED, ..Default::default() });
        idx.apply_filter(unassigned.clone(), &ratings, Some(&p(4)));
        assert_eq!(idx.current_index, None);
        assert_eq!(idx.clone().step(1, false), Some(p(5)));
        assert_eq!(idx.clone().step(-1, false), Some(p(3)));
        assert_eq!(idx.clone().step(1, true), Some(p(5)));

        // Hiding the last image: no next without overflow, wraps to the first with it.
        idx.set_active_path(&p(6));
        ratings.insert(p(6), ImageRatingMeta { rating: 0, pick_label: PICK_REJECTED, ..Default::default() });
        idx.apply_filter(unassigned.clone(), &ratings, Some(&p(6)));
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
            let mut items = scan_folder_natural_portable(&dir, false);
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

    #[test]
    fn filters_and_searches_by_label_and_tag() {
        let tagged = |color: ColorLabel, tags: &[&str]| ImageRatingMeta {
            color,
            tags: crate::core::tags::TagSet::new(tags.iter().map(|t| t.to_string())),
            ..Default::default()
        };
        let p = |n: &str| PathBuf::from(n);
        let mut ratings = HashMap::new();
        ratings.insert(p("a.jpg"), tagged(ColorLabel::Red, &["Animals/Owl"]));
        ratings.insert(p("b.jpg"), tagged(ColorLabel::Blue, &["Places/Austria"]));
        ratings.insert(p("c.jpg"), tagged(ColorLabel::None, &[]));
        let mut idx = FolderIndex::default();
        idx.set_items(PathBuf::from("."), vec![p("a.jpg"), p("b.jpg"), p("c.jpg"), p("unread.jpg")], None);

        let mut f = GalleryFilter::default();
        f.toggle(FilterOption::Label(1));
        f.toggle(FilterOption::Label(0));
        idx.apply_filter(f.clone(), &ratings, None);
        assert_eq!(idx.items, [p("a.jpg"), p("c.jpg")]);
        f.toggle_tag("animals");
        assert_eq!((f.options().count(), f.summary_label().as_str()), (2, "No label, Red, animals"));
        idx.apply_filter(f.clone(), &ratings, None);
        assert_eq!(idx.items, [p("a.jpg")]);
        f.toggle_tag("Animals");
        assert!(f.tags.is_empty());

        idx.apply_filter(GalleryFilter::default(), &ratings, None);
        idx.set_search_query("#austr b".into(), &ratings, None);
        assert!(idx.needs_metadata());
        assert_eq!(idx.items, [p("b.jpg")]);
        idx.set_search_query("#".into(), &ratings, None);
        assert!(!idx.needs_metadata() && idx.items.len() == 4);
        for (query, shown) in [("-#austr", "a c"), ("-b", "a c unread"), ("-\"a.\" -", "b c unread"), ("jpg -#animals -c", "b")] {
            idx.set_search_query(query.into(), &ratings, None);
            let names: Vec<_> = idx.items.iter().map(|p| p.file_stem().unwrap().to_string_lossy()).collect();
            assert_eq!(names.join(" "), shown, "{query}");
        }
        idx.set_search_query(String::new(), &ratings, None);

        // Excluded. What is in an unread file isn't known.
        let mut f = GalleryFilter::default();
        f.choose(FilterOption::Label(1), true);
        assert_eq!((f.has_options(), f.summary_label().as_str()), (true, "Not Red"));
        idx.apply_filter(f.clone(), &ratings, None);
        assert_eq!(idx.items, [p("b.jpg"), p("c.jpg")]);
        f.choose_tag(crate::core::tags::UNTAGGED, true);
        idx.apply_filter(f.clone(), &ratings, None);
        assert_eq!(idx.items, [p("b.jpg")]);
        f.clear_options();
        assert_eq!((f.has_options(), f.summary_label().as_str()), (false, "Not Untagged"));
        // One of a kind is included, excluded, or neither.
        f.toggle(FilterOption::JpegFiles);
        f.choose(FilterOption::JpegFiles, true);
        assert!(!f.is_checked(FilterOption::JpegFiles) && f.not == [FilterOption::JpegFiles]);
        f.toggle(FilterOption::JpegFiles);
        assert!(!f.has_options());

        // A pair is excluded by either of its files.
        let mut idx = FolderIndex { stack_pairs: true, ..Default::default() };
        idx.set_items(PathBuf::from("."), vec![p("a.cr3"), p("a.jpg"), p("b.jpg")], None);
        idx.apply_filter(GalleryFilter::default(), &ratings, None);
        assert_eq!(idx.items, [p("a.jpg"), p("b.jpg")]);
        let mut f = GalleryFilter::default();
        f.choose(FilterOption::RawFiles, true);
        assert!(!f.needs_metadata());
        idx.apply_filter(f, &ratings, None);
        assert_eq!(idx.items, [p("b.jpg")]);
    }

    #[test]
    fn removing_files_leaves_equal_names_in_other_folders() {
        let mut idx = FolderIndex::default();
        let here = PathBuf::from("two").join("IMG_1.jpg");
        idx.set_items(PathBuf::from("two"), vec![here.clone()], Some(&here));
        idx.remove_paths(&HashSet::from([PathBuf::from("one").join("IMG_1.jpg")]));
        assert_eq!(idx.items, [here]);
    }
}

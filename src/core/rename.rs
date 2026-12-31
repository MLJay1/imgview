//! Batch rename: a popup with a name pattern and a live preview of every new name.
//!
//! RAW, JPEG and sidecars of one picture always get the same new name. Nothing is ever replaced:
//! taken names get a number, and the rename itself fails rather than overwriting a file that
//! appeared in the meantime. If one file of a picture can't be renamed, the others are put back.

use crate::core::app::AppCore;
use crate::core::catalog::short_hash;
use crate::core::dates::{is_date, month_name};
use crate::core::decode::{contain_decoder_panic, read_capture_info};
use crate::core::overview::{
    base_len, claim_names, fold_name, picture_key, transfer_picture, FileOp, FileOpKind,
};
use crate::core::paint::{Ink, Panel, Shape, TextStyle};
use crate::core::popup::{PopupOutcome, TaskMessage};
use crate::core::toast::ToastState;
use crate::core::ui::{truncate_middle, DipRect, SearchBarState, TextKey, TOOLBAR_HEIGHT_DIP};
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::io::{Error, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub const DEFAULT_RENAME_PATTERN: &str = "{YYYY}-{MM}-{DD}_{Seq:04}";
const FIELDS: [&str; 10] =
    ["{YYYY}", "{MM}", "{DD}", "{hh}", "{mm}", "{ss}", "{Seq:04}", "{Orig}", "{Camera}", "{Folder}"];
const CARD_W: f32 = 600.0;
const ROW_H: f32 = 22.0;
const VISIBLE_ROWS: usize = 10;

type Renames = Vec<(PathBuf, PathBuf)>;

/// The pictures that were moved last.
#[derive(Debug)]
pub(crate) struct LastMove {
    /// `last_edit_id` at that time; `None` if another folder has been opened since. Then only the
    /// button in the message takes it back.
    pub(crate) edit_id: Option<u64>,
    /// Where the files are now and where they were.
    back: Vec<Renames>,
}

/// The files of one picture: images first, then sidecars.
#[derive(Debug, Clone, Default)]
pub(crate) struct Picture {
    pub(crate) files: Vec<PathBuf>,
    /// `2026/05/01 12:30:00`; the file date if the image has none.
    pub(crate) taken: String,
    pub(crate) camera: String,
}

impl Picture {
    pub(crate) fn is_video(&self) -> bool {
        self.files.first().is_some_and(|f| crate::core::video::is_video(f))
    }

    /// Reads date and camera from the first file that has them. Blocking.
    pub(crate) fn read_capture_info(&mut self) {
        for file in &self.files {
            let (taken, shot) = contain_decoder_panic(Default::default(), || {
                let embedded = crate::core::metadata::read_metadata_and_exif(file).ok().and_then(|m| m.1);
                read_capture_info(file, embedded.as_deref())
            });
            if self.taken.is_empty() {
                self.taken = taken.filter(|date| is_date(date)).unwrap_or_default();
            }
            if self.camera.is_empty() {
                self.camera = shot.camera;
            }
            if !self.taken.is_empty() {
                break;
            }
        }
        if self.taken.is_empty() {
            self.taken = std::fs::metadata(&self.files[0])
                .and_then(|m| m.modified())
                .ok()
                .and_then(crate::core::dates::local_time)
                .unwrap_or_default();
        }
    }
}

/// Everything about the selected files that has to be read from disk.
#[derive(Debug, Clone, Default)]
pub struct RenameSource {
    pictures: Vec<Picture>,
    /// Names in the affected folders that belong to other files.
    taken_names: HashMap<PathBuf, HashSet<String>>,
}

impl RenameSource {
    fn read(images: Vec<PathBuf>) -> Self {
        let op = FileOp { kind: FileOpKind::Move(PathBuf::new()), paths: images, pairs: 0 };
        let sidecars = op.sidecars();
        let mut pictures: Vec<Picture> = Vec::new();
        let mut index: HashMap<(PathBuf, String), usize> = HashMap::new();
        let mut taken_names: HashMap<PathBuf, HashSet<String>> = HashMap::new();
        for file in op.paths.iter().chain(&sidecars) {
            let Some(name) = file.file_name() else { continue };
            let folder = file.parent().unwrap_or(Path::new("")).to_path_buf();
            let mut base = fold_name(name);
            base.truncate(base_len(Path::new(&base)));
            taken_names.entry(folder.clone()).or_default();
            let i = *index.entry((folder, base)).or_insert_with(|| {
                pictures.push(Picture::default());
                pictures.len() - 1
            });
            pictures[i].files.push(file.clone());
        }
        let moving: HashSet<(PathBuf, String)> = op
            .paths
            .iter()
            .chain(&sidecars)
            .filter_map(|f| Some((f.parent()?.to_path_buf(), fold_name(f.file_name()?))))
            .collect();
        for (folder, names) in &mut taken_names {
            // If this fails, renaming still can't overwrite anything.
            for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
                let name = fold_name(&entry.file_name());
                if !moving.contains(&(folder.clone(), name.clone())) {
                    names.insert(name);
                }
            }
        }
        pictures.iter_mut().for_each(Picture::read_capture_info);
        Self { pictures, taken_names }
    }

    /// The new name of every file, or what is wrong with the pattern.
    fn plan(&self, pattern: &str) -> Result<Vec<Renames>, String> {
        let pattern = parse_pattern(pattern)?;
        let mut taken = self.taken_names.clone();
        let mut out = Vec::with_capacity(self.pictures.len());
        for (i, picture) in self.pictures.iter().enumerate() {
            let Some(first) = picture.files.first() else { continue };
            let folder = first.parent().unwrap_or(Path::new(""));
            let base = expand(&pattern, picture, i);
            check_name(&base)?;
            // `.CR3`, `.CR3.xmp`, …
            let endings: Vec<String> = picture
                .files
                .iter()
                .map(|f| {
                    let name = file_label(f);
                    name[base_len(Path::new(&name))..].to_string()
                })
                .collect();
            let taken = taken.entry(folder.to_path_buf()).or_default();
            let fold = |name: &String| fold_name(OsStr::new(name));
            let names: Vec<String> = (0..)
                .map(|n| if n == 0 { base.clone() } else { format!("{base} ({n})") })
                .map(|base| endings.iter().map(|end| format!("{base}{end}")).collect::<Vec<_>>())
                .find(|names| !names.iter().any(|name| taken.contains(&fold(name))))
                .unwrap_or_default();
            taken.extend(names.iter().map(fold));
            out.push(
                picture.files.iter().zip(&names).map(|(f, n)| (f.clone(), folder.join(n))).collect(),
            );
        }
        Ok(out)
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum Part {
    Text(String),
    /// Characters of the capture date.
    Date(std::ops::Range<usize>),
    /// `May`
    Month,
    /// Digits and first number.
    Seq(usize, usize),
    Orig,
    Camera,
    Folder,
}

pub(crate) fn parse_pattern(pattern: &str) -> Result<Vec<Part>, String> {
    let mut parts = Vec::new();
    let mut rest = pattern.trim();
    if rest.is_empty() {
        return Err("Type a name pattern".into());
    }
    while !rest.is_empty() {
        let Some(open) = rest.find('{') else {
            parts.push(Part::Text(rest.into()));
            break;
        };
        if open > 0 {
            parts.push(Part::Text(rest[..open].into()));
        }
        let Some(len) = rest[open..].find('}') else {
            return Err("A closing } is missing".into());
        };
        let field = &rest[open + 1..open + len];
        rest = &rest[open + len + 1..];
        let (name, format) = field.split_once(':').unwrap_or((field, ""));
        parts.push(match name {
            // Month and minute only differ in case.
            "MM" => Part::Date(5..7),
            "mm" => Part::Date(14..16),
            _ => match name.to_ascii_lowercase().as_str() {
                "yyyy" => Part::Date(0..4),
                "month" => Part::Month,
                "dd" => Part::Date(8..10),
                "hh" => Part::Date(11..13),
                "ss" => Part::Date(17..19),
                "seq" => {
                    let (digits, first) = format.split_once('+').unwrap_or((format, "1"));
                    let digits = if digits.is_empty() { Ok(1) } else { digits.parse() };
                    match (digits, first.parse()) {
                        (Ok(digits @ 0..=12), Ok(first)) => Part::Seq(digits, first),
                        _ => return Err("Use {Seq:04}, or {Seq:04+100} to start at 100".into()),
                    }
                }
                "orig" => Part::Orig,
                "camera" => Part::Camera,
                "folder" => Part::Folder,
                _ => return Err(format!("Unknown field {{{field}}}")),
            },
        });
    }
    Ok(parts)
}

/// `index` counts the pictures from 0.
pub(crate) fn expand(parts: &[Part], picture: &Picture, index: usize) -> String {
    let clean = |text: &str| -> String {
        text.chars().map(|c| if is_forbidden(c) { '-' } else { c }).collect()
    };
    let first = picture.files.first().map(PathBuf::as_path).unwrap_or(Path::new(""));
    let mut out = String::new();
    for part in parts {
        match part {
            Part::Text(text) => out.push_str(text),
            Part::Date(range) => out.push_str(picture.taken.get(range.clone()).unwrap_or("00")),
            Part::Month => {
                let month = picture.taken.get(5..7).and_then(|m| m.parse().ok()).and_then(month_name);
                out.push_str(month.unwrap_or("Unknown"));
            }
            Part::Seq(digits, start) => out.push_str(&format!("{:0digits$}", start + index)),
            Part::Orig => {
                let name = first.file_name().unwrap_or_default().to_string_lossy();
                out.push_str(&name[..base_len(Path::new(&*name))]);
            }
            Part::Camera if picture.camera.is_empty() => out.push_str("Unknown"),
            Part::Camera => out.push_str(&clean(&picture.camera)),
            Part::Folder => {
                let folder = first.parent().and_then(Path::file_name).unwrap_or_default();
                out.push_str(&clean(&folder.to_string_lossy()));
            }
        }
    }
    out
}

/// Not allowed on Windows; photos often end up there or on a memory card.
fn is_forbidden(c: char) -> bool {
    c.is_control() || r#"\/:*?"<>|"#.contains(c)
}

pub(crate) fn check_name(base: &str) -> Result<(), String> {
    if let Some(c) = base.chars().find(|&c| is_forbidden(c)) {
        return Err(format!("{c} is not allowed in file names"));
    }
    if base.trim().is_empty() || base.starts_with(['.', ' ']) || base.ends_with(['.', ' ']) {
        return Err("Names can't be empty, or start or end with a dot or space".into());
    }
    if base.len() > 200 {
        return Err("This name is too long".into());
    }
    let device = base.split('.').next().unwrap_or(base).trim_end().to_ascii_uppercase();
    let numbered = |prefix| {
        device.strip_prefix(prefix).is_some_and(|n: &str| n.len() == 1 && n.as_bytes()[0].is_ascii_digit())
    };
    if ["CON", "PRN", "AUX", "NUL"].contains(&device.as_str()) || numbered("COM") || numbered("LPT") {
        return Err(format!("Windows reserves the name {base}"));
    }
    Ok(())
}

/// Renames a file; fails with `AlreadyExists` instead of replacing another one.
#[cfg(windows)]
pub(crate) fn rename_no_replace(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVE_FILE_FLAGS};
    let wide = |p: &Path| -> Vec<u16> { p.as_os_str().encode_wide().chain([0]).collect() };
    let (from, to) = (wide(from), wide(to));
    unsafe { MoveFileExW(PCWSTR(from.as_ptr()), PCWSTR(to.as_ptr()), MOVE_FILE_FLAGS(0)) }
        .map_err(|_| Error::last_os_error())
}

#[cfg(target_os = "linux")]
pub(crate) fn rename_no_replace(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let c = |p: &Path| std::ffi::CString::new(p.as_os_str().as_bytes());
    let (from_c, to_c) = (c(from)?, c(to)?);
    let at = libc::AT_FDCWD;
    // SAFETY: both paths are NUL-terminated.
    let done =
        unsafe { libc::renameat2(at, from_c.as_ptr(), at, to_c.as_ptr(), libc::RENAME_NOREPLACE) };
    if done == 0 {
        return Ok(());
    }
    let error = Error::last_os_error();
    if !matches!(error.raw_os_error(), Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP)) {
        return Err(error);
    }
    // The file system can't do it in one step.
    match to.symlink_metadata() {
        Ok(_) => Err(ErrorKind::AlreadyExists.into()),
        Err(e) if e.kind() == ErrorKind::NotFound => std::fs::rename(from, to),
        Err(e) => Err(e),
    }
}

/// Renames all files of a picture, or none of them.
pub(crate) fn rename_picture(files: &Renames) -> std::io::Result<()> {
    for (i, (from, to)) in files.iter().enumerate() {
        if from == to {
            continue;
        }
        if let Err(e) = rename_no_replace(from, to) {
            for (from, to) in files[..i].iter().filter(|(from, to)| from != to) {
                let _ = rename_no_replace(to, from);
            }
            return Err(e);
        }
    }
    Ok(())
}

pub(crate) fn file_label(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

fn reversed(files: &Renames) -> Renames {
    files.iter().map(|(from, to)| (to.clone(), from.clone())).collect()
}

/// Carries out `plan`. Pictures may take over the names of others that are renamed as well: those
/// go first, and if they wait for each other, one of them steps aside under a temporary name.
/// Returns the pictures that were renamed and a message for each that wasn't.
fn rename_all(plan: &[Renames]) -> (Vec<Renames>, Vec<String>) {
    #[derive(Clone, Copy, PartialEq)]
    enum State {
        Waiting,
        Started,
        Finished,
    }
    let plan: Vec<&Renames> =
        plan.iter().filter(|files| files.iter().any(|(from, to)| from != to)).collect();
    let key = |p: &Path| (p.parent().map(Path::to_path_buf), fold_name(p.file_name().unwrap_or_default()));
    let holders: HashMap<_, usize> = plan
        .iter()
        .enumerate()
        .flat_map(|(i, files)| files.iter().map(move |(from, _)| (key(from), i)))
        .collect();

    let mut state = vec![State::Waiting; plan.len()];
    // Where files are now that stepped aside.
    let mut parked: HashMap<usize, Renames> = HashMap::new();
    let mut done: Vec<Renames> = Vec::new();
    let mut errors = Vec::new();
    for start in 0..plan.len() {
        let mut stack = vec![start];
        while let Some(&i) = stack.last() {
            if state[i] == State::Finished {
                stack.pop();
                continue;
            }
            if state[i] == State::Waiting {
                state[i] = State::Started;
                let in_the_way: Vec<usize> = plan[i]
                    .iter()
                    .filter_map(|(_, to)| holders.get(&key(to)).copied())
                    .filter(|&other| other != i)
                    .collect();
                for other in in_the_way {
                    match state[other] {
                        State::Waiting => stack.push(other),
                        State::Started if !parked.contains_key(&other) => {
                            let aside = step_aside(plan[other]);
                            if rename_picture(&aside).is_ok() {
                                parked.insert(other, aside);
                            }
                        }
                        _ => {}
                    }
                }
                continue;
            }
            state[i] = State::Finished;
            stack.pop();
            let aside = parked.remove(&i);
            let now: Renames = match &aside {
                Some(aside) => {
                    aside.iter().zip(plan[i]).map(|((_, now), (_, to))| (now.clone(), to.clone())).collect()
                }
                None => plan[i].clone(),
            };
            let Err(e) = rename_picture(&now) else {
                done.push(plan[i].clone());
                continue;
            };
            let name = |files: &Renames| file_label(&files[0].0);
            errors.push(format!("{}: {}", name(plan[i]), explain(&e)));
            // Back to its old name. If that is in use by now, whoever took it goes back first.
            while let Some(back) = aside.as_ref().map(reversed)
                && let Err(e) = rename_picture(&back)
            {
                let undone = done.last().is_some_and(|last| rename_picture(&reversed(last)).is_ok());
                let Some(last) = undone.then(|| done.pop()).flatten() else {
                    errors.push(format!("{} is now called {}: {e}", name(plan[i]), name(&back)));
                    break;
                };
                errors.push(format!("{}: waits for {}", name(&last), name(plan[i])));
            }
        }
    }
    (done, errors)
}

/// Moves pictures back to where they were, each with all of its files or not at all. Like
/// `rename_all`, it says what was moved and what went wrong.
fn move_back(plan: &[Renames]) -> (Vec<Renames>, Vec<String>) {
    let mut plan = plan.to_vec();
    update_sidecars(&mut plan);
    let (mut done, mut errors) = (Vec::new(), Vec::new());
    for mut files in plan {
        let Some((from, to)) = files.first().cloned() else { continue };
        let folder = to.parent().unwrap_or(Path::new(""));
        let explain = |e: Error| match e.kind() {
            ErrorKind::AlreadyExists => "there is another file in its old place".into(),
            _ => explain(&e),
        };
        let result = if folder.is_dir() {
            match rename_picture(&files) {
                Err(e) if e.kind() == ErrorKind::CrossesDevices => {
                    let targets: Vec<PathBuf> = files.iter().map(|(_, to)| to.clone()).collect();
                    let pairs: Vec<_> = files.iter().map(|(a, b)| (a.as_path(), b.as_path())).collect();
                    claim_names(&targets).map_err(|(_, e)| explain(e)).and_then(|()| {
                        transfer_picture(&pairs, false)
                    })
                }
                result => result.map_err(explain),
            }
        } else {
            Err(format!("the folder {} no longer exists", file_label(folder)))
        };
        if let Err(e) = result {
            errors.push(format!("{}: {e}", file_label(&from)));
            // On another drive, some originals may be gone and others not.
            files.retain(|(from, to)| matches!(from.try_exists(), Ok(false)) && to.exists());
        }
        if !files.is_empty() {
            done.push(files);
        }
    }
    (done, errors)
}

/// Sidecars can have appeared or disappeared since the pictures were moved.
fn update_sidecars(plan: &mut [Renames]) {
    let is_xmp = |p: &Path| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("xmp"));
    let pictures: HashMap<(PathBuf, String), usize> = plan
        .iter()
        .enumerate()
        .filter_map(|(i, files)| {
            let (folder, base) = picture_key(&files.first()?.0);
            Some(((folder.to_path_buf(), base), i))
        })
        .collect();
    let label = |p: &Path| fold_name(p.file_name().unwrap_or_default());
    let place = |p: &Path| (p.parent().map(Path::to_path_buf), label(p));
    let known: HashSet<_> = plan.iter().flatten().map(|(from, _)| place(from)).collect();
    let folders: HashSet<&PathBuf> = known.iter().filter_map(|(folder, _)| folder.as_ref()).collect();
    let mut added = Vec::new();
    // Pictures that share their name with an image that was there before.
    let mut shared = HashSet::new();
    for entry in folders.iter().flat_map(std::fs::read_dir).flatten().flatten() {
        let path = entry.path();
        let (folder, base) = picture_key(&path);
        let Some(&i) = pictures.get(&(folder.to_path_buf(), base)) else { continue };
        if known.contains(&place(&path)) {
            continue;
        }
        if is_xmp(&path) {
            added.push((i, path));
        } else {
            shared.insert(i);
        }
    }
    for files in plan.iter_mut() {
        files.retain(|(from, _)| !is_xmp(from) || !matches!(from.try_exists(), Ok(false)));
    }
    for (i, path) in added {
        let is_its_own = plan[i].iter().any(|(from, _)| label(from) + ".xmp" == label(&path));
        if shared.contains(&i) && !is_its_own {
            continue;
        }
        let Some((_, to)) = plan[i].first() else { continue };
        let (old, now) = (file_label(to), file_label(&path));
        let name = format!("{}{}", &old[..base_len(Path::new(&old))], &now[base_len(Path::new(&now))..]);
        let to = to.with_file_name(name);
        plan[i].push((path, to));
    }
}

pub(crate) fn explain(e: &Error) -> String {
    match e.kind() {
        ErrorKind::AlreadyExists => "the new name is already in use".into(),
        ErrorKind::NotFound => "the file no longer exists".into(),
        _ => e.to_string(),
    }
}

/// Temporary names that still tell which file it is, should the computer crash right now.
fn step_aside(files: &Renames) -> Renames {
    files
        .iter()
        .map(|(from, _)| {
            let name = file_label(from);
            let (base, end) = name.split_at(base_len(Path::new(&name)));
            let tmp = format!("{base} (renaming {}){end}", std::process::id());
            (from.clone(), from.with_file_name(tmp))
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum RenameKind {
    Rename,
    UndoRename,
    UndoMove,
}

/// A rename for the file operation thread, and afterwards what came of it.
#[derive(Debug)]
pub struct RenameJob {
    plan: Vec<Renames>,
    kind: RenameKind,
    done: Mutex<Vec<Renames>>,
}

impl PartialEq for RenameJob {
    fn eq(&self, other: &Self) -> bool {
        self.plan == other.plan
    }
}
impl Eq for RenameJob {}

impl RenameJob {
    fn new(plan: Vec<Renames>, kind: RenameKind) -> Arc<Self> {
        Arc::new(Self { plan, kind, done: Mutex::default() })
    }

    pub fn run(&self) -> Result<(), String> {
        let ((done, errors), verb) = match self.kind {
            RenameKind::UndoMove => (move_back(&self.plan), "moved back"),
            RenameKind::Rename | RenameKind::UndoRename => (rename_all(&self.plan), "renamed"),
        };
        let renamed = done.len();
        *self.done.lock().unwrap_or_else(|e| e.into_inner()) = done;
        match errors.as_slice() {
            [] => Ok(()),
            [one] => Err(format!("Not {verb}: {one}")),
            [first, rest @ ..] => Err(format!(
                "{renamed} {verb}, {} not: {first} (and {} more)",
                errors.len(),
                rest.len()
            )),
        }
    }

    fn done(&self) -> Vec<Renames> {
        self.done.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

#[derive(Debug)]
pub struct RenameState {
    /// Tells the answer of an earlier popup from ours.
    id: u64,
    input: SearchBarState,
    images: Vec<PathBuf>,
    pairs: usize,
    source: Option<RenameSource>,
    plan: Result<Vec<Renames>, String>,
    first_visible: usize,
}

struct Layout {
    card: DipRect,
    title: DipRect,
    input: DipRect,
    chips: Vec<(DipRect, &'static str)>,
    rows_top: f32,
    footer: DipRect,
}

impl Layout {
    fn row(&self, slot: usize) -> DipRect {
        let y = self.rows_top + slot as f32 * ROW_H;
        DipRect::new(self.card.left + 14.0, y, self.card.width() - 28.0, ROW_H)
    }
}

fn compute_layout(client_w_dip: f32, show_toolbar: bool) -> Layout {
    let w = CARD_W.min(client_w_dip - 16.0);
    let x = (client_w_dip - w) * 0.5;
    let top = if show_toolbar { TOOLBAR_HEIGHT_DIP + 10.0 } else { 14.0 };
    let title = DipRect::new(x + 14.0, top + 8.0, w - 28.0, 22.0);
    let input = DipRect::new(x + 12.0, title.bottom + 6.0, w - 24.0, 30.0);
    let mut chips = Vec::with_capacity(FIELDS.len());
    let (mut cx, mut cy) = (input.left, input.bottom + 8.0);
    for field in FIELDS {
        let chip_w = field.len() as f32 * 6.4 + 12.0;
        if cx + chip_w > input.right {
            (cx, cy) = (input.left, cy + 25.0);
        }
        chips.push((DipRect::new(cx, cy, chip_w, 21.0), field));
        cx += chip_w + 5.0;
    }
    let rows_top = cy + 31.0;
    let footer = DipRect::new(x + 14.0, rows_top + VISIBLE_ROWS as f32 * ROW_H + 10.0, w - 28.0, 18.0);
    let card = DipRect::new(x, top, w, footer.bottom + 6.0 - top);
    Layout { card, title, input, chips, rows_top, footer }
}

impl AppCore {
    /// Opens the popup for the current image or the overview selection.
    pub fn open_rename(&mut self) -> Result<(), &'static str> {
        let images = self.file_op_targets()?;
        // Ratings are kept in memory by file name. Files that swap names must not swap ratings,
        // so nothing about them may still be on its way.
        if images
            .iter()
            .any(|p| !self.rating_cache.contains_key(p) && !self.unreadable_ratings.contains(p))
            && (self.overview.is_some() || images.len() > 2)
        {
            return Err("Still reading ratings, try again in a moment");
        }
        self.close_menus();
        self.close_popups();
        let id = crate::core::library::next_id();
        let mut input = SearchBarState::default();
        input.query = self.config.rename_pattern.clone();
        input.open_and_focus();
        let pairs = self.file_op(FileOpKind::Recycle, images.clone()).pairs;
        self.rename = Some(Box::new(RenameState {
            id,
            input,
            images: images.clone(),
            pairs,
            source: None,
            plan: Ok(Vec::new()),
            first_visible: 0,
        }));
        if let Some(send) = self.tasks.clone() {
            std::thread::spawn(move || {
                send(TaskMessage::RenameSource { id, source: RenameSource::read(images) });
            });
        }
        Ok(())
    }

    pub(crate) fn rename_source_ready(&mut self, id: u64, source: RenameSource) {
        if let Some(rename) = self.rename.as_mut().filter(|r| r.id == id) {
            rename.source = Some(source);
            rename.refresh();
        }
    }

    pub(crate) fn rename_key(&mut self, key: &TextKey) -> PopupOutcome {
        let Some(rename) = self.rename.as_mut() else { return PopupOutcome::Redraw };
        match key {
            TextKey::Escape => self.rename = None,
            TextKey::Up => rename.scroll(-1),
            TextKey::Down => rename.scroll(1),
            TextKey::Enter => return self.start_rename(),
            _ => {
                if rename.input.edit(key) {
                    rename.refresh();
                }
            }
        }
        PopupOutcome::Redraw
    }

    fn start_rename(&mut self) -> PopupOutcome {
        let Some(rename) = self.rename.as_ref() else { return PopupOutcome::Redraw };
        let plan = match (&rename.source, &rename.plan) {
            (Some(_), Ok(plan)) => plan.clone(),
            _ => return PopupOutcome::Redraw,
        };
        let pattern = rename.input.query.clone();
        let (paths, pairs) = (rename.images.clone(), rename.pairs);
        self.rename = None;
        if self.config.rename_pattern != pattern {
            self.config.rename_pattern = pattern;
            self.save_config();
        }
        if plan.iter().flatten().all(|(from, to)| from == to) {
            return PopupOutcome::Toast("The files already have these names".into());
        }
        PopupOutcome::FileOp(FileOp { kind: FileOpKind::Rename(RenameJob::new(plan, RenameKind::Rename)), paths, pairs })
    }

    pub(crate) fn rename_click(&mut self, client_w_dip: f32, x: f32, y: f32) -> PopupOutcome {
        let layout = compute_layout(client_w_dip, self.is_toolbar_shown());
        if let Some((_, field)) = layout.chips.iter().find(|(rect, _)| rect.contains(x, y)) {
            if let Some(rename) = self.rename.as_mut() {
                rename.input.insert_str(field);
                rename.refresh();
            }
        } else if !layout.card.contains(x, y) {
            self.rename = None;
        }
        PopupOutcome::Redraw
    }

    pub(crate) fn rename_panel(&self, client_w_dip: f32) -> Option<Panel> {
        let rename = self.rename.as_deref()?;
        let layout = compute_layout(client_w_dip, self.is_toolbar_shown());
        let mut p = Panel::new(layout.card);
        let op = FileOp { kind: FileOpKind::Recycle, paths: rename.images.clone(), pairs: rename.pairs };
        p.text(layout.title, format!("Rename {}", op.describe_files()), TextStyle::Title, Ink::Text);
        let valid = rename.plan.is_ok();
        let border = if valid { Ink::AccentBorder } else { Ink::Red };
        p.boxed(layout.input, 6.0, Some(Ink::Pill), Some((border, 1.2)));
        let i = layout.input;
        p.shapes.push(Shape::Input {
            rect: DipRect::new(i.left + 9.0, i.top, i.width() - 18.0, i.height()),
            text: rename.input.query.clone(),
            placeholder: DEFAULT_RENAME_PATTERN.to_string(),
            cursor: rename.input.cursor,
            select_all: rename.input.select_all,
            focused: true,
        });
        for (rect, field) in &layout.chips {
            p.boxed(*rect, 4.0, Some(Ink::Pill), Some((Ink::Border, 0.8)));
            p.text(*rect, *field, TextStyle::SmallCenter, Ink::Muted);
        }
        match (&rename.source, &rename.plan) {
            (None, _) => {
                p.text(layout.row(0), "Reading the capture dates…", TextStyle::SmallCenter, Ink::Muted);
            }
            (_, Err(message)) => {
                p.text(layout.row(0), message.clone(), TextStyle::SmallCenter, Ink::Red);
            }
            (_, Ok(plan)) => {
                let shown = plan.iter().skip(rename.first_visible).take(VISIBLE_ROWS);
                for (slot, files) in shown.enumerate() {
                    let r = layout.row(slot);
                    let half = r.width() * 0.5;
                    let chars = ((half - 24.0) / 6.2).max(8.0) as usize;
                    let (from, to) = &files[0];
                    let mut new_name = truncate_middle(&file_label(to), chars.saturating_sub(4));
                    if files.len() > 1 {
                        new_name.push_str(&format!(" +{}", files.len() - 1));
                    }
                    let left = DipRect::new(r.left, r.top, half - 14.0, ROW_H);
                    let arrow = DipRect::new(r.left + half - 14.0, r.top, 20.0, ROW_H);
                    let right = DipRect::new(r.left + half + 10.0, r.top, half - 10.0, ROW_H);
                    p.text(left, truncate_middle(&file_label(from), chars), TextStyle::Small, Ink::Muted);
                    p.text(arrow, "→", TextStyle::SmallCenter, Ink::Dim);
                    p.text(right, new_name, TextStyle::Small, Ink::Text);
                }
            }
        }
        let count = rename.plan.as_ref().map_or(0, Vec::len);
        let range = if count > VISIBLE_ROWS {
            let first = rename.first_visible;
            format!("  •  {}–{} of {count}", first + 1, (first + VISIBLE_ROWS).min(count))
        } else {
            String::new()
        };
        p.footer(layout.footer, format!("Enter rename  •  Esc close{range}"));
        Some(p)
    }

    /// Whether the last thing that was done is a rename or a move.
    pub fn can_undo_file_op(&self) -> bool {
        self.last_rename.as_ref().is_some_and(|(edit, _)| *edit == self.last_edit_id)
            || self.last_move.as_ref().is_some_and(|last| last.edit_id == Some(self.last_edit_id))
    }

    /// Takes back the last rename or move, unless something else has been edited since.
    pub fn undo_file_op(&mut self) -> Option<FileOp> {
        if self.compare.is_some() || !self.can_undo_file_op() {
            return None;
        }
        let Some((_, done)) = self.last_rename.take() else { return self.plan_move_back() };
        let back: Vec<Renames> = done.iter().map(reversed).collect();
        let paths = back.iter().map(|files| files[0].0.clone()).collect();
        let job = RenameJob::new(back, RenameKind::UndoRename);
        Some(FileOp { kind: FileOpKind::Rename(job), paths, pairs: 0 })
    }

    /// It can be tried again until it has worked.
    fn plan_move_back(&self) -> Option<FileOp> {
        let back = self.last_move.as_ref()?.back.clone();
        let paths = back.iter().map(|files| files[0].0.clone()).collect();
        let job = RenameJob::new(back, RenameKind::UndoMove);
        Some(FileOp { kind: FileOpKind::Rename(job), paths, pairs: 0 })
    }

    /// For the button in the message about the move.
    pub(crate) fn undo_move_from_toast(&mut self) -> PopupOutcome {
        if self.compare.is_some() {
            return PopupOutcome::Toast("Close the comparison first".into());
        }
        match self.plan_move_back() {
            Some(op) => PopupOutcome::FileOp(op),
            None => PopupOutcome::Toast("The move can't be undone any more".into()),
        }
    }

    /// `moved` says where the files were and where they are now.
    pub(crate) fn remember_move(&mut self, moved: &[(PathBuf, PathBuf)]) {
        let mut index = HashMap::new();
        let mut back: Vec<Renames> = Vec::new();
        for (from, to) in moved {
            let i = *index.entry(picture_key(from)).or_insert_with(|| {
                back.push(Vec::new());
                back.len() - 1
            });
            back[i].push((to.clone(), from.clone()));
        }
        self.last_move = Some(LastMove { edit_id: Some(self.last_edit_id), back });
    }

    /// The message about a finished move or deletion; `done` counts images.
    pub fn file_op_toast(&self, op: &FileOp, done: usize) -> ToastState {
        let message = op.describe(done);
        if matches!(op.kind, FileOpKind::Move(_)) && self.last_move.is_some() {
            ToastState::for_move(message)
        } else {
            ToastState::show(message)
        }
    }

    /// Call when `job` has run: carries over everything we know about the files to their new
    /// names. Returns the files whose pixels must be loaded again and the message to show.
    pub fn finish_rename(&mut self, job: &RenameJob) -> (Vec<PathBuf>, Option<String>) {
        let done = job.done();
        if done.is_empty() {
            return (Vec::new(), None);
        }
        let (first, count) = (&done[0][0].1, done.len());
        let mut message = match (job.kind, count) {
            (RenameKind::UndoRename, _) => "Undone: the files have their old names again".to_string(),
            (RenameKind::UndoMove, 1) => {
                let folder = first.parent().unwrap_or(Path::new(""));
                format!("Moved {} back to {}", file_label(first), file_label(folder))
            }
            (RenameKind::UndoMove, n) => format!("Moved {n} images back"),
            (RenameKind::Rename, 1) => format!("Renamed to {}", file_label(first)),
            (RenameKind::Rename, n) => format!("Renamed {n} images"),
        };
        let map: HashMap<PathBuf, PathBuf> =
            done.iter().flatten().filter(|(from, to)| from != to).cloned().collect();
        let gone: HashSet<PathBuf> =
            map.keys().filter(|from| matches!(from.try_exists(), Ok(false))).cloned().collect();
        // What couldn't be moved back can be tried again.
        self.last_move = self.last_move.take().filter(|_| job.kind == RenameKind::UndoMove);
        if let Some(last) = &mut self.last_move {
            last.back.retain(|files| !files.iter().any(|(from, _)| map.contains_key(from)));
        }
        self.last_move = self.last_move.take().filter(|last| !last.back.is_empty());
        self.last_rename = (job.kind == RenameKind::Rename).then_some((self.last_edit_id, done));
        let touched = self.files_have_new_names(&map);
        let moved: Vec<(PathBuf, PathBuf)> = map.into_iter().collect();
        if let Some(error) = self.albums_follow(&moved) {
            message = error;
        }
        self.library_files_moved(&gone);
        (touched, Some(message))
    }

    /// Carries over what we know about images to their new places, but not what is stored: that is
    /// up to `albums_follow` and `follow_folders`. Returns the files whose pixels must be loaded
    /// again.
    pub(crate) fn files_have_new_names(&mut self, map: &HashMap<PathBuf, PathBuf>) -> Vec<PathBuf> {
        let renamed = |p: &PathBuf| map.get(p).unwrap_or(p).clone();
        fn rekey<V>(old: &mut HashMap<PathBuf, V>, renamed: impl Fn(&PathBuf) -> PathBuf) {
            *old = std::mem::take(old).into_iter().map(|(p, v)| (renamed(&p), v)).collect();
        }
        rekey(&mut self.rating_cache, renamed);
        rekey(&mut self.undo_stacks, renamed);
        rekey(&mut self.user_transforms, renamed);
        self.unreadable_ratings = self.unreadable_ratings.iter().map(renamed).collect();
        self.raw_demosaic_toggled = self.raw_demosaic_toggled.iter().map(renamed).collect();
        let index = &mut self.folder_index;
        for (old, new) in map {
            if let Some(day) = index.days.remove(&short_hash(old)) {
                index.days.insert(short_hash(new), day);
            }
        }
        for p in index.all_items.iter_mut().chain(index.items.iter_mut()) {
            *p = renamed(p);
        }
        if let Some(view) = &mut index.duplicates {
            rekey(&mut view.groups, renamed);
        }
        index.pairs = index.pairs.iter().map(|(a, b)| (renamed(a), renamed(b))).collect();
        index.stacks.rename(renamed);
        self.current_path = self.current_path.as_ref().map(renamed);
        if let Some(ov) = self.overview.as_mut() {
            ov.ui.rename(renamed);
            for path in ov.undo.iter_mut().flatten() {
                *path = renamed(path);
            }
            // Thumbnails decoded meanwhile still have the old names.
            ov.thumbs.drain_ready();
        }
        let touched: HashSet<PathBuf> =
            map.iter().flat_map(|(from, to)| [from.clone(), to.clone()]).collect();
        for path in &touched {
            self.ram_cache.remove_path(path);
        }
        self.recent_histograms.retain(|(k, _)| !touched.contains(&k.path));
        touched.into_iter().collect()
    }
}

impl RenameState {
    fn refresh(&mut self) {
        if let Some(source) = &self.source {
            self.plan = source.plan(&self.input.query);
        }
        self.scroll(0);
    }

    pub(crate) fn scroll(&mut self, rows: isize) {
        let count = self.plan.as_ref().map_or(0, Vec::len);
        self.first_visible = self
            .first_visible
            .saturating_add_signed(rows)
            .min(count.saturating_sub(VISIBLE_ROWS));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("imgview_rename_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn create(dir: &Path, names: &[&str]) -> Vec<PathBuf> {
        names
            .iter()
            .map(|n| {
                fs::write(dir.join(n), n).unwrap();
                dir.join(n)
            })
            .collect()
    }

    /// `name=content` of every file, sorted; the content is the original name.
    fn state(dir: &Path) -> Vec<String> {
        let mut all: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| {
                let content = fs::read_to_string(e.path()).unwrap();
                format!("{}={content}", e.file_name().to_string_lossy())
            })
            .collect();
        all.sort();
        all
    }

    #[test]
    fn patterns_use_date_number_and_camera() {
        let picture = Picture {
            files: vec!["trip/IMG_7.CR3".into()],
            taken: "2026/05/01 12:30:45".into(),
            camera: "Canon EOS R6/II".into(),
        };
        let name = |pattern: &str| expand(&parse_pattern(pattern).unwrap(), &picture, 4);
        assert_eq!(name("{YYYY}-{MM}-{DD} {hh}{mm}{ss}"), "2026-05-01 123045");
        assert_eq!(name("{Seq:04}_{seq}_{Seq:3+100}"), "0005_5_104");
        assert_eq!(name("{Folder} {Orig} {Camera}"), "trip IMG_7 Canon EOS R6-II");
        for bad in ["", "{Nope}", "{YYYY", "{Seq:x}"] {
            assert!(parse_pattern(bad).is_err(), "{bad}");
        }
        for bad in ["a/b", "a:b", " ", ".x", "x.", "con", "COM1.x", &"x".repeat(300)] {
            assert!(check_name(bad).is_err(), "{bad}");
        }
        assert!(check_name("console 2026.05").is_ok());
    }

    #[test]
    fn pictures_stay_together_and_taken_names_get_a_number() {
        let dir = temp_dir("groups");
        let files = create(&dir, &["b.cr3", "b.jpg", "a.jpg", "b.xmp", "a.jpg.xmp", "trip.jpg", "z.jpg"]);
        let source = RenameSource::read(files[..3].to_vec());
        let plan = source.plan("trip").unwrap();
        let (done, errors) = rename_all(&plan);
        assert_eq!((done.len(), errors.len()), (2, 0), "{errors:?}");
        assert_eq!(
            state(&dir),
            [
                "trip (1).cr3=b.cr3",
                "trip (1).jpg=b.jpg",
                "trip (1).xmp=b.xmp",
                "trip (2).jpg.xmp=a.jpg.xmp",
                "trip (2).jpg=a.jpg",
                "trip.jpg=trip.jpg",
                "z.jpg=z.jpg"
            ]
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn names_can_be_shifted_and_swapped() {
        let dir = temp_dir("shift");
        let names: Vec<String> = (1..=300).map(|i| format!("{i:03}.jpg")).collect();
        let files = create(&dir, &names.iter().map(String::as_str).collect::<Vec<_>>());
        // Everything moves up by one, in the worst order.
        let (done, errors) = rename_all(&RenameSource::read(files.clone()).plan("{Seq:03+2}").unwrap());
        assert_eq!((done.len(), errors.len()), (300, 0));
        assert_eq!(fs::read_to_string(dir.join("301.jpg")).unwrap(), "300.jpg");
        let back: Vec<Renames> = done.iter().map(reversed).collect();
        assert!(rename_all(&back).1.is_empty());
        // Reversed: every name is taken by another file.
        let reversed: Vec<PathBuf> = files.into_iter().rev().collect();
        let (done, errors) = rename_all(&RenameSource::read(reversed).plan("{Seq:03}").unwrap());
        assert_eq!((done.len(), errors.len()), (300, 0), "{errors:?}");
        assert_eq!(state(&dir)[0], "001.jpg=300.jpg");
        assert_eq!(state(&dir).len(), 300);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn nothing_is_overwritten_and_failures_leave_the_picture_as_it_was() {
        let dir = temp_dir("fail");
        let files = create(&dir, &["a.cr3", "a.jpg", "b.jpg", "c.jpg", "d.jpg"]);
        let plan = RenameSource::read(files).plan("new {Orig}").unwrap();
        // Since the preview: a name was taken, and a file disappeared.
        fs::write(dir.join("new a.jpg"), "other").unwrap();
        fs::remove_file(dir.join("b.jpg")).unwrap();
        let (done, errors) = rename_all(&plan);
        assert_eq!((done.len(), errors.len()), (2, 2), "{errors:?}");
        assert_eq!(
            state(&dir),
            ["a.cr3=a.cr3", "a.jpg=a.jpg", "new a.jpg=other", "new c.jpg=c.jpg", "new d.jpg=d.jpg"]
        );

        // Two files swap names, but a third name is blocked: everything ends up under its old name.
        let dir2 = temp_dir("circle");
        let f = create(&dir2, &["1.cr3", "1.jpg", "2.jpg"]);
        fs::write(dir2.join("2.cr3"), "other").unwrap();
        let plan = vec![
            vec![(f[1].clone(), dir2.join("2.jpg")), (f[0].clone(), dir2.join("2.cr3"))],
            vec![(f[2].clone(), dir2.join("1.jpg"))],
        ];
        let before = state(&dir2);
        let (done, errors) = rename_all(&plan);
        assert_eq!((done.len(), errors.len()), (0, 2), "{errors:?}");
        assert_eq!(state(&dir2), before);
        fs::remove_dir_all(&dir).unwrap();
        fs::remove_dir_all(&dir2).unwrap();
    }

    #[test]
    fn pictures_go_back_to_another_drive() {
        let dir = temp_dir("drives");
        let mut old = dir.join("old");
        fs::create_dir_all(&old).unwrap();
        if cfg!(windows) {
            // The network path of the same folder counts as another drive, if there is one.
            let share = dir.to_string_lossy().replacen(':', "$", 1);
            let share = PathBuf::from(format!(r"\\localhost\{share}"));
            if share.is_dir() {
                old = share.join("old");
            }
        }
        let now = create(&dir, &["a (1).cr3", "a (1).xmp", "b.jpg"]);
        let plan = vec![
            vec![(now[0].clone(), old.join("a.cr3")), (now[1].clone(), old.join("a.xmp"))],
            vec![(now[2].clone(), old.join("b.jpg"))],
        ];
        // Only one of the two names is taken.
        create(&old, &["a.xmp"]);
        let (done, errors) = move_back(&plan);
        assert_eq!((done.len(), errors.len()), (1, 1), "{errors:?}");
        assert_eq!(state(&old), ["a.xmp=a.xmp", "b.jpg=b.jpg"]);
        assert!(now[0].exists() && now[1].exists() && !now[2].exists());
        fs::remove_file(old.join("a.xmp")).unwrap();
        assert_eq!(move_back(&plan[..1]).1, [""; 0]);
        assert_eq!(state(&old), ["a.cr3=a (1).cr3", "a.xmp=a (1).xmp", "b.jpg=b.jpg"]);
        assert!(!now[0].exists() && !now[1].exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_changing_the_case_works() {
        let dir = temp_dir("case");
        let files = create(&dir, &["img.jpg"]);
        assert!(rename_all(&[vec![(files[0].clone(), dir.join("IMG.jpg"))]]).1.is_empty());
        assert_eq!(state(&dir), ["IMG.jpg=img.jpg"]);
        fs::remove_dir_all(&dir).unwrap();
    }
}

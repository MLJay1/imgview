//! Saves copies of images as JPEG or PNG, smaller if wanted, into a folder chosen by the user.
//! The originals are only read, and nothing that exists is ever replaced.

use crate::core::app::AppCore;
use crate::core::canvas::{bake_transform_and_unpremultiply, ViewTransform};
use crate::core::config::Action;
use crate::core::dates::{is_date, local_time};
use crate::core::decode::{
    contain_decoder_panic, decode_file_with_mode, read_capture_info, read_exif_fields, DecodeMode,
    DecodedImage,
};
use crate::core::metadata::{embed_metadata, read_metadata_and_exif, ImageRatingMeta, TMP_MARKER};
use crate::core::overview::{FileOp, FileOpKind};
use crate::core::paint::{Ink, Panel, Shape, TextStyle};
use crate::core::popup::{PopupOutcome, TaskMessage, TaskSender};
use crate::core::rename::{check_name, expand, parse_pattern, rename_no_replace, Part, Picture};
use crate::core::ui::{truncate_middle, DipRect, SearchBarState, TextKey, TOOLBAR_HEIGHT_DIP};
use crate::core::video::is_video;
use exif::{Field, In, Tag, Value};
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::imageops::{resize, FilterType};
use image::{ExtendedColorType, ImageEncoder, RgbaImage};
use serde::{Deserialize, Serialize};
use std::io::{Cursor, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Each of them holds a whole image several times over.
const WORKERS: usize = 2;
const PROGRESS_EVERY: Duration = Duration::from_millis(700);
const SIZES: [Option<u32>; 5] = [None, Some(4096), Some(2560), Some(1920), Some(1280)];
const QUALITIES: [u8; 4] = [75, 85, 92, 97];
const CARD_W: f32 = 460.0;

pub const DEFAULT_EXPORT_PATTERN: &str = "{Orig}";
const FIELDS: [&str; 7] = ["{Orig}", "{YYYY}", "{MM}", "{DD}", "{Seq:04}", "{Camera}", "{Folder}"];

/// EXIF fields an export keeps. The position is left out on purpose, and so is everything that
/// describes the pixels of the original.
const KEPT_FIELDS: [Tag; 26] = [
    Tag::Make,
    Tag::Model,
    Tag::ImageDescription,
    Tag::Artist,
    Tag::Copyright,
    Tag::DateTime,
    Tag::DateTimeOriginal,
    Tag::DateTimeDigitized,
    Tag::OffsetTime,
    Tag::OffsetTimeOriginal,
    Tag::OffsetTimeDigitized,
    Tag::SubSecTimeOriginal,
    Tag::ExposureTime,
    Tag::FNumber,
    Tag::ExposureProgram,
    Tag::PhotographicSensitivity,
    Tag::ExposureBiasValue,
    Tag::MeteringMode,
    Tag::Flash,
    Tag::FocalLength,
    Tag::FocalLengthIn35mmFilm,
    Tag::ExposureMode,
    Tag::WhiteBalance,
    Tag::LensSpecification,
    Tag::LensMake,
    Tag::LensModel,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ExportFormat {
    #[default]
    Jpeg,
    Png,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExportOptions {
    pub format: ExportFormat,
    /// Of the longer side, in pixels; images are never enlarged.
    pub max_side: Option<u32>,
    pub quality: u8,
    /// Camera data, rating, label and tags.
    pub metadata: bool,
    /// Template for exported file names (without extension), using the same fields as batch rename.
    pub name_pattern: String,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            format: ExportFormat::Jpeg,
            max_side: Some(2560),
            quality: 92,
            metadata: true,
            name_pattern: DEFAULT_EXPORT_PATTERN.to_string(),
        }
    }
}

impl ExportFormat {
    fn extension(self) -> &'static str {
        match self {
            Self::Jpeg => "jpg",
            Self::Png => "png",
        }
    }
}

fn pattern_needs_capture_info(parts: &[Part]) -> bool {
    parts
        .iter()
        .any(|p| matches!(p, Part::Date(_) | Part::Month | Part::Camera))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Item {
    path: PathBuf,
    mode: DecodeMode,
    /// How the user has turned the image in the viewer.
    turned: ViewTransform,
}

pub struct ExportJob {
    items: Vec<Item>,
    options: ExportOptions,
    folder: PathBuf,
    progress: Option<TaskSender>,
    cancelled: AtomicBool,
    done: AtomicUsize,
}

impl std::fmt::Debug for ExportJob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ExportJob({:?} to {:?})", self.items, self.folder)
    }
}

impl PartialEq for ExportJob {
    fn eq(&self, other: &Self) -> bool {
        self.items == other.items && self.options == other.options && self.folder == other.folder
    }
}
impl Eq for ExportJob {}

impl ExportJob {
    fn new(items: Vec<Item>, options: ExportOptions, folder: PathBuf, progress: Option<TaskSender>) -> Arc<Self> {
        Arc::new(Self {
            items,
            options,
            folder,
            progress,
            cancelled: AtomicBool::new(false),
            done: AtomicUsize::new(0),
        })
    }

    pub(crate) fn with_folder(&self, folder: PathBuf) -> Arc<Self> {
        Self::new(self.items.clone(), self.options.clone(), folder, self.progress.clone())
    }

    /// Exports everything. Images that fail don't stop the others.
    pub fn run(&self) -> Result<(), String> {
        let parts = parse_pattern(&self.options.name_pattern)?;
        let next = AtomicUsize::new(0);
        let errors = Mutex::new(Vec::new());
        let last = Mutex::new(Instant::now());
        std::thread::scope(|scope| {
            for _ in 0..WORKERS.min(self.items.len()) {
                scope.spawn(|| {
                    while !self.cancelled.load(Ordering::Relaxed) {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        let Some(item) = self.items.get(index) else {
                            break;
                        };
                        if let Err(e) = export_image(item, index, &parts, &self.options, &self.folder) {
                            let name = item.path.file_name().unwrap_or_default().to_string_lossy();
                            errors.lock().unwrap_or_else(|e| e.into_inner()).push(format!("{name}: {e}"));
                            continue;
                        }
                        let done = self.done.fetch_add(1, Ordering::Relaxed) + 1;
                        let mut last = last.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(send) = &self.progress
                            && last.elapsed() >= PROGRESS_EVERY
                        {
                            *last = Instant::now();
                            send(TaskMessage::ExportProgress { done, total: self.items.len() });
                        }
                    }
                });
            }
        });
        let errors = errors.into_inner().unwrap_or_else(|e| e.into_inner());
        match errors.as_slice() {
            [] => Ok(()),
            [one] => Err(format!("Not exported: {one}")),
            [first, rest @ ..] => Err(format!(
                "{} exported, {} not: {first} (and {} more)",
                self.done.load(Ordering::Relaxed),
                errors.len(),
                rest.len()
            )),
        }
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

fn export_image(
    item: &Item,
    index: usize,
    parts: &[Part],
    options: &ExportOptions,
    folder: &Path,
) -> Result<(), String> {
    let image = decode_file_with_mode(&item.path, item.mode)?;
    let (exif, meta, embedded) = if options.metadata {
        let (meta, embedded) = read_metadata_and_exif(&item.path)
            .map_err(|e| format!("its rating and tags can't be read: {e}"))?;
        let exif = kept_exif(&item.path, embedded.as_deref());
        (exif, meta, embedded)
    } else {
        (None, ImageRatingMeta::default(), None)
    };
    let base = build_export_base_name(parts, &item.path, index, embedded.as_deref())?;
    let bytes = encode(image, item.turned, options, exif)?;
    let bytes = if meta == ImageRatingMeta::default() { bytes } else { embed_metadata(&bytes, &meta)? };
    save_new(&bytes, &base, options.format, folder)
}

fn build_export_base_name(
    parts: &[Part],
    source: &Path,
    index: usize,
    embedded: Option<&[u8]>,
) -> Result<String, String> {
    let mut picture = Picture {
        files: vec![source.to_path_buf()],
        taken: String::new(),
        camera: String::new(),
    };
    if pattern_needs_capture_info(parts) {
        if let Some(exif_bytes) = embedded {
            let (taken, shot) = contain_decoder_panic(Default::default(), || {
                read_capture_info(source, Some(exif_bytes))
            });
            picture.taken = taken.filter(|d| is_date(d)).unwrap_or_default();
            picture.camera = shot.camera;
            if picture.taken.is_empty() {
                picture.taken = std::fs::metadata(source)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(local_time)
                    .unwrap_or_default();
            }
        } else {
            picture.read_capture_info();
        }
    }
    let base = expand(parts, &picture, index);
    check_name(&base)?;
    Ok(base)
}

/// The camera data worth keeping, as an EXIF block for pixels that are upright and sRGB.
fn kept_exif(path: &Path, embedded: Option<&[u8]>) -> Option<Vec<u8>> {
    let found = read_exif_fields(path, embedded);
    let mut fields: Vec<Field> = KEPT_FIELDS
        .iter()
        .filter_map(|&tag| {
            // Canon stores the camera data apart from the other fields, which hides its context.
            let field = found.iter().find(|f| f.tag.number() == tag.number() && f.ifd_num == In::PRIMARY)?;
            let usable = !matches!(field.value, Value::Unknown(..));
            usable.then(|| Field { tag, ifd_num: In::PRIMARY, value: field.value.clone() })
        })
        .collect();
    if fields.is_empty() {
        return None;
    }
    for (tag, value) in [(Tag::Orientation, 1), (Tag::ColorSpace, 1)] {
        fields.push(Field { tag, ifd_num: In::PRIMARY, value: Value::Short(vec![value]) });
    }
    let mut writer = exif::experimental::Writer::new();
    fields.iter().for_each(|field| writer.push_field(field));
    let mut out = Cursor::new(Vec::new());
    writer.write(&mut out, true).ok()?;
    Some(out.into_inner())
}

fn encode(
    image: DecodedImage,
    turned: ViewTransform,
    options: &ExportOptions,
    exif: Option<Vec<u8>>,
) -> Result<Vec<u8>, String> {
    let DecodedImage { meta, bgra } = image;
    let (mut width, mut height, mut bgra) = (meta.texture_width, meta.texture_height, bgra);
    let longest = width.max(height);
    if let Some(side) = options.max_side.filter(|&side| side < longest) {
        let scaled = |n: u32| ((u64::from(n) * u64::from(side) + u64::from(longest) / 2) / u64::from(longest)).max(1) as u32;
        let (w, h) = (scaled(width), scaled(height));
        let pixels = RgbaImage::from_raw(width, height, bgra).ok_or("incomplete image")?;
        bgra = resize(&pixels, w, h, FilterType::Lanczos3).into_raw();
        (width, height) = (w, h);
    }
    let jpeg = options.format == ExportFormat::Jpeg;
    if jpeg && meta.has_alpha {
        // JPEG has no transparency. The colours are already multiplied by it.
        for px in bgra.chunks_exact_mut(4) {
            let white = 255 - px[3];
            for c in &mut px[..3] {
                *c = c.saturating_add(white);
            }
        }
    }
    let transparent = meta.has_alpha && !jpeg;
    let transform = meta.base_orientation.then(turned);
    let (width, height, bgra) =
        bake_transform_and_unpremultiply(width, height, &bgra, transparent, transform);
    let channels = if transparent { 4 } else { 3 };
    let mut pixels = Vec::with_capacity(bgra.len() / 4 * channels);
    for px in bgra.chunks_exact(4) {
        pixels.extend_from_slice(&[px[2], px[1], px[0], px[3]][..channels]);
    }
    drop(bgra);
    let color = if transparent { ExtendedColorType::Rgba8 } else { ExtendedColorType::Rgb8 };
    let mut out = Vec::new();
    let result = if jpeg {
        let mut encoder = JpegEncoder::new_with_quality(&mut out, options.quality.clamp(1, 100));
        if let Some(exif) = exif {
            let _ = encoder.set_exif_metadata(exif);
        }
        encoder.write_image(&pixels, width, height, color)
    } else {
        let mut encoder = PngEncoder::new(&mut out);
        if let Some(exif) = exif {
            let _ = encoder.set_exif_metadata(exif);
        }
        encoder.write_image(&pixels, width, height, color)
    };
    result.map_err(|e| e.to_string())?;
    Ok(out)
}

/// Writes a new file named `base.<ext>`, with a number if there is one already.
fn save_new(bytes: &[u8], base: &str, format: ExportFormat, folder: &Path) -> Result<(), String> {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let extension = format.extension();
    // Never visible under its name before it is complete.
    let number = COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = folder.join(format!(".{base}.{extension}{TMP_MARKER}{}.{number}", std::process::id()));
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .and_then(|mut file| std::io::Write::write_all(&mut file, bytes).and_then(|()| file.sync_all()));
    let result = written.and_then(|()| {
        for n in 0..10_000 {
            let name = if n == 0 {
                format!("{base}.{extension}")
            } else {
                format!("{base} ({n}).{extension}")
            };
            match rename_no_replace(&tmp, &folder.join(name)) {
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
                other => return other,
            }
        }
        Err(ErrorKind::AlreadyExists.into())
    });
    result.map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e.to_string()
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hit {
    Format(ExportFormat),
    Side(Option<u32>),
    Quality(u8),
    Input,
    Chip(usize),
    Metadata,
    Choose,
}

#[derive(Debug)]
pub struct ExportState {
    id: u64,
    images: Vec<PathBuf>,
    options: ExportOptions,
    input: SearchBarState,
    preview_picture: Picture,
    preview_ready: bool,
    hovered: Option<Hit>,
}

impl ExportState {
    fn preview(&self) -> Result<Option<String>, String> {
        let parts = parse_pattern(&self.input.query)?;
        if pattern_needs_capture_info(&parts) && !self.preview_ready {
            return Ok(None);
        }
        let base = expand(&parts, &self.preview_picture, 0);
        check_name(&base)?;
        Ok(Some(format!("{base}.{}", self.options.format.extension())))
    }
}

struct Layout {
    card: DipRect,
    title: DipRect,
    /// Top of the captions of format, size, quality and file name.
    captions: [f32; 4],
    preview: DipRect,
    hits: Vec<(DipRect, Hit)>,
    footer: DipRect,
}

fn compute_layout(client_w_dip: f32, show_toolbar: bool) -> Layout {
    let w = CARD_W.min(client_w_dip - 16.0);
    let x = (client_w_dip - w) * 0.5;
    let top = if show_toolbar { TOOLBAR_HEIGHT_DIP + 10.0 } else { 14.0 };
    let title = DipRect::new(x + 14.0, top + 8.0, w - 28.0, 22.0);
    let mut hits = Vec::new();
    let mut row = |y: f32, options: &[Hit]| {
        let pill = (w - 24.0 + 6.0) / options.len() as f32 - 6.0;
        for (i, &hit) in options.iter().enumerate() {
            hits.push((DipRect::new(x + 12.0 + i as f32 * (pill + 6.0), y, pill, 26.0), hit));
        }
    };
    let captions = [
        title.bottom + 8.0,
        title.bottom + 60.0,
        title.bottom + 112.0,
        title.bottom + 164.0,
    ];
    row(captions[0] + 18.0, &[Hit::Format(ExportFormat::Jpeg), Hit::Format(ExportFormat::Png)]);
    row(captions[1] + 18.0, &SIZES.map(Hit::Side));
    row(captions[2] + 18.0, &QUALITIES.map(Hit::Quality));
    let input = DipRect::new(x + 12.0, captions[3] + 18.0, w - 24.0, 28.0);
    hits.push((input, Hit::Input));
    let (mut cx, mut cy) = (input.left, input.bottom + 6.0);
    for (idx, field) in FIELDS.iter().enumerate() {
        let chip_w = field.len() as f32 * 6.4 + 12.0;
        if cx + chip_w > input.right {
            (cx, cy) = (input.left, cy + 25.0);
        }
        hits.push((DipRect::new(cx, cy, chip_w, 21.0), Hit::Chip(idx)));
        cx += chip_w + 5.0;
    }
    let preview = DipRect::new(x + 14.0, cy + 27.0, w - 28.0, 18.0);
    let metadata = preview.bottom + 10.0;
    hits.push((DipRect::new(x + 12.0, metadata, w - 24.0, 26.0), Hit::Metadata));
    hits.push((DipRect::new(x + 12.0, metadata + 54.0, w - 24.0, 30.0), Hit::Choose));
    let footer = DipRect::new(x + 14.0, metadata + 94.0, w - 28.0, 18.0);
    let card = DipRect::new(x, top, w, footer.bottom + 6.0 - top);
    Layout { card, title, captions, preview, hits, footer }
}

impl AppCore {
    /// Opens the popup for the current image or the overview selection, or stops the export that
    /// is running.
    pub fn open_export(&mut self) -> Result<(), &'static str> {
        if let Some(job) = &self.running_export {
            job.cancel();
            return Err("Cancelling the export…");
        }
        let mut images = if self.edits_selection() {
            self.chosen_with_stacked()?
        } else {
            self.edited_path().map(|p| vec![p]).ok_or("No image open")?
        };
        images.retain(|p| !is_video(p));
        if images.is_empty() {
            return Err("Videos can't be exported");
        }
        self.close_menus();
        self.close_popups();
        let id = crate::core::library::next_id();
        let options = self.config.export.clone();
        let mut input = SearchBarState::default();
        input.query = options.name_pattern.clone();
        input.open_and_focus();
        let first = images[0].clone();
        let preview_picture = Picture { files: vec![first.clone()], ..Default::default() };
        let preview_ready = self.tasks.is_none();
        if let Some(send) = self.tasks.clone() {
            std::thread::spawn(move || {
                let mut pic = Picture { files: vec![first], ..Default::default() };
                pic.read_capture_info();
                send(TaskMessage::ExportPreview { id, picture: pic });
            });
        }
        self.export = Some(Box::new(ExportState {
            id,
            images,
            options,
            input,
            preview_picture,
            preview_ready,
            hovered: None,
        }));
        Ok(())
    }

    pub(crate) fn export_preview_ready(&mut self, id: u64, picture: Picture) {
        if let Some(export) = self.export.as_mut().filter(|e| e.id == id) {
            export.preview_picture = picture;
            export.preview_ready = true;
        }
    }

    fn choose_export_folder(&mut self) -> PopupOutcome {
        let Some(export) = self.export.as_ref() else { return PopupOutcome::Redraw };
        let pattern = export.input.query.trim().to_string();
        if parse_pattern(&pattern).is_err() || export.preview().is_err() {
            return PopupOutcome::Redraw;
        }
        let Some(mut export) = self.export.take() else { return PopupOutcome::Redraw };
        export.options.name_pattern = pattern;
        if self.config.export != export.options {
            self.config.export = export.options.clone();
            self.save_config();
        }
        let items = export
            .images
            .iter()
            .map(|path| Item {
                path: path.clone(),
                mode: self.decode_mode_for(path),
                turned: self.user_transforms.get(path).copied().unwrap_or_default(),
            })
            .collect();
        let job = ExportJob::new(items, export.options, PathBuf::new(), self.tasks.clone());
        PopupOutcome::PickFolder(FileOp { kind: FileOpKind::Export(job), paths: export.images, pairs: 0 })
    }

    /// The message to show when `job` has ended without errors.
    pub fn finish_export(&mut self, op: &FileOp, job: &ExportJob) -> String {
        self.running_export = None;
        let done = job.done.load(Ordering::Relaxed);
        if job.cancelled.load(Ordering::Relaxed) && done < job.items.len() {
            format!("Export cancelled, {done} of {} images are done", job.items.len())
        } else {
            op.describe(done)
        }
    }

    pub(crate) fn export_progress(&self, done: usize, total: usize) -> PopupOutcome {
        if self.running_export.is_none() {
            return PopupOutcome::Redraw;
        }
        let key = self.config.bound_chord(Action::Export);
        let hint = key.map(|c| format!("  •  {} cancels", c.display())).unwrap_or_default();
        PopupOutcome::Toast(format!("Exporting… {done} of {total}{hint}"))
    }

    pub(crate) fn export_key(&mut self, key: &TextKey) -> PopupOutcome {
        match key {
            TextKey::Enter => return self.choose_export_folder(),
            TextKey::Escape => self.export = None,
            other => {
                if let Some(export) = self.export.as_mut()
                    && export.input.edit(other)
                {
                    export.options.name_pattern = export.input.query.clone();
                }
            }
        }
        PopupOutcome::Redraw
    }

    fn export_hit(&self, client_w_dip: f32, x: f32, y: f32) -> Option<Hit> {
        let layout = compute_layout(client_w_dip, self.is_toolbar_shown());
        layout.hits.iter().find(|(rect, _)| rect.contains(x, y)).map(|(_, hit)| *hit)
    }

    pub(crate) fn export_hover(&mut self, client_w_dip: f32, x: f32, y: f32) -> bool {
        let hit = self.export_hit(client_w_dip, x, y);
        self.export.as_mut().is_some_and(|e| std::mem::replace(&mut e.hovered, hit) != hit)
    }

    pub(crate) fn export_click(&mut self, client_w_dip: f32, x: f32, y: f32) -> PopupOutcome {
        let hit = self.export_hit(client_w_dip, x, y);
        let card = compute_layout(client_w_dip, self.is_toolbar_shown()).card;
        let Some(export) = self.export.as_mut() else { return PopupOutcome::Redraw };
        match hit {
            Some(Hit::Choose) => return self.choose_export_folder(),
            Some(Hit::Format(format)) => export.options.format = format,
            Some(Hit::Side(side)) => export.options.max_side = side,
            Some(Hit::Quality(quality)) => export.options.quality = quality,
            Some(Hit::Input) => {
                export.input.focused = true;
                export.input.select_all = false;
                export.input.cursor = export.input.query.chars().count();
            }
            Some(Hit::Chip(idx)) => {
                if let Some(field) = FIELDS.get(idx) {
                    export.input.insert_str(field);
                    export.options.name_pattern = export.input.query.clone();
                }
            }
            Some(Hit::Metadata) => export.options.metadata = !export.options.metadata,
            None if !card.contains(x, y) => self.export = None,
            None => {}
        }
        PopupOutcome::Redraw
    }

    pub(crate) fn export_panel(&self, client_w_dip: f32) -> Option<Panel> {
        let export = self.export.as_deref()?;
        let options = &export.options;
        let layout = compute_layout(client_w_dip, self.is_toolbar_shown());
        let preview = export.preview();
        let valid = preview.is_ok();
        let mut p = Panel::new(layout.card);
        let count = export.images.len();
        let title = format!("Export {count} image{}", if count == 1 { "" } else { "s" });
        p.text(layout.title, title, TextStyle::Title, Ink::Text);
        for (y, text) in layout
            .captions
            .into_iter()
            .zip(["FORMAT", "LONGER SIDE", "JPEG QUALITY", "FILE NAME"])
        {
            p.caption(y, text);
        }
        for &(rect, hit) in &layout.hits {
            let hovered = export.hovered == Some(hit);
            let (label, selected) = match hit {
                Hit::Format(ExportFormat::Jpeg) => ("JPEG".into(), options.format == ExportFormat::Jpeg),
                Hit::Format(ExportFormat::Png) => ("PNG".into(), options.format == ExportFormat::Png),
                Hit::Side(None) => ("Original".into(), options.max_side.is_none()),
                Hit::Side(Some(side)) => (format!("{side} px"), options.max_side == Some(side)),
                Hit::Quality(quality) => (
                    quality.to_string(),
                    options.quality == quality && options.format == ExportFormat::Jpeg,
                ),
                Hit::Input => {
                    let border = if valid { Ink::AccentBorder } else { Ink::Red };
                    p.boxed(rect, 6.0, Some(Ink::Pill), Some((border, 1.2)));
                    p.shapes.push(Shape::Input {
                        rect: DipRect::new(rect.left + 9.0, rect.top, rect.width() - 18.0, rect.height()),
                        text: export.input.query.clone(),
                        placeholder: DEFAULT_EXPORT_PATTERN.to_string(),
                        cursor: export.input.cursor,
                        select_all: export.input.select_all,
                        focused: true,
                    });
                    continue;
                }
                Hit::Chip(idx) => {
                    let fill = if hovered { Ink::Hover } else { Ink::Pill };
                    p.boxed(rect, 4.0, Some(fill), Some((Ink::Border, 0.8)));
                    let ink = if hovered { Ink::Text } else { Ink::Muted };
                    p.text(rect, FIELDS[idx], TextStyle::SmallCenter, ink);
                    continue;
                }
                Hit::Metadata => {
                    if hovered {
                        p.boxed(rect, 4.0, Some(Ink::Hover), None);
                    }
                    let cy = (rect.top + rect.bottom) * 0.5;
                    p.checkbox(DipRect::new(rect.left + 6.0, cy - 7.0, 14.0, 14.0), options.metadata);
                    let text = DipRect::new(rect.left + 28.0, rect.top, rect.width() - 32.0, rect.height());
                    p.text(text, "Keep camera data, rating, label and tags", TextStyle::Small, Ink::Text);
                    let note = DipRect::new(text.left, rect.bottom, text.width(), 18.0);
                    p.text(note, "The GPS position is never exported", TextStyle::Small, Ink::Muted);
                    continue;
                }
                Hit::Choose => ("Choose Folder…".into(), valid),
            };
            p.pill(rect, selected, hovered);
            let ink = if selected { Ink::Text } else { Ink::Muted };
            p.text(rect, label, TextStyle::SmallCenter, ink);
        }
        match preview {
            Ok(Some(name)) => {
                let text = format!("Preview: {}", truncate_middle(&name, 48));
                p.text(layout.preview, text, TextStyle::Small, Ink::Muted);
            }
            Ok(None) => {
                p.text(layout.preview, "Reading capture date…", TextStyle::Small, Ink::Muted);
            }
            Err(err) => {
                p.text(layout.preview, err, TextStyle::Small, Ink::Red);
            }
        }
        p.footer(layout.footer, "Enter choose folder  •  Esc close");
        Some(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::metadata::{write_image_metadata, MetaEdit};
    use exif::Rational;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("imgview_export_{name}_{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("out")).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn job(paths: &[PathBuf], dir: &TempDir, options: ExportOptions) -> Arc<ExportJob> {
        let items = paths
            .iter()
            .map(|p| Item { path: p.clone(), mode: DecodeMode::FastPreview, turned: ViewTransform::IDENTITY })
            .collect();
        ExportJob::new(items, options, dir.0.join("out"), None)
    }

    fn names(dir: &TempDir) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir.0.join("out"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// A photo that is stored on its side: red at the top once turned, blue at the bottom.
    fn photo(path: &Path) {
        let mut pixels = Vec::new();
        for _ in 0..200 {
            for x in 0..400 {
                pixels.extend_from_slice(if x < 200 { &[220, 20, 20] } else { &[20, 20, 220] });
            }
        }
        let field = |tag, value| Field { tag, ifd_num: In::PRIMARY, value };
        let fields = [
            field(Tag::Orientation, Value::Short(vec![6])),
            field(Tag::Model, Value::Ascii(vec![b"X100V".to_vec()])),
            field(Tag::FNumber, Value::Rational(vec![Rational { num: 28, denom: 10 }])),
            field(Tag::DateTimeOriginal, Value::Ascii(vec![b"2026:05:01 12:30:00".to_vec()])),
            field(Tag::GPSLatitudeRef, Value::Ascii(vec![b"N".to_vec()])),
            field(Tag::PixelXDimension, Value::Long(vec![400])),
        ];
        let mut writer = exif::experimental::Writer::new();
        fields.iter().for_each(|f| writer.push_field(f));
        let mut exif = Cursor::new(Vec::new());
        writer.write(&mut exif, false).unwrap();
        let mut out = Vec::new();
        let mut encoder = JpegEncoder::new_with_quality(&mut out, 95);
        encoder.set_exif_metadata(exif.into_inner()).unwrap();
        encoder.write_image(&pixels, 400, 200, ExtendedColorType::Rgb8).unwrap();
        std::fs::write(path, out).unwrap();
        let edit = MetaEdit { rating: Some(4), add_tags: vec!["Places/Austria".into()], ..Default::default() };
        write_image_metadata(path, &edit, false, false).unwrap();
    }

    #[test]
    fn exports_are_upright_small_and_keep_the_camera_data_but_not_the_position() {
        let dir = TempDir::new("photo");
        let source = dir.0.join("Photo.v2.JPG");
        photo(&source);
        let before = std::fs::read(&source).unwrap();
        for format in [ExportFormat::Jpeg, ExportFormat::Png] {
            let options = ExportOptions { format, max_side: Some(100), ..Default::default() };
            let job = job(std::slice::from_ref(&source), &dir, options);
            job.run().unwrap();
        }
        assert_eq!(names(&dir), ["Photo.v2.jpg", "Photo.v2.png"]);
        for name in names(&dir) {
            let out = dir.0.join("out").join(name);
            let image = image::open(&out).unwrap().into_rgb8();
            assert_eq!(image.dimensions(), (50, 100));
            assert!(image.get_pixel(25, 10)[0] > 180 && image.get_pixel(25, 90)[2] > 180);
            let (meta, exif) = read_metadata_and_exif(&out).unwrap();
            assert_eq!(meta.rating, 4);
            assert!(meta.tags.as_slice().iter().any(|t| t == "Places/Austria"));
            let fields = read_exif_fields(&out, exif.as_deref());
            let text = |tag| {
                fields.iter().find(|f| f.tag == tag).map(|f| f.display_value().to_string())
            };
            assert_eq!(text(Tag::FNumber).as_deref(), Some("2.8"));
            assert!(text(Tag::Model).unwrap().contains("X100V"));
            assert_eq!(text(Tag::DateTimeOriginal).as_deref(), Some("2026-05-01 12:30:00"));
            assert!(fields.iter().any(|f| f.tag == Tag::Orientation && f.value.get_uint(0) == Some(1)));
            assert!(!fields.iter().any(|f| f.tag == Tag::GPSLatitudeRef || f.tag == Tag::PixelXDimension));
        }
        assert_eq!(std::fs::read(&source).unwrap(), before);
    }

    #[test]
    fn nothing_is_replaced_and_failures_leave_no_files() {
        let dir = TempDir::new("names");
        std::fs::create_dir_all(dir.0.join("b")).unwrap();
        let sources = [dir.0.join("a.png"), dir.0.join("b").join("a.png"), dir.0.join("broken.png")];
        for source in &sources[..2] {
            image::RgbImage::from_pixel(30, 20, image::Rgb([9, 9, 9])).save(source).unwrap();
        }
        std::fs::write(&sources[2], b"nothing").unwrap();
        std::fs::write(dir.0.join("out").join("a.jpg"), b"mine").unwrap();
        let options = ExportOptions { max_side: Some(1000), metadata: false, ..Default::default() };
        let error = job(&sources, &dir, options.clone()).run().unwrap_err();
        assert!(error.contains("broken.png"), "{error}");
        assert_eq!(names(&dir), ["a (1).jpg", "a (2).jpg", "a.jpg"]);
        assert_eq!(std::fs::read(dir.0.join("out").join("a.jpg")).unwrap(), b"mine");
        // Never enlarged.
        assert_eq!(image::image_dimensions(dir.0.join("out").join("a (1).jpg")).unwrap(), (30, 20));

        let cancelled = job(&sources, &dir, options);
        cancelled.cancel();
        cancelled.run().unwrap();
        assert_eq!(names(&dir).len(), 3);
    }

    #[test]
    fn transparency_turns_white_in_jpegs_and_stays_in_pngs() {
        let dir = TempDir::new("alpha");
        let source = dir.0.join("glass.png");
        image::RgbaImage::from_pixel(16, 16, image::Rgba([200, 0, 0, 128])).save(&source).unwrap();
        for format in [ExportFormat::Jpeg, ExportFormat::Png] {
            let options = ExportOptions { format, max_side: None, ..Default::default() };
            job(std::slice::from_ref(&source), &dir, options).run().unwrap();
        }
        let near = |a: &[u8], b: &[u8]| a.iter().zip(b).all(|(a, b)| a.abs_diff(*b) <= 4);
        let jpeg = image::open(dir.0.join("out").join("glass.jpg")).unwrap().into_rgb8();
        assert!(near(&jpeg.get_pixel(8, 8).0, &[227, 127, 127]), "{:?}", jpeg.get_pixel(8, 8));
        let png = image::open(dir.0.join("out").join("glass.png")).unwrap().into_rgba8();
        assert!(near(&png.get_pixel(8, 8).0, &[200, 0, 0, 128]), "{:?}", png.get_pixel(8, 8));
    }

    #[test]
    fn export_name_templates_expand_validate_and_never_overwrite() {
        let dir = TempDir::new("templates");
        let a = dir.0.join("shot_a.jpg");
        let b = dir.0.join("shot_b.jpg");
        photo(&a);
        photo(&b);

        // Template using capture date, camera, sequence and original name works even with metadata off.
        let options = ExportOptions {
            format: ExportFormat::Jpeg,
            max_side: Some(100),
            quality: 90,
            metadata: false,
            name_pattern: "{YYYY}-{MM}-{DD}_{Camera}_{Seq:03}_{Orig}".to_string(),
        };
        // Pre-existing file matching the first target must never be overwritten.
        let clash = dir.0.join("out").join("2026-05-01_X100V_001_shot_a.jpg");
        std::fs::write(&clash, b"keep").unwrap();
        job(&[a.clone(), b.clone()], &dir, options.clone()).run().unwrap();
        assert_eq!(
            names(&dir),
            [
                "2026-05-01_X100V_001_shot_a (1).jpg",
                "2026-05-01_X100V_001_shot_a.jpg",
                "2026-05-01_X100V_002_shot_b.jpg",
            ]
        );
        assert_eq!(std::fs::read(&clash).unwrap(), b"keep");

        // Invalid patterns fail cleanly without writing files.
        let bad = ExportOptions { name_pattern: "{Unknown}".into(), ..options.clone() };
        assert!(job(&[a.clone()], &dir, bad).run().is_err());

        // Older config JSON without name_pattern defaults to "{Orig}".
        let legacy: ExportOptions =
            serde_json::from_str(r#"{"format":"Png","max_side":1920,"quality":85,"metadata":false}"#)
                .unwrap();
        assert_eq!(legacy.name_pattern, DEFAULT_EXPORT_PATTERN);

        // Popup UI validates live preview, inserts chips, and saves pattern on confirm.
        let mut core = AppCore::new(
            crate::core::config::AppConfig::default(),
            crate::core::metadata::RecentSelfWrite::default(),
            None,
            false,
        );
        core.current_path = Some(a.clone());
        core.open_export().unwrap();
        assert_eq!(core.export.as_ref().unwrap().preview().unwrap().as_deref(), Some("shot_a.jpg"));
        // Typing an invalid pattern blocks confirmation.
        core.export_key(&TextKey::SelectAll);
        core.export_key(&TextKey::Insert("bad*name".into()));
        assert!(core.export.as_ref().unwrap().preview().is_err());
        assert_eq!(core.export_key(&TextKey::Enter), PopupOutcome::Redraw);
        assert!(core.export.is_some());
        // Valid template + chip insertion confirms and persists to config.export.
        core.export_key(&TextKey::SelectAll);
        core.export_key(&TextKey::Insert("{Orig}_".into()));
        let layout = compute_layout(900.0, true);
        let seq_rect = layout
            .hits
            .iter()
            .find_map(|(r, h)| matches!(h, Hit::Chip(i) if FIELDS[*i] == "{Seq:04}").then_some(*r))
            .unwrap();
        core.export_click(900.0, seq_rect.left + 4.0, seq_rect.top + 4.0);
        assert_eq!(core.export.as_ref().unwrap().input.query, "{Orig}_{Seq:04}");
        assert_eq!(
            core.export.as_ref().unwrap().preview().unwrap().as_deref(),
            Some("shot_a_0001.jpg")
        );
        assert!(matches!(core.export_key(&TextKey::Enter), PopupOutcome::PickFolder(_)));
        assert_eq!(core.config.export.name_pattern, "{Orig}_{Seq:04}");
    }
}

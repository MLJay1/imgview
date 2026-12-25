use crate::core::decode::{
    decode_file_progressive, decode_file_with_mode, try_decode_fast_scrub_preview, DecodeMode,
    DecodedImage,
};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};

/// Default RAM budget for decoded neighbor images (`288 MB` — with tiered compact deep
/// prefetch, holds full-res `N+1`/`N-1` even on 32 MP CR3s plus dozens of compact 7 MB HD
/// scrub previews; cleared immediately on window minimize and pruned to neighbors when idle).
pub const DEFAULT_RAM_CACHE_BYTES: usize = 288 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CacheKey {
    pub path: PathBuf,
    pub mode: DecodeMode,
}

impl CacheKey {
    pub fn new(path: PathBuf, mode: DecodeMode) -> Self {
        Self { path, mode }
    }
}

/// A neighbor prefetch job specifying whether Canon CR3 files should decode only their
/// compact `1620×1080` `PRVW` (~7 MB, ~6 ms) instead of full `6960×4640` (~129 MB, ~85 ms).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrefetchRequest {
    pub key: CacheKey,
    pub compact_cr3: bool,
}

/// Bounded cost-aware LRU RAM cache for decoded images.
pub struct DecodedRamCache {
    max_bytes: usize,
    total_bytes: usize,
    entries: HashMap<CacheKey, Arc<DecodedImage>>,
    lru: VecDeque<CacheKey>,
}

impl DecodedRamCache {
    pub fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            total_bytes: 0,
            entries: HashMap::new(),
            lru: VecDeque::new(),
        }
    }

    #[allow(dead_code)]
    pub fn get(&mut self, key: &CacheKey) -> Option<Arc<DecodedImage>> {
        let img = self.entries.get(key).cloned()?;
        self.touch(key);
        Some(img)
    }

    /// Removes and returns a cached entry so callers can promote it to VRAM without
    /// duplicating the full BGRA buffer in both CPU RAM and GPU VRAM.
    pub fn take(&mut self, key: &CacheKey) -> Option<Arc<DecodedImage>> {
        let img = self.entries.remove(key)?;
        self.total_bytes = self.total_bytes.saturating_sub(img.bgra.len());
        self.lru.retain(|k| k != key);
        Some(img)
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.lru.clear();
        self.total_bytes = 0;
    }

    pub fn contains(&self, key: &CacheKey) -> bool {
        self.entries.contains_key(key)
    }

    /// Returns true if `key` is cached at full resolution (not a compact progressive preview).
    pub fn contains_full(&self, key: &CacheKey) -> bool {
        self.entries
            .get(key)
            .is_some_and(|img| !img.meta.is_progressive_preview)
    }

    /// Inserts `img` while evicting least-recently-used entries to stay within budget.
    /// Protects `pinned` (and its same-path companion mode) and prefers evicting cheap
    /// `FastPreview` entries before expensive `RawDemosaic` entries. Never downgrades an
    /// existing full-resolution entry to a compact progressive preview.
    pub fn insert(&mut self, key: CacheKey, img: Arc<DecodedImage>, pinned: Option<&CacheKey>) {
        if img.meta.is_progressive_preview && self.contains_full(&key) {
            return;
        }
        let size = img.bgra.len();
        if let Some(old) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(old.bgra.len());
            self.lru.retain(|k| k != &key);
        }

        let is_protected = |k: &CacheKey| -> bool {
            pinned.is_some_and(|p| p == k || p.path == k.path)
        };

        // Pass 1: Evict oldest unprotected `FastPreview` entries first (cheap to re-decode).
        let mut attempts = self.lru.len();
        while self.total_bytes + size > self.max_bytes && attempts > 0 {
            attempts -= 1;
            let Some(oldest) = self.lru.pop_front() else {
                break;
            };
            if is_protected(&oldest) || oldest.mode == DecodeMode::RawDemosaic {
                self.lru.push_back(oldest);
                continue;
            }
            if let Some(removed) = self.entries.remove(&oldest) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.bgra.len());
            }
        }

        // Pass 2: If still over budget, evict oldest unprotected entries (including older `RawDemosaic`).
        let mut attempts = self.lru.len();
        while self.total_bytes + size > self.max_bytes && attempts > 0 {
            attempts -= 1;
            let Some(oldest) = self.lru.pop_front() else {
                break;
            };
            if is_protected(&oldest) {
                self.lru.push_back(oldest);
                continue;
            }
            if let Some(removed) = self.entries.remove(&oldest) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.bgra.len());
            }
        }

        self.total_bytes += size;
        self.entries.insert(key.clone(), img);
        self.lru.push_back(key);
    }

    pub fn remove_path(&mut self, path: &Path) {
        let keys: Vec<CacheKey> = self
            .entries
            .keys()
            .filter(|k| k.path == path)
            .cloned()
            .collect();
        for k in keys {
            if let Some(removed) = self.entries.remove(&k) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.bgra.len());
            }
            self.lru.retain(|x| x != &k);
        }
    }

    /// Prunes stale `FastPreview` entries outside `keep_paths` once navigation pauses,
    /// freeing dead RAM from distant earlier images while keeping 100% of active neighbors
    /// and expensive `RawDemosaic` entries hot.
    pub fn retain_neighbors(&mut self, keep_paths: &[PathBuf]) {
        let stale: Vec<CacheKey> = self
            .entries
            .keys()
            .filter(|k| {
                k.mode == DecodeMode::FastPreview && !keep_paths.iter().any(|p| p == &k.path)
            })
            .cloned()
            .collect();
        if stale.is_empty() {
            return;
        }
        for k in &stale {
            if let Some(removed) = self.entries.remove(k) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.bgra.len());
            }
        }
        self.lru.retain(|k| self.entries.contains_key(k));
    }

    #[allow(dead_code)]
    fn touch(&mut self, key: &CacheKey) {
        self.lru.retain(|k| k != key);
        self.lru.push_back(key.clone());
    }
}

/// Completed decode event sent back to the platform UI thread.
pub struct DecodeEvent {
    pub key: CacheKey,
    pub generation: u64,
    pub is_target: bool,
    /// True for fast ephemeral progressive frames (e.g. CR3 1620×1080 `PRVW`) sent before
    /// the full-resolution preview finishes decoding.
    pub is_progressive: bool,
    pub result: Result<Arc<DecodedImage>, String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TargetPolicy {
    ProgressiveThenFull,
    CompactOnly,
    FullOnly,
}

struct TargetJob {
    key: CacheKey,
    generation: u64,
    policy: TargetPolicy,
}

struct PrefetchJob {
    key: CacheKey,
    compact_cr3: bool,
    generation: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct InFlightKey {
    key: CacheKey,
    compact: bool,
}

struct SchedulerInner {
    pending_target_fast: Option<TargetJob>,
    pending_target_demosaic: Option<TargetJob>,
    prefetch_queue: VecDeque<PrefetchJob>,
    in_flight: HashSet<InFlightKey>,
    demosaic_target_active: bool,
    demosaic_prefetch_active: bool,
    shutdown: bool,
}

struct SchedulerSync {
    lock: Mutex<SchedulerInner>,
    fast_cv: Condvar,
    demosaic_cv: Condvar,
    prefetch_cv: Condvar,
}

/// Three-lane priority decode scheduler with cross-lane `in_flight` deduplication:
/// - **Lane 0a (1 dedicated fast interactive thread)**: decodes `FastPreview` targets with
///   two-stage CR3 progressive scrub support — NEVER blocked behind a 1-second RAW demosaic!
/// - **Lane 0b (1 dedicated demosaic interactive thread)**: decodes `RawDemosaic` targets
///   without stalling fast preview scrubbing, and delivers completed decodes even across
///   generation bumps so rapid A<->B swapping never wastes or restarts a finished demosaic!
/// - **Lane 1 (2–3 bounded prefetch threads)**: asynchronously pre-decodes directional neighbors
///   (compact 7 MB `PRVW` for deep/rapid-scrub CR3 neighbors, full for immediate next),
///   while serializing background `RawDemosaic` prefetches so `rayon` is never oversubscribed.
pub struct DecodeScheduler {
    sync: Arc<SchedulerSync>,
    current_generation: Arc<AtomicU64>,
    alive: Arc<AtomicBool>,
}

impl DecodeScheduler {
    pub fn new<F>(on_complete: F) -> Self
    where
        F: Fn(DecodeEvent) + Send + Sync + 'static,
    {
        let sync = Arc::new(SchedulerSync {
            lock: Mutex::new(SchedulerInner {
                pending_target_fast: None,
                pending_target_demosaic: None,
                prefetch_queue: VecDeque::new(),
                in_flight: HashSet::new(),
                demosaic_target_active: false,
                demosaic_prefetch_active: false,
                shutdown: false,
            }),
            fast_cv: Condvar::new(),
            demosaic_cv: Condvar::new(),
            prefetch_cv: Condvar::new(),
        });
        let current_generation = Arc::new(AtomicU64::new(0));
        let alive = Arc::new(AtomicBool::new(true));
        let callback = Arc::new(on_complete);

        // Lane 0a: Dedicated Interactive FastPreview Target Worker
        {
            let sync_f = Arc::clone(&sync);
            let gen_f = Arc::clone(&current_generation);
            let alive_f = Arc::clone(&alive);
            let cb_f = Arc::clone(&callback);
            std::thread::Builder::new()
                .name("imgview-decode-fast".into())
                .spawn(move || {
                    loop {
                        let job = {
                            let mut guard = sync_f.lock.lock().unwrap();
                            loop {
                                if guard.shutdown {
                                    return;
                                }
                                if let Some(j) = guard.pending_target_fast.take() {
                                    let ifk = InFlightKey {
                                        key: j.key.clone(),
                                        compact: j.policy == TargetPolicy::CompactOnly,
                                    };
                                    if !guard.in_flight.insert(ifk) {
                                        continue;
                                    }
                                    break j;
                                }
                                guard = sync_f.fast_cv.wait(guard).unwrap();
                            }
                        };

                        let is_compact_only = job.policy == TargetPolicy::CompactOnly;
                        let full_opt = match job.policy {
                            TargetPolicy::CompactOnly => {
                                if job.generation != gen_f.load(Ordering::Acquire) {
                                    None
                                } else {
                                    match try_decode_fast_scrub_preview(&job.key.path) {
                                        Some(prvw) => Some(Ok(prvw)),
                                        None => Some(decode_file_with_mode(&job.key.path, job.key.mode)),
                                    }
                                }
                            }
                            TargetPolicy::FullOnly => {
                                if job.generation != gen_f.load(Ordering::Acquire) {
                                    None
                                } else {
                                    Some(decode_file_with_mode(&job.key.path, job.key.mode))
                                }
                            }
                            TargetPolicy::ProgressiveThenFull => {
                                let key_for_prog = job.key.clone();
                                let gen_for_prog = job.generation;
                                let alive_for_prog = Arc::clone(&alive_f);
                                let gen_atomic_prog = Arc::clone(&gen_f);
                                let cb_for_prog = Arc::clone(&cb_f);

                                decode_file_progressive(
                                    &job.key.path,
                                    job.key.mode,
                                    move |prvw| {
                                        if alive_for_prog.load(Ordering::Acquire)
                                            && gen_for_prog == gen_atomic_prog.load(Ordering::Acquire)
                                        {
                                            cb_for_prog(DecodeEvent {
                                                key: key_for_prog,
                                                generation: gen_for_prog,
                                                is_target: true,
                                                is_progressive: true,
                                                result: Ok(Arc::new(prvw)),
                                            });
                                        }
                                    },
                                    || {
                                        alive_f.load(Ordering::Acquire)
                                            && job.generation == gen_f.load(Ordering::Acquire)
                                    },
                                )
                            }
                        };

                        {
                            let mut guard = sync_f.lock.lock().unwrap();
                            guard.in_flight.remove(&InFlightKey {
                                key: job.key.clone(),
                                compact: is_compact_only,
                            });
                        }

                        if let Some(res) = full_opt
                            && alive_f.load(Ordering::Acquire)
                        {
                            let still_current = job.generation == gen_f.load(Ordering::Acquire);
                            // Drop stale full FastPreview buffers right on the worker thread so
                            // rapid scrubbing never ships orphaned 129 MB buffers to the UI thread!
                            if still_current {
                                let result = res.map(Arc::new);
                                let is_prog = result
                                    .as_ref()
                                    .is_ok_and(|d| d.meta.is_progressive_preview);
                                cb_f(DecodeEvent {
                                    key: job.key,
                                    generation: job.generation,
                                    is_target: true,
                                    is_progressive: is_prog,
                                    result,
                                });
                            }
                        }
                    }
                })
                .ok();
        }

        // Lane 0b: Dedicated Interactive RawDemosaic Target Worker
        {
            let sync_d = Arc::clone(&sync);
            let gen_d = Arc::clone(&current_generation);
            let alive_d = Arc::clone(&alive);
            let cb_d = Arc::clone(&callback);
            std::thread::Builder::new()
                .name("imgview-decode-demosaic".into())
                .spawn(move || {
                    loop {
                        let job = {
                            let mut guard = sync_d.lock.lock().unwrap();
                            loop {
                                if guard.shutdown {
                                    return;
                                }
                                if let Some(j) = guard.pending_target_demosaic.take() {
                                    let ifk = InFlightKey {
                                        key: j.key.clone(),
                                        compact: false,
                                    };
                                    if !guard.in_flight.insert(ifk) {
                                        continue;
                                    }
                                    guard.demosaic_target_active = true;
                                    break j;
                                }
                                guard = sync_d.demosaic_cv.wait(guard).unwrap();
                            }
                        };

                        let result = decode_file_with_mode(&job.key.path, job.key.mode).map(Arc::new);
                        {
                            let mut guard = sync_d.lock.lock().unwrap();
                            guard.in_flight.remove(&InFlightKey {
                                key: job.key.clone(),
                                compact: false,
                            });
                            guard.demosaic_target_active = false;
                            sync_d.prefetch_cv.notify_all();
                        }

                        if alive_d.load(Ordering::Acquire) {
                            let still_current = job.generation == gen_d.load(Ordering::Acquire);
                            // Always deliver successful demosaics even if generation bumped so
                            // swapping A -> B -> A -> B never discards 1s of finished work!
                            if still_current || result.is_ok() {
                                cb_d(DecodeEvent {
                                    key: job.key,
                                    generation: job.generation,
                                    is_target: still_current,
                                    is_progressive: false,
                                    result,
                                });
                            }
                        }
                    }
                })
                .ok();
        }

        // Lane 1: Bounded Prefetch Workers (up to 6 threads on high-core CPUs for parallel
        // JPEG/CR3/TIFF-RAW previews; background RawDemosaic jobs stay serialized to <= 1).
        let prefetch_threads = std::thread::available_parallelism()
            .map(|n| (n.get() / 2).clamp(2, 6))
            .unwrap_or(2);
        for idx in 0..prefetch_threads {
            let sync_p = Arc::clone(&sync);
            let gen_p = Arc::clone(&current_generation);
            let alive_p = Arc::clone(&alive);
            let cb_p = Arc::clone(&callback);
            std::thread::Builder::new()
                .name(format!("imgview-prefetch-{idx}"))
                .spawn(move || {
                    loop {
                        let job = {
                            let mut guard = sync_p.lock.lock().unwrap();
                            loop {
                                if guard.shutdown {
                                    return;
                                }
                                let cur_gen = gen_p.load(Ordering::Acquire);
                                while guard
                                    .prefetch_queue
                                    .front()
                                    .is_some_and(|j| j.generation != cur_gen)
                                {
                                    guard.prefetch_queue.pop_front();
                                }

                                let demosaic_busy =
                                    guard.demosaic_target_active || guard.demosaic_prefetch_active;
                                let picked_idx = guard.prefetch_queue.iter().position(|j| {
                                    let full_ifk = InFlightKey {
                                        key: j.key.clone(),
                                        compact: false,
                                    };
                                    let self_ifk = InFlightKey {
                                        key: j.key.clone(),
                                        compact: j.compact_cr3,
                                    };
                                    j.generation == cur_gen
                                        && !guard.in_flight.contains(&full_ifk)
                                        && !guard.in_flight.contains(&self_ifk)
                                        && (j.key.mode != DecodeMode::RawDemosaic || !demosaic_busy)
                                });

                                if let Some(pos) = picked_idx {
                                    let j = guard.prefetch_queue.remove(pos).unwrap();
                                    guard.in_flight.insert(InFlightKey {
                                        key: j.key.clone(),
                                        compact: j.compact_cr3,
                                    });
                                    if j.key.mode == DecodeMode::RawDemosaic {
                                        guard.demosaic_prefetch_active = true;
                                    }
                                    break j;
                                }
                                guard = sync_p.prefetch_cv.wait(guard).unwrap();
                            }
                        };

                        if job.generation != gen_p.load(Ordering::Acquire) {
                            let mut guard = sync_p.lock.lock().unwrap();
                            guard.in_flight.remove(&InFlightKey {
                                key: job.key.clone(),
                                compact: job.compact_cr3,
                            });
                            if job.key.mode == DecodeMode::RawDemosaic {
                                guard.demosaic_prefetch_active = false;
                                sync_p.prefetch_cv.notify_all();
                            }
                            continue;
                        }

                        let decoded_res = if job.compact_cr3 && job.key.mode == DecodeMode::FastPreview
                        {
                            match try_decode_fast_scrub_preview(&job.key.path) {
                                Some(compact) => Ok(Arc::new(compact)),
                                None => decode_file_with_mode(&job.key.path, job.key.mode)
                                    .map(Arc::new),
                            }
                        } else {
                            decode_file_with_mode(&job.key.path, job.key.mode).map(Arc::new)
                        };

                        {
                            let mut guard = sync_p.lock.lock().unwrap();
                            guard.in_flight.remove(&InFlightKey {
                                key: job.key.clone(),
                                compact: job.compact_cr3,
                            });
                            if job.key.mode == DecodeMode::RawDemosaic {
                                guard.demosaic_prefetch_active = false;
                                sync_p.prefetch_cv.notify_all();
                            }
                        }
                        if alive_p.load(Ordering::Acquire) && decoded_res.is_ok() {
                            let is_prog = decoded_res
                                .as_ref()
                                .is_ok_and(|d| d.meta.is_progressive_preview);
                            cb_p(DecodeEvent {
                                key: job.key,
                                generation: job.generation,
                                is_target: false,
                                is_progressive: is_prog,
                                result: decoded_res,
                            });
                        }
                    }
                })
                .ok();
        }

        Self {
            sync,
            current_generation,
            alive,
        }
    }

    pub fn set_generation(&self, generation: u64) {
        self.current_generation.store(generation, Ordering::Release);
    }

    pub fn request_target(&self, key: CacheKey, generation: u64) {
        self.request_target_inner(key, generation, TargetPolicy::ProgressiveThenFull);
    }

    /// Requests ONLY the compact 7 MB CR3 `PRVW` (~6 ms) during rapid arrow-key scrubbing so
    /// holding Left/Right never triggers 129 MB full-res decodes until the user stops!
    pub fn request_target_compact(&self, key: CacheKey, generation: u64) {
        self.request_target_inner(key, generation, TargetPolicy::CompactOnly);
    }

    /// Requests a full-resolution upgrade for `key` without emitting a duplicate progressive
    /// `PRVW` frame (used when `PRVW` was already displayed instantaneously from `ram_cache`).
    pub fn request_target_full(&self, key: CacheKey, generation: u64) {
        self.request_target_inner(key, generation, TargetPolicy::FullOnly);
    }

    fn request_target_inner(&self, key: CacheKey, generation: u64, policy: TargetPolicy) {
        self.current_generation.store(generation, Ordering::Release);
        let mut guard = self.sync.lock.lock().unwrap();
        // Replace any stale queued targets immediately (rapid-scrub cancellation!).
        guard.pending_target_fast = None;
        guard.pending_target_demosaic = None;
        // If a FULL decode (or matching compact decode) of this exact (path, mode) is already
        // running on any lane, do NOT launch a duplicate decode!
        let check_compact = policy == TargetPolicy::CompactOnly;
        if guard.in_flight.contains(&InFlightKey {
            key: key.clone(),
            compact: false,
        }) || (check_compact
            && guard.in_flight.contains(&InFlightKey {
                key: key.clone(),
                compact: true,
            }))
        {
            return;
        }
        match key.mode {
            DecodeMode::FastPreview => {
                guard.pending_target_fast = Some(TargetJob {
                    key,
                    generation,
                    policy,
                });
                self.sync.fast_cv.notify_one();
            }
            DecodeMode::RawDemosaic => {
                guard.pending_target_demosaic = Some(TargetJob {
                    key,
                    generation,
                    policy: TargetPolicy::FullOnly,
                });
                self.sync.demosaic_cv.notify_one();
            }
        }
    }

    pub fn clear_prefetch(&self) {
        let mut guard = self.sync.lock.lock().unwrap();
        guard.prefetch_queue.clear();
    }

    pub fn schedule_prefetch(&self, requests: Vec<PrefetchRequest>, generation: u64) {
        let mut guard = self.sync.lock.lock().unwrap();
        guard.prefetch_queue.clear();
        for req in requests {
            let full_ifk = InFlightKey {
                key: req.key.clone(),
                compact: false,
            };
            let self_ifk = InFlightKey {
                key: req.key.clone(),
                compact: req.compact_cr3,
            };
            if !guard.in_flight.contains(&full_ifk) && !guard.in_flight.contains(&self_ifk) {
                guard.prefetch_queue.push_back(PrefetchJob {
                    key: req.key,
                    compact_cr3: req.compact_cr3,
                    generation,
                });
            }
        }
        self.sync.prefetch_cv.notify_all();
    }
}

impl Drop for DecodeScheduler {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Release);
        let mut guard = self.sync.lock.lock().unwrap();
        guard.shutdown = true;
        guard.pending_target_fast = None;
        guard.pending_target_demosaic = None;
        guard.prefetch_queue.clear();
        self.sync.fast_cv.notify_all();
        self.sync.demosaic_cv.notify_all();
        self.sync.prefetch_cv.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::canvas::ViewTransform;
    use crate::core::decode::ImageMeta;

    fn dummy_img(bytes: usize, is_raw_demosaiced: bool, is_progressive: bool) -> Arc<DecodedImage> {
        Arc::new(DecodedImage {
            meta: ImageMeta {
                texture_width: 1,
                texture_height: 1,
                natural_width: 1,
                natural_height: 1,
                base_orientation: ViewTransform::IDENTITY,
                has_alpha: false,
                is_raw: is_raw_demosaiced || is_progressive,
                is_raw_demosaiced,
                is_progressive_preview: is_progressive,
                is_animated: false,
                file_size_bytes: bytes as u64,
                format_name: "Test",
                color_space: "sRGB".into(),
                date_label: None,
                exif_details: crate::core::decode::ExifDetails::default(),
            },
            bgra: vec![0u8; bytes],
        })
    }

    #[test]
    fn ram_cache_evicts_lru_and_respects_pinned_key() {
        let mut cache = DecodedRamCache::new(100);
        let k1 = CacheKey::new("a.jpg".into(), DecodeMode::FastPreview);
        let k2 = CacheKey::new("b.jpg".into(), DecodeMode::FastPreview);
        let k3 = CacheKey::new("c.jpg".into(), DecodeMode::FastPreview);

        cache.insert(k1.clone(), dummy_img(40, false, false), Some(&k1));
        cache.insert(k2.clone(), dummy_img(40, false, false), Some(&k1));
        assert_eq!(cache.total_bytes, 80);

        // Inserting 40 more exceeds 100; k1 is pinned, so k2 must be evicted instead of k1!
        cache.insert(k3.clone(), dummy_img(40, false, false), Some(&k1));
        assert!(cache.contains(&k1));
        assert!(!cache.contains(&k2));
        assert!(cache.contains(&k3));
        assert_eq!(cache.total_bytes, 80);
    }

    #[test]
    fn ram_cache_prefers_evicting_fast_preview_over_demosaic() {
        let mut cache = DecodedRamCache::new(100);
        let k_demosaic = CacheKey::new("b.cr3".into(), DecodeMode::RawDemosaic);
        let k_fast_old = CacheKey::new("a.cr3".into(), DecodeMode::FastPreview);
        let k_fast_new = CacheKey::new("c.cr3".into(), DecodeMode::FastPreview);

        // Insert demosaic FIRST (oldest), then fast_old, then fast_new -> should evict fast_old, NOT demosaic!
        cache.insert(k_demosaic.clone(), dummy_img(45, true, false), None);
        cache.insert(k_fast_old.clone(), dummy_img(45, false, false), None);
        cache.insert(k_fast_new.clone(), dummy_img(45, false, false), None);

        assert!(cache.contains(&k_demosaic), "expensive RawDemosaic should survive FastPreview churn");
        assert!(!cache.contains(&k_fast_old), "cheap FastPreview should be evicted first");
        assert!(cache.contains(&k_fast_new));
    }

    #[test]
    fn ram_cache_does_not_downgrade_full_res_with_compact_preview() {
        let mut cache = DecodedRamCache::new(200);
        let k = CacheKey::new("a.cr3".into(), DecodeMode::FastPreview);
        cache.insert(k.clone(), dummy_img(100, false, false), None);
        assert!(cache.contains_full(&k));
        // Compact preview insert should be ignored when full-res is already present.
        cache.insert(k.clone(), dummy_img(10, false, true), None);
        assert!(cache.contains_full(&k));
        assert_eq!(cache.total_bytes, 100);
    }

    #[test]
    fn ram_cache_take_and_clear_release_accounting() {
        let mut cache = DecodedRamCache::new(200);
        let k1 = CacheKey::new("a.jpg".into(), DecodeMode::FastPreview);
        let k2 = CacheKey::new("b.jpg".into(), DecodeMode::FastPreview);

        cache.insert(k1.clone(), dummy_img(60, false, false), None);
        cache.insert(k2.clone(), dummy_img(40, false, false), None);
        assert_eq!(cache.total_bytes, 100);

        let taken = cache.take(&k1).expect("k1 should be present");
        assert_eq!(taken.bgra.len(), 60);
        assert!(!cache.contains(&k1));
        assert_eq!(cache.total_bytes, 40);

        cache.clear();
        assert!(!cache.contains(&k2));
        assert_eq!(cache.total_bytes, 0);
    }

    #[test]
    fn ram_cache_retain_neighbors_prunes_stale_fast_previews_but_keeps_demosaic() {
        let mut cache = DecodedRamCache::new(500);
        let k_cur = CacheKey::new("cur.jpg".into(), DecodeMode::FastPreview);
        let k_next = CacheKey::new("next.jpg".into(), DecodeMode::FastPreview);
        let k_stale = CacheKey::new("old.jpg".into(), DecodeMode::FastPreview);
        let k_raw = CacheKey::new("old.cr3".into(), DecodeMode::RawDemosaic);

        cache.insert(k_cur.clone(), dummy_img(50, false, false), None);
        cache.insert(k_next.clone(), dummy_img(50, false, false), None);
        cache.insert(k_stale.clone(), dummy_img(80, false, false), None);
        cache.insert(k_raw.clone(), dummy_img(100, true, false), None);
        assert_eq!(cache.total_bytes, 280);

        cache.retain_neighbors(&[PathBuf::from("cur.jpg"), PathBuf::from("next.jpg")]);
        assert!(cache.contains(&k_cur));
        assert!(cache.contains(&k_next));
        assert!(!cache.contains(&k_stale), "stale FastPreview should be pruned");
        assert!(cache.contains(&k_raw), "expensive RawDemosaic should survive idle pruning");
        assert_eq!(cache.total_bytes, 200);
    }
}

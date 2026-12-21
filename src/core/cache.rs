use crate::core::decode::{decode_file_with_mode, DecodeMode, DecodedImage};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};

/// Default RAM budget for decoded neighbor images (`256 MB`).
pub const DEFAULT_RAM_CACHE_BYTES: usize = 256 * 1024 * 1024;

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

/// Bounded LRU RAM cache for decoded images.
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

    pub fn insert(&mut self, key: CacheKey, img: Arc<DecodedImage>, pinned: Option<&CacheKey>) {
        let size = img.bgra.len();
        if let Some(old) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(old.bgra.len());
            self.lru.retain(|k| k != &key);
        }
        // Evict least-recently-used entries until we fit within budget (skipping pinned key).
        let mut attempts = self.lru.len();
        while self.total_bytes + size > self.max_bytes && attempts > 0 {
            attempts -= 1;
            let Some(oldest) = self.lru.pop_front() else {
                break;
            };
            if pinned.is_some_and(|p| p == &oldest) {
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
    pub result: Result<Arc<DecodedImage>, String>,
}

struct TargetJob {
    key: CacheKey,
    generation: u64,
}

struct PrefetchJob {
    key: CacheKey,
    generation: u64,
}

struct SchedulerInner {
    pending_target: Option<TargetJob>,
    prefetch_queue: VecDeque<PrefetchJob>,
    in_flight: HashSet<CacheKey>,
    shutdown: bool,
}

/// Two-lane priority decode scheduler:
/// - **Lane 0 (1 dedicated interactive thread)**: exclusively decodes `Target` requests so pressing
///   `Left`/`Right`/`D` NEVER waits behind background prefetch work!
/// - **Lane 1 (2 bounded prefetch threads)**: asynchronously pre-decodes `N+1, N-1, N+2, N-2`,
///   immediately dropping stale jobs when the user rapidly scrubs (`generation` check).
pub struct DecodeScheduler {
    inner: Arc<(Mutex<SchedulerInner>, Condvar, Condvar)>,
    current_generation: Arc<AtomicU64>,
    alive: Arc<AtomicBool>,
}

impl DecodeScheduler {
    pub fn new<F>(on_complete: F) -> Self
    where
        F: Fn(DecodeEvent) + Send + Sync + 'static,
    {
        let inner = Arc::new((
            Mutex::new(SchedulerInner {
                pending_target: None,
                prefetch_queue: VecDeque::new(),
                in_flight: HashSet::new(),
                shutdown: false,
            }),
            Condvar::new(), // target_cv
            Condvar::new(), // prefetch_cv
        ));
        let current_generation = Arc::new(AtomicU64::new(0));
        let alive = Arc::new(AtomicBool::new(true));
        let callback = Arc::new(on_complete);

        // Lane 0: Dedicated Priority-0 Interactive Target Worker
        {
            let inner_t = Arc::clone(&inner);
            let gen_t = Arc::clone(&current_generation);
            let alive_t = Arc::clone(&alive);
            let cb_t = Arc::clone(&callback);
            std::thread::Builder::new()
                .name("imgview-decode-target".into())
                .spawn(move || {
                    loop {
                        let job = {
                            let (lock, target_cv, _) = &*inner_t;
                            let mut guard = lock.lock().unwrap();
                            loop {
                                if guard.shutdown {
                                    return;
                                }
                                if let Some(j) = guard.pending_target.take() {
                                    guard.in_flight.insert(j.key.clone());
                                    break j;
                                }
                                guard = target_cv.wait(guard).unwrap();
                            }
                        };

                        let result = decode_file_with_mode(&job.key.path, job.key.mode).map(Arc::new);
                        {
                            let (lock, _, _) = &*inner_t;
                            lock.lock().unwrap().in_flight.remove(&job.key);
                        }
                        if alive_t.load(Ordering::Acquire)
                            && job.generation == gen_t.load(Ordering::Acquire)
                        {
                            cb_t(DecodeEvent {
                                key: job.key,
                                generation: job.generation,
                                is_target: true,
                                result,
                            });
                        }
                    }
                })
                .ok();
        }

        // Lane 1: Bounded Prefetch Workers (2 threads prevents oversubscribing jxl/rayon!)
        let prefetch_threads = 2usize;
        for idx in 0..prefetch_threads {
            let inner_p = Arc::clone(&inner);
            let gen_p = Arc::clone(&current_generation);
            let alive_p = Arc::clone(&alive);
            let cb_p = Arc::clone(&callback);
            std::thread::Builder::new()
                .name(format!("imgview-prefetch-{idx}"))
                .spawn(move || {
                    loop {
                        let job = {
                            let (lock, _, prefetch_cv) = &*inner_p;
                            let mut guard = lock.lock().unwrap();
                            loop {
                                if guard.shutdown {
                                    return;
                                }
                                if let Some(j) = guard.prefetch_queue.pop_front() {
                                    if j.generation != gen_p.load(Ordering::Acquire) {
                                        continue;
                                    }
                                    if !guard.in_flight.insert(j.key.clone()) {
                                        continue;
                                    }
                                    break j;
                                }
                                guard = prefetch_cv.wait(guard).unwrap();
                            }
                        };

                        if job.generation != gen_p.load(Ordering::Acquire) {
                            let (lock, _, _) = &*inner_p;
                            lock.lock().unwrap().in_flight.remove(&job.key);
                            continue;
                        }

                        let result = decode_file_with_mode(&job.key.path, job.key.mode).map(Arc::new);
                        {
                            let (lock, _, _) = &*inner_p;
                            lock.lock().unwrap().in_flight.remove(&job.key);
                        }
                        if alive_p.load(Ordering::Acquire) {
                            cb_p(DecodeEvent {
                                key: job.key,
                                generation: job.generation,
                                is_target: false,
                                result,
                            });
                        }
                    }
                })
                .ok();
        }

        Self {
            inner,
            current_generation,
            alive,
        }
    }

    pub fn set_generation(&self, generation: u64) {
        self.current_generation.store(generation, Ordering::Release);
    }

    pub fn request_target(&self, key: CacheKey, generation: u64) {
        self.current_generation.store(generation, Ordering::Release);
        let (lock, target_cv, _) = &*self.inner;
        let mut guard = lock.lock().unwrap();
        // Replace any stale pending target job immediately (rapid-scrub cancellation!).
        guard.pending_target = Some(TargetJob { key, generation });
        target_cv.notify_one();
    }

    pub fn schedule_prefetch(&self, keys: Vec<CacheKey>, generation: u64) {
        let (lock, _, prefetch_cv) = &*self.inner;
        let mut guard = lock.lock().unwrap();
        guard.prefetch_queue.clear();
        for key in keys {
            if !guard.in_flight.contains(&key) {
                guard.prefetch_queue.push_back(PrefetchJob { key, generation });
            }
        }
        prefetch_cv.notify_all();
    }
}

impl Drop for DecodeScheduler {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Release);
        let (lock, target_cv, prefetch_cv) = &*self.inner;
        let mut guard = lock.lock().unwrap();
        guard.shutdown = true;
        guard.pending_target = None;
        guard.prefetch_queue.clear();
        target_cv.notify_all();
        prefetch_cv.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::canvas::ViewTransform;
    use crate::core::decode::ImageMeta;

    fn dummy_img(bytes: usize) -> Arc<DecodedImage> {
        Arc::new(DecodedImage {
            meta: ImageMeta {
                texture_width: 1,
                texture_height: 1,
                natural_width: 1,
                natural_height: 1,
                base_orientation: ViewTransform::IDENTITY,
                has_alpha: false,
                is_raw: false,
                is_raw_demosaiced: false,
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

        cache.insert(k1.clone(), dummy_img(40), Some(&k1));
        cache.insert(k2.clone(), dummy_img(40), Some(&k1));
        assert_eq!(cache.total_bytes, 80);

        // Inserting 40 more exceeds 100; k1 is pinned, so k2 must be evicted instead of k1!
        cache.insert(k3.clone(), dummy_img(40), Some(&k1));
        assert!(cache.contains(&k1));
        assert!(!cache.contains(&k2));
        assert!(cache.contains(&k3));
        assert_eq!(cache.total_bytes, 80);
    }

    #[test]
    fn ram_cache_take_and_clear_release_accounting() {
        let mut cache = DecodedRamCache::new(200);
        let k1 = CacheKey::new("a.jpg".into(), DecodeMode::FastPreview);
        let k2 = CacheKey::new("b.jpg".into(), DecodeMode::FastPreview);

        cache.insert(k1.clone(), dummy_img(60), None);
        cache.insert(k2.clone(), dummy_img(40), None);
        assert_eq!(cache.total_bytes, 100);

        let taken = cache.take(&k1).expect("k1 should be present");
        assert_eq!(taken.bgra.len(), 60);
        assert!(!cache.contains(&k1));
        assert_eq!(cache.total_bytes, 40);

        cache.clear();
        assert!(!cache.contains(&k2));
        assert_eq!(cache.total_bytes, 0);
    }
}

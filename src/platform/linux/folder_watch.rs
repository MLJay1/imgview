use crate::core::decode::is_supported_extension;
use crate::core::folder::scan_folder_natural_portable;
use crate::core::metadata::RecentSelfWrite;
use notify::{Config, Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

/// Scans `dir` for supported image/RAW files and sorts them naturally.
pub fn scan_folder_natural(dir: &Path) -> Vec<PathBuf> {
    scan_folder_natural_portable(dir)
}

/// Non-blocking directory watcher backed by `notify` (`inotify` on Linux) with 120 ms debouncing.
pub struct FolderWatcher {
    stop_flag: Arc<AtomicBool>,
    _watcher: RecommendedWatcher,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl FolderWatcher {
    pub fn start<F>(dir: PathBuf, recent_self_write: RecentSelfWrite, on_change: F) -> Option<Self>
    where
        F: Fn() + Send + 'static,
    {
        let (tx, rx) = mpsc::channel::<notify::Result<Event>>();
        let mut watcher = RecommendedWatcher::new(
            move |res| {
                let _ = tx.send(res);
            },
            Config::default(),
        )
        .ok()?;

        watcher.watch(&dir, RecursiveMode::NonRecursive).ok()?;

        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop_flag);
        let handle = std::thread::Builder::new()
            .name("imgview-folder-watch".into())
            .spawn(move || {
                let mut pending_since: Option<Instant> = None;
                let debounce = Duration::from_millis(120);

                while !stop_bg.load(Ordering::Acquire) {
                    let timeout = if pending_since.is_some() {
                        Duration::from_millis(30)
                    } else {
                        Duration::from_millis(200)
                    };

                    match rx.recv_timeout(timeout) {
                        Ok(Ok(event)) => {
                            let is_relevant = matches!(
                                event.kind,
                                EventKind::Create(_) | EventKind::Remove(_) | EventKind::Modify(_)
                            ) && event.paths.iter().any(|p| {
                                if !is_supported_extension(p) {
                                    return false;
                                }
                                let is_self_write = recent_self_write
                                    .lock()
                                    .ok()
                                    .and_then(|g| g.clone())
                                    .is_some_and(|(name, ts)| {
                                        ts.elapsed() < Duration::from_secs(2)
                                            && p.file_name()
                                                .is_some_and(|n| n.to_string_lossy() == name)
                                    });
                                !is_self_write
                            });
                            if is_relevant && pending_since.is_none() {
                                pending_since = Some(Instant::now());
                            }
                        }
                        Ok(Err(_)) => {}
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }

                    if let Some(since) = pending_since
                        && since.elapsed() >= debounce
                    {
                        pending_since = None;
                        if !stop_bg.load(Ordering::Acquire) {
                            on_change();
                        }
                    }
                }
            })
            .ok()?;

        Some(Self {
            stop_flag,
            _watcher: watcher,
            handle: Some(handle),
        })
    }
}

impl Drop for FolderWatcher {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

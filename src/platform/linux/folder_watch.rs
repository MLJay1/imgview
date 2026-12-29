use crate::core::folder::{scan_folder_natural_portable, PendingChanges};
use crate::core::metadata::{should_report_watch_file, RecentSelfWrite};
use notify::event::ModifyKind;
use notify::{Config, Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

/// Scans `dir` for supported image/RAW files and sorts them naturally.
pub fn scan_folder_natural(dir: &Path, videos: bool) -> Vec<PathBuf> {
    scan_folder_natural_portable(dir, videos)
}

/// `on_change` receives every image file that was added, removed, renamed or rewritten.
/// Non-blocking directory watcher backed by `notify` (`inotify` on Linux) with trailing-edge 120 ms debouncing.
pub struct FolderWatcher {
    stop_flag: Arc<AtomicBool>,
    watcher: Option<RecommendedWatcher>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl FolderWatcher {
    pub fn start<F>(dir: PathBuf, recent_self_write: RecentSelfWrite, on_change: F) -> Option<Self>
    where
        F: Fn(Vec<PathBuf>) + Send + 'static,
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
                let mut last_event: Option<Instant> = None;
                let mut first_event: Option<Instant> = None;
                let mut changed = PendingChanges::default();
                let debounce = Duration::from_millis(120);
                // Report at least this often while something keeps writing into the folder.
                let max_delay = Duration::from_millis(1000);
                // Least time between two reports, so a program that keeps writing to the folder
                // does not keep the viewer busy. The first change is still reported at once.
                let min_report_gap = Duration::from_millis(2000);
                let mut last_report: Option<Instant> = None;

                while !stop_bg.load(Ordering::Acquire) {
                    // Without anything to report this sleeps until something happens; dropping
                    // the watcher closes the channel.
                    let received = if last_event.is_some() {
                        rx.recv_timeout(Duration::from_millis(30))
                    } else {
                        rx.recv().map_err(|_| mpsc::RecvTimeoutError::Disconnected)
                    };
                    match received {
                        Ok(Ok(event)) => {
                            // Lost events (queue overflow): rescan without specific names.
                            let mut is_relevant = event.need_rescan();
                            if is_relevant {
                                changed.lost_some();
                            }
                            let is_content_event = match event.kind {
                                EventKind::Create(_) | EventKind::Remove(_) => true,
                                EventKind::Modify(kind) => {
                                    !matches!(kind, ModifyKind::Metadata(_))
                                }
                                _ => false,
                            };
                            if is_content_event {
                                for p in event.paths {
                                    if p.file_name().is_some_and(|n| {
                                        should_report_watch_file(
                                            &n.to_string_lossy(),
                                            &recent_self_write,
                                        )
                                    }) {
                                        changed.add(p);
                                        is_relevant = true;
                                    }
                                }
                            }
                            if is_relevant {
                                let now = Instant::now();
                                last_event = Some(now);
                                first_event.get_or_insert(now);
                            }
                        }
                        Ok(Err(_)) => {}
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }

                    if (last_event.is_some_and(|t| t.elapsed() >= debounce)
                        || first_event.is_some_and(|t| t.elapsed() >= max_delay))
                        && last_report.is_none_or(|t| t.elapsed() >= min_report_gap)
                    {
                        last_report = Some(Instant::now());
                        last_event = None;
                        first_event = None;
                        if !stop_bg.load(Ordering::Acquire) {
                            changed.report(&on_change);
                        }
                    }
                }
            })
            .ok()?;

        Some(Self {
            stop_flag,
            watcher: Some(watcher),
            handle: Some(handle),
        })
    }
}

impl Drop for FolderWatcher {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        // Drop the notify watcher FIRST so the mpsc sender closes and wakes `rx.recv_timeout` immediately!
        self.watcher = None;
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

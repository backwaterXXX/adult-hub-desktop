//! Download queue, active task slot and the completed-history bookkeeping.
use adult_hub_client::TvItem;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::format_download_eta;
use super::task::{DownloadStatus, DownloadTask, run_download_task};

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CompletedDownloadItem {
    pub item_id: String,
    pub title: String,
    pub file_path: PathBuf,
    pub file_size_bytes: u64,
}

#[derive(Clone)]
pub struct DownloadManager {
    pub(super) queue: Arc<Mutex<VecDeque<Arc<DownloadTask>>>>,
    active_task: Arc<Mutex<Option<Arc<DownloadTask>>>>,
    history: Arc<Mutex<Vec<CompletedDownloadItem>>>,
    speed_samples: Arc<Mutex<VecDeque<(Instant, u64)>>>,
    smoothed_speed_bps: Arc<Mutex<f64>>,
    last_speed_calc: Arc<Mutex<Instant>>,
}

impl Default for DownloadManager {
    fn default() -> Self {
        Self::new()
    }
}

impl DownloadManager {
    pub fn new() -> Self {
        Self {
            queue: Arc::new(Mutex::new(VecDeque::new())),
            active_task: Arc::new(Mutex::new(None)),
            history: Arc::new(Mutex::new(Vec::new())),
            speed_samples: Arc::new(Mutex::new(VecDeque::new())),
            smoothed_speed_bps: Arc::new(Mutex::new(0.0)),
            last_speed_calc: Arc::new(Mutex::new(Instant::now())),
        }
    }

    pub fn is_downloading(&self) -> bool {
        let lock = self
            .active_task
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(task) = lock.as_ref() {
            let status = task
                .status
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            matches!(
                *status,
                DownloadStatus::Preparing | DownloadStatus::Downloading | DownloadStatus::Paused
            )
        } else {
            false
        }
    }

    pub fn is_active_or_queued_for_item(&self, item_id: &str) -> bool {
        if let Some(task) = self.current_task() {
            if task.item_id == item_id {
                let status = task
                    .status
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if matches!(
                    *status,
                    DownloadStatus::Preparing
                        | DownloadStatus::Downloading
                        | DownloadStatus::Paused
                ) {
                    return true;
                }
            }
        }
        let queue = self
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        queue.iter().any(|t| t.item_id == item_id)
    }

    pub fn cancel(&self) {
        let lock = self
            .active_task
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(task) = lock.as_ref() {
            task.resume_pending.store(false, Ordering::SeqCst);
            task.cancel_flag.store(true, Ordering::SeqCst);
            if let Ok(mut child_lock) = task.child_process.lock() {
                if let Some(mut child) = child_lock.take() {
                    let _ = child.kill();
                }
            }
            let mut st = task
                .status
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *st = DownloadStatus::Error("Download cancelled".to_string());
            let _ = std::fs::remove_file(&task.temp_path);
            adult_hub_client::PartFileMetadata::remove_sidecar(&task.temp_path);
        }
        self.speed_samples
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        *self
            .smoothed_speed_bps
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = 0.0;
    }

    /// Cancel the active download and immediately advance the queue (needed when
    /// the active task is paused and no worker thread is running to advance it).
    pub fn cancel_and_advance(&self, ctx: &crate::context::AppContext) {
        self.cancel();
        self.advance_queue_if_idle(ctx);
    }

    pub fn cancel_queued(&self, item_id: &str) {
        let mut q = self
            .queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        q.retain(|t| t.item_id != item_id);
    }

    pub fn pause(&self) {
        let lock = self
            .active_task
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(task) = lock.as_ref() {
            task.resume_pending.store(false, Ordering::SeqCst);
            task.pause_flag.store(true, Ordering::SeqCst);
            *task
                .status
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = DownloadStatus::Paused;
        }
    }

    pub fn resume(&self, ctx: &crate::context::AppContext) {
        let task = self.current_task();
        if let Some(task) = task {
            let is_paused = {
                let st = task
                    .status
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                matches!(*st, DownloadStatus::Paused)
            };
            if is_paused {
                task.pause_flag.store(false, Ordering::SeqCst);
                task.cancel_flag.store(false, Ordering::SeqCst);
                *task
                    .status
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = DownloadStatus::Preparing;
                if task
                    .worker_active
                    .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok()
                {
                    let mgr = self.clone();
                    let task_clone = task.clone();
                    let ctx_clone = ctx.clone();
                    std::thread::spawn(move || {
                        run_download_task(&ctx_clone, task_clone, mgr);
                    });
                } else {
                    // Previous worker is still unwinding (e.g., blocked in read/wait);
                    // it will respawn on exit via WorkerGuard.
                    task.resume_pending.store(true, Ordering::SeqCst);
                }
            }
        }
    }

    pub fn enqueue_task_with_rendition(
        &self,
        ctx: &crate::context::AppContext,
        item: &TvItem,
        target_path: PathBuf,
        rendition_id: Option<String>,
    ) {
        if self.is_active_or_queued_for_item(&item.id) {
            return;
        }

        let temp_path = target_path.with_extension(format!(
            "{}.part",
            target_path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("mp4")
        ));

        let task = Arc::new(DownloadTask {
            item_id: item.id.clone(),
            item_title: item.title.clone(),
            target_path,
            temp_path,
            bytes_downloaded: Arc::new(AtomicU64::new(0)),
            total_bytes: Arc::new(AtomicU64::new(0)),
            expected_total_bytes: Arc::new(AtomicU64::new(0)),
            cancel_flag: Arc::new(AtomicBool::new(false)),
            pause_flag: Arc::new(AtomicBool::new(false)),
            supports_range: Arc::new(AtomicBool::new(false)),
            rendition_id,
            status: Arc::new(Mutex::new(DownloadStatus::Queued)),
            child_process: Arc::new(Mutex::new(None)),
            worker_active: Arc::new(AtomicBool::new(false)),
            resume_pending: Arc::new(AtomicBool::new(false)),
        });

        {
            let mut q = self
                .queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            q.push_back(task);
        }

        self.advance_queue_if_idle(ctx);
    }

    pub fn advance_queue_if_idle(&self, ctx: &crate::context::AppContext) {
        let mut active = self
            .active_task
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let is_idle = match active.as_ref() {
            None => true,
            Some(t) => {
                let st = t
                    .status
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                matches!(
                    *st,
                    DownloadStatus::Idle
                        | DownloadStatus::Completed { .. }
                        | DownloadStatus::Error(_)
                )
            }
        };

        if is_idle {
            let mut q = self
                .queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(next_task) = q.pop_front() {
                *next_task
                    .status
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = DownloadStatus::Preparing;
                *active = Some(next_task.clone());
                drop(active);
                drop(q);

                self.speed_samples
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clear();
                *self
                    .smoothed_speed_bps
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = 0.0;
                *self
                    .last_speed_calc
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Instant::now();

                next_task.worker_active.store(true, Ordering::SeqCst);
                let mgr = self.clone();
                let ctx_clone = ctx.clone();
                std::thread::spawn(move || {
                    run_download_task(&ctx_clone, next_task, mgr);
                });
            }
        }
    }

    pub fn current_task(&self) -> Option<Arc<DownloadTask>> {
        self.active_task
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn queued_tasks(&self) -> Vec<Arc<DownloadTask>> {
        self.queue
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .cloned()
            .collect()
    }

    pub fn history_items(&self) -> Vec<CompletedDownloadItem> {
        self.history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn add_history_item(&self, item: CompletedDownloadItem) {
        let mut hist = self
            .history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        hist.retain(|h| h.item_id != item.item_id && h.file_path != item.file_path);
        hist.insert(0, item);
        if hist.len() > 30 {
            hist.truncate(30);
        }
    }

    #[allow(dead_code)]
    pub fn set_task(&self, task: Arc<DownloadTask>) {
        *self
            .active_task
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(task);
        self.speed_samples
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        *self
            .smoothed_speed_bps
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = 0.0;
        *self
            .last_speed_calc
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Instant::now();
    }

    #[allow(dead_code)]
    pub fn clear_task(&self) {
        *self
            .active_task
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        self.speed_samples
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        *self
            .smoothed_speed_bps
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = 0.0;
    }

    /// Sample downloaded bytes and calculate smoothed speed over a short rolling window (~2-3s).
    /// Updates the calculated speed roughly once per second.
    pub fn sample_speed(&self, current_bytes: u64, total_bytes: u64) -> (f64, Option<String>) {
        let now = Instant::now();
        let mut samples = self
            .speed_samples
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        samples.push_back((now, current_bytes));

        // Retain samples within the last 2.5 seconds
        while let Some(&(time, _)) = samples.front() {
            if now.duration_since(time) > Duration::from_millis(2500) && samples.len() > 2 {
                samples.pop_front();
            } else {
                break;
            }
        }

        let mut last_calc = self
            .last_speed_calc
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut smoothed = self
            .smoothed_speed_bps
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        if now.duration_since(*last_calc) >= Duration::from_millis(900) || *smoothed == 0.0 {
            if let (Some(&(oldest_time, oldest_bytes)), Some(&(newest_time, newest_bytes))) =
                (samples.front(), samples.back())
            {
                let dt = newest_time.duration_since(oldest_time).as_secs_f64();
                if dt >= 0.3 && newest_bytes >= oldest_bytes {
                    let instant_speed = (newest_bytes - oldest_bytes) as f64 / dt;
                    if *smoothed == 0.0 {
                        *smoothed = instant_speed;
                    } else {
                        // Exponential moving average (70% new, 30% previous)
                        *smoothed = *smoothed * 0.3 + instant_speed * 0.7;
                    }
                    *last_calc = now;
                }
            }
        }

        let current_speed = *smoothed;
        let eta = if total_bytes > current_bytes && current_speed >= 1024.0 {
            format_download_eta(total_bytes - current_bytes, current_speed)
        } else {
            None
        };

        (current_speed, eta)
    }
}

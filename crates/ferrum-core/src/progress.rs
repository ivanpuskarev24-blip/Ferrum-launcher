use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Общий индикатор прогресса: пишут фоновые задачи, читает GUI.
#[derive(Default)]
pub struct Progress {
    total: AtomicU64,
    done: AtomicU64,
    label: Mutex<String>,
}

pub type SharedProgress = Arc<Progress>;

impl Progress {
    pub fn new() -> SharedProgress {
        Arc::new(Progress::default())
    }
    pub fn reset(&self, label: &str) {
        self.total.store(0, Ordering::Relaxed);
        self.done.store(0, Ordering::Relaxed);
        self.set_label(label);
    }
    pub fn set_label(&self, s: &str) {
        *self.label.lock().unwrap() = s.to_string();
    }
    pub fn label(&self) -> String {
        self.label.lock().unwrap().clone()
    }
    pub fn add_total(&self, n: u64) {
        self.total.fetch_add(n, Ordering::Relaxed);
    }
    pub fn add_done(&self, n: u64) {
        self.done.fetch_add(n, Ordering::Relaxed);
    }
    pub fn fraction(&self) -> f32 {
        let t = self.total.load(Ordering::Relaxed);
        if t == 0 {
            return 0.0;
        }
        (self.done.load(Ordering::Relaxed) as f32 / t as f32).min(1.0)
    }
}

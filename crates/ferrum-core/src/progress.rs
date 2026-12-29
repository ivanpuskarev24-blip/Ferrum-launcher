use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Общий индикатор прогресса: пишут фоновые задачи, читает GUI.
#[derive(Default)]
pub struct Progress {
    total: AtomicU64,
    done: AtomicU64,
    files_total: AtomicU64,
    files_done: AtomicU64,
    label: Mutex<String>,
    speed_samples: Mutex<VecDeque<(Instant, u64)>>,
    parent: Option<Arc<Progress>>,
}

pub type SharedProgress = Arc<Progress>;

/// Снимок для отрисовки (всё считается в одном месте).
#[derive(Clone, Debug, Default)]
pub struct ProgressSnapshot {
    pub label: String,
    /// 0.0..=1.0
    pub fraction: f32,
    /// Размеры неизвестны — рисуем «бегущую» полоску.
    pub indeterminate: bool,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub files_done: u64,
    pub files_total: u64,
    /// Скорость передачи за скользящее двухсекундное окно, байт/с (0 — пока неизвестна).
    pub speed_bps: f64,
}

impl Progress {
    pub fn new() -> SharedProgress {
        Arc::new(Progress::default())
    }
    pub fn reset(&self, label: &str) {
        self.total.store(0, Ordering::Relaxed);
        self.done.store(0, Ordering::Relaxed);
        self.files_total.store(0, Ordering::Relaxed);
        self.files_done.store(0, Ordering::Relaxed);
        self.speed_samples.lock().unwrap().clear();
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
    /// Устанавливает размер одиночной загрузки, если общий размер ещё не задан.
    pub fn set_total_if_empty(&self, n: u64) {
        if n == 0 { return; }
        let _ = self.total.compare_exchange(0, n, Ordering::Relaxed, Ordering::Relaxed);
        if let Some(parent) = &self.parent { parent.set_total_if_empty(n); }
    }
    pub fn add_done(&self, n: u64) {
        self.done.fetch_add(n, Ordering::Relaxed);
        if n > 0 {
            let now = Instant::now();
            let mut samples = self.speed_samples.lock().unwrap();
            samples.push_back((now, n));
            while samples.front().is_some_and(|(at, _)| now.duration_since(*at) > Duration::from_secs(2)) {
                samples.pop_front();
            }
        }
        if let Some(p) = &self.parent { p.add_done(n); }
    }
    /// Счётчик одной попытки загрузки: байты видны и в общем, а неудачную попытку можно вычесть.
    pub fn child(parent: Option<&SharedProgress>) -> SharedProgress {
        Arc::new(Progress { parent: parent.cloned(), ..Progress::default() })
    }
    pub fn done_bytes(&self) -> u64 {
        self.done.load(Ordering::Relaxed)
    }
    pub fn rollback(&self) {
        let mine = self.done.swap(0, Ordering::Relaxed);
        let mut p = self.parent.clone();
        while let Some(x) = p {
            x.done.fetch_sub(mine, Ordering::Relaxed);
            p = x.parent.clone();
        }
    }
    pub fn add_files(&self, n: u64) {
        self.files_total.fetch_add(n, Ordering::Relaxed);
    }
    pub fn file_done(&self) {
        self.files_done.fetch_add(1, Ordering::Relaxed);
    }

    /// Доля выполненного: по байтам и по файлам берётся меньшая (размеры у части файлов могут быть неизвестны).
    pub fn fraction(&self) -> f32 {
        self.snapshot().fraction
    }

    pub fn snapshot(&self) -> ProgressSnapshot {
        let (bt, bd) = (self.total.load(Ordering::Relaxed), self.done.load(Ordering::Relaxed));
        let (ft, fd) = (self.files_total.load(Ordering::Relaxed), self.files_done.load(Ordering::Relaxed));
        let by_bytes = if bt > 0 { Some((bd as f32 / bt as f32).min(1.0)) } else { None };
        let by_files = if ft > 0 { Some((fd as f32 / ft as f32).min(1.0)) } else { None };
        let fraction = match (by_bytes, by_files) {
            (Some(a), Some(b)) => a.min(b),
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => 0.0,
        };
        // Скользящее окно вместо среднего с момента старта: простои между этапами не искажают скорость.
        let speed = {
            let now = Instant::now();
            let mut samples = self.speed_samples.lock().unwrap();
            while samples.front().is_some_and(|(at, _)| now.duration_since(*at) > Duration::from_secs(2)) { samples.pop_front(); }
            let bytes: u64 = samples.iter().map(|(_, n)| *n).sum();
            let elapsed = samples.front().map(|(at, _)| now.duration_since(*at).as_secs_f64()).unwrap_or(0.0);
            if elapsed >= 0.3 { bytes as f64 / elapsed } else { 0.0 }
        };
        ProgressSnapshot {
            label: self.label(),
            fraction,
            indeterminate: bt == 0 && ft == 0,
            bytes_done: bd,
            bytes_total: bt,
            files_done: fd,
            files_total: ft,
            speed_bps: speed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_attempt_is_not_counted_twice() {
        let p = Progress::new();
        let a = Progress::child(Some(&p));
        a.add_done(40);
        assert_eq!(p.done_bytes(), 40);
        a.rollback();
        assert_eq!(p.done_bytes(), 0);
    }

    #[test]
    fn discovers_unknown_download_size_without_overwriting_known_totals() {
        let p = Progress::new();
        p.set_total_if_empty(1234);
        assert_eq!(p.snapshot().bytes_total, 1234);
        p.add_total(500);
        p.set_total_if_empty(9999);
        assert_eq!(p.snapshot().bytes_total, 1734);
    }

    #[test]
    fn fraction_uses_the_smaller_estimate() {
        let p = Progress::new();
        assert!(p.snapshot().indeterminate);
        p.reset("t");
        p.add_total(100);
        p.add_files(10);
        p.add_done(100); // размеры были неточными: байты «закончились»
        for _ in 0..5 {
            p.file_done();
        }
        let s = p.snapshot();
        assert!(!s.indeterminate);
        assert!((s.fraction - 0.5).abs() < 1e-6, "{}", s.fraction);
        for _ in 0..5 {
            p.file_done();
        }
        assert!((p.fraction() - 1.0).abs() < 1e-6);
        p.reset("again");
        assert!(p.snapshot().indeterminate && p.fraction() == 0.0);
    }
}

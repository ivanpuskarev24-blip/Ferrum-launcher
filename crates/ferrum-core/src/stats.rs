//! Статистика игровых сессий для «Итогов года». Хранится только на этом компьютере,
//! в скрытой папке `.stats` внутри данных лаунчера.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::instance::Instance;
use crate::paths::Paths;

/// Дни и месяцы считаются по московскому времени.
const UTC_OFFSET: i64 = 3 * 3600;
const HEARTBEAT_SECS: u64 = 60;

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Session {
    /// Начало, секунды Unix.
    pub start: u64,
    pub secs: u64,
    pub instance: String,
    pub mc: String,
    pub loader: String,
    #[serde(default)]
    pub crashed: bool,
}

fn dir(paths: &Paths) -> PathBuf {
    paths.root.join(".stats")
}

fn file(paths: &Paths) -> PathBuf {
    dir(paths).join("sessions.json")
}

pub fn load(paths: &Paths) -> Vec<Session> {
    std::fs::read(file(paths)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// Добавляет сессию или обновляет начатую в ту же секунду.
pub fn record(paths: &Paths, session: &Session) -> std::io::Result<()> {
    let folder = dir(paths);
    if !folder.exists() {
        std::fs::create_dir_all(&folder)?;
        hide(&folder);
    }
    let path = file(paths);
    let mut all: Vec<Session> = match std::fs::read(&path) {
        Ok(bytes) => match serde_json::from_slice(&bytes) {
            Ok(list) => list,
            // Повреждённый файл не затираем: откладываем копию и начинаем новый.
            Err(_) => {
                std::fs::rename(&path, folder.join(format!("sessions-broken-{}.json", session.start)))?;
                Vec::new()
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e),
    };
    match all.iter_mut().find(|s| s.start == session.start) {
        Some(old) => *old = session.clone(),
        None => all.push(session.clone()),
    }
    let tmp = folder.join("sessions.tmp");
    std::fs::write(&tmp, serde_json::to_vec(&all)?)?;
    std::fs::rename(tmp, path)
}

#[cfg(windows)]
fn hide(path: &std::path::Path) {
    use std::os::windows::process::CommandExt;
    // CREATE_NO_WINDOW: без мелькающей консоли
    let _ = std::process::Command::new("attrib").arg("+h").arg(path).creation_flags(0x0800_0000).status();
}

#[cfg(not(windows))]
fn hide(_path: &std::path::Path) {} // точка в имени уже делает папку скрытой

/// Следит за одной запущенной игрой и периодически сохраняет прогресс,
/// чтобы сессия не пропала, если лаунчер закроют раньше игры.
pub struct Tracker {
    paths: Paths,
    session: Session,
    began: Instant,
    saved: Instant,
}

impl Tracker {
    pub fn start(paths: &Paths, inst: &Instance) -> Tracker {
        let now = Instant::now();
        let session = Session {
            start: SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
            secs: 0,
            instance: inst.name.clone(),
            mc: inst.mc_version.clone(),
            loader: inst.loader.label().to_string(),
            crashed: false,
        };
        Tracker { paths: paths.clone(), session, began: now, saved: now }
    }

    pub fn beat(&mut self) {
        if self.saved.elapsed().as_secs() >= HEARTBEAT_SECS {
            self.save();
        }
    }

    pub fn finish(mut self, crashed: bool) {
        self.session.crashed = crashed;
        self.save();
    }

    fn save(&mut self) {
        self.saved = Instant::now();
        self.session.secs = self.began.elapsed().as_secs();
        // статистика не должна мешать игре: ошибку записи пропускаем
        let _ = record(&self.paths, &self.session);
    }
}

/// (год, месяц 1–12, день) по числу дней от 1970-01-01.
pub fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

#[derive(Default, Clone, Debug)]
pub struct Summary {
    pub total_secs: u64,
    pub sessions: usize,
    pub crashes: usize,
    pub active_days: usize,
    /// Самая длинная серия дней подряд.
    pub streak: usize,
    pub longest: Option<Session>,
    /// (день, месяц) самой долгой сессии.
    pub longest_date: (u32, u32),
    pub months: [u64; 12],
    pub weekdays: [u64; 7],
    pub hours: [u64; 24],
    /// По убыванию времени.
    pub instances: Vec<(String, u64)>,
    pub versions: Vec<(String, u64)>,
}

pub fn summarize(sessions: &[Session], year: i64) -> Summary {
    let mut out = Summary::default();
    let mut days = BTreeSet::new();
    let (mut instances, mut versions) = (BTreeMap::new(), BTreeMap::new());
    for s in sessions {
        let local = s.start as i64 + UTC_OFFSET;
        let day = local.div_euclid(86_400);
        let (y, month, date) = civil(day);
        if y != year || s.secs == 0 {
            continue;
        }
        out.total_secs += s.secs;
        out.sessions += 1;
        out.crashes += usize::from(s.crashed);
        days.insert(day);
        out.months[month as usize - 1] += s.secs;
        out.weekdays[(day + 3).rem_euclid(7) as usize] += s.secs; // 0 — понедельник
        out.hours[(local.rem_euclid(86_400) / 3600) as usize] += s.secs;
        *instances.entry(s.instance.clone()).or_insert(0) += s.secs;
        *versions.entry(format!("{} {}", s.loader, s.mc)).or_insert(0) += s.secs;
        if out.longest.as_ref().is_none_or(|l| s.secs > l.secs) {
            out.longest = Some(s.clone());
            out.longest_date = (date, month);
        }
    }
    out.active_days = days.len();
    let (mut run, mut previous) = (0, None);
    for day in days {
        run = if previous == Some(day - 1) { run + 1 } else { 1 };
        out.streak = out.streak.max(run);
        previous = Some(day);
    }
    let sorted = |map: BTreeMap<String, u64>| {
        let mut list: Vec<_> = map.into_iter().collect();
        list.sort_by(|a, b| b.1.cmp(&a.1));
        list
    };
    out.instances = sorted(instances);
    out.versions = sorted(versions);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const JAN_1_2027_MSK: u64 = 1_798_750_800;

    fn session(start: u64, secs: u64, instance: &str) -> Session {
        Session { start, secs, instance: instance.into(), mc: "1.20.1".into(), loader: "Forge".into(), crashed: false }
    }

    #[test]
    fn year_summary() {
        let list = [
            session(JAN_1_2027_MSK - 1, 999, "прошлый год"),
            session(JAN_1_2027_MSK, 3600, "A"),
            session(JAN_1_2027_MSK + 86_400, 7200, "B"),
            session(JAN_1_2027_MSK + 40 * 86_400, 1800, "A"),
        ];
        let s = summarize(&list, 2027);
        assert_eq!((s.total_secs, s.sessions, s.active_days, s.streak), (12_600, 3, 3, 2));
        assert_eq!((s.months[0], s.months[1]), (10_800, 1800));
        assert_eq!(s.longest.unwrap().instance, "B");
        assert_eq!(s.longest_date, (2, 1));
        assert_eq!(s.instances[0], ("B".to_string(), 7200));
        assert_eq!(s.weekdays[4], 3600); // 1 января 2027 — пятница
    }

    #[test]
    fn heartbeat_updates_the_same_session() {
        let root = std::env::temp_dir().join(format!("ferrum-test-stats-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths::at(root.clone());
        record(&paths, &session(100, 60, "A")).unwrap();
        record(&paths, &session(100, 120, "A")).unwrap();
        record(&paths, &session(500, 30, "A")).unwrap();
        assert_eq!(load(&paths).iter().map(|s| s.secs).collect::<Vec<_>>(), [120, 30]);
        let _ = std::fs::remove_dir_all(&root);
    }
}

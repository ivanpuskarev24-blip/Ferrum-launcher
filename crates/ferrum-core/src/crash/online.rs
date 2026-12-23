//! Правила из интернета: `rules.json` в репозитории лаунчера. Новая ошибка описывается один раз —
//! и её узнают лаунчеры всех пользователей без нового релиза. Правила только подсказывают, файлы они не трогают.

use super::{Action, Confidence, CrashInput, Finding, RepairPlan};
use crate::paths::Paths;
use serde::Deserialize;

const MAX_BYTES: usize = 512 * 1024;
const MAX_RULES: usize = 500;

#[derive(Deserialize, Debug)]
pub struct Rule {
    /// Регулярное выражение по логу и краш-репорту.
    pub pattern: String,
    pub title: String,
    pub advice: String,
}

fn cache_file(paths: &Paths) -> std::path::PathBuf {
    paths.cache_dir().join("rules.json")
}

/// Скачивает свежие правила; при любой ошибке остаётся прошлая копия.
pub async fn refresh(paths: &Paths, c: &reqwest::Client, repo: &str) {
    let repo = repo.trim();
    if repo.is_empty() {
        return;
    }
    let url = format!("https://raw.githubusercontent.com/{repo}/main/rules.json");
    let Ok(resp) = c.get(url).timeout(std::time::Duration::from_secs(15)).send().await else { return };
    let Ok(resp) = resp.error_for_status() else { return };
    if resp.content_length().is_some_and(|l| l > MAX_BYTES as u64) {
        return;
    }
    let Ok(text) = resp.text().await else { return };
    if text.len() > MAX_BYTES || serde_json::from_str::<Vec<Rule>>(&text).is_err() {
        return;
    }
    let _ = std::fs::create_dir_all(paths.cache_dir());
    let _ = std::fs::write(cache_file(paths), text);
}

pub fn load(paths: &Paths) -> Vec<Rule> {
    std::fs::read_to_string(cache_file(paths)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

pub fn apply(plan: &mut RepairPlan, rules: &[Rule], input: &CrashInput) {
    let text = format!("{}\n{}", input.crash_report.as_deref().unwrap_or(""), input.log);
    for r in rules.iter().take(MAX_RULES) {
        let Ok(re) = regex::RegexBuilder::new(&r.pattern).size_limit(1 << 20).build() else { continue };
        if re.is_match(&text) {
            plan.findings.insert(0, Finding {
                id: "online-rule",
                title: r.title.clone(),
                details: r.advice.clone(),
                confidence: Confidence::Medium,
                actions: vec![Action::Advice { text: r.advice.clone() }],
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn online_rule_matches_log() {
        let rules = vec![
            Rule { pattern: "BoomError".into(), title: "T".into(), advice: "A".into() },
            Rule { pattern: "(".into(), title: "bad".into(), advice: "bad".into() },
        ];
        let input = CrashInput { log: "x BoomError y".into(), ..Default::default() };
        let mut plan = RepairPlan::default();
        apply(&mut plan, &rules, &input);
        assert_eq!(plan.findings.len(), 1);
        assert_eq!(plan.findings[0].title, "T");
    }
}

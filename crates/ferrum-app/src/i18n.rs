//! Язык интерфейса (RU/EN): строки в коде написаны по-русски, для английского ищется перевод в словаре.
//! Нет перевода — показывается русский текст.
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

static EN: AtomicBool = AtomicBool::new(false);

pub fn set_lang(code: &str) {
    EN.store(code == "en", Ordering::Relaxed);
}

pub fn is_en() -> bool {
    EN.load(Ordering::Relaxed)
}

fn dict() -> &'static HashMap<&'static str, &'static str> {
    static D: OnceLock<HashMap<&'static str, &'static str>> = OnceLock::new();
    D.get_or_init(|| crate::i18n_en::EN_DICT.iter().copied().collect())
}

pub fn tr(s: &str) -> String {
    if is_en() {
        if let Some(t) = dict().get(s) {
            return (*t).to_string();
        }
    }
    s.to_string()
}

/// Английский шаблон для русского `format!`-шаблона (если перевод есть).
pub fn en_template(tpl: &str) -> Option<&'static str> {
    if is_en() {
        dict().get(tpl).copied()
    } else {
        None
    }
}

/// Подставляет аргументы в шаблон из пустых `{}` (`{{` и `}}` — скобки как есть).
pub fn fmt_dyn(tpl: &str, args: &[String]) -> String {
    let mut out = String::with_capacity(tpl.len() + 16);
    let mut it = tpl.chars().peekable();
    let mut n = 0;
    while let Some(c) = it.next() {
        match (c, it.peek().copied()) {
            ('{', Some('{')) => {
                it.next();
                out.push('{');
            }
            ('}', Some('}')) => {
                it.next();
                out.push('}');
            }
            ('{', Some('}')) => {
                it.next();
                if let Some(a) = args.get(n) {
                    out.push_str(a);
                }
                n += 1;
            }
            _ => out.push(c),
        }
    }
    out
}

/// Как `format!`, но на английском берёт перевод шаблона из словаря. Шаблон — только с пустыми `{}`.
#[macro_export]
macro_rules! tf {
    ($fmt:literal $(, $arg:expr)* $(,)?) => {{
        match $crate::i18n::en_template($fmt) {
            Some(t) => $crate::i18n::fmt_dyn(t, &[$(format!("{}", $arg)),*]),
            None => format!($fmt $(, $arg)*),
        }
    }};
}

#[cfg(test)]
mod tests {
    use super::fmt_dyn;

    #[test]
    fn dyn_format() {
        assert_eq!(fmt_dyn("a {} b {{x}} {}", &["1".into(), "2".into()]), "a 1 b {x} 2");
        assert_eq!(fmt_dyn("{}", &[]), "");
    }
}

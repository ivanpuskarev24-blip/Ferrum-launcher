//! Язык интерфейса: общая логика живёт в ядре (`ferrum_core::i18n`), здесь только словарь интерфейса.
pub use ferrum_core::i18n::*;

pub fn init() {
    register_dict(crate::i18n_en::EN_DICT);
}

pub mod client_off;
pub mod manifest;
pub mod scan;
pub mod sides;
pub mod sync;

use serde::{Deserialize, Serialize};

/// Где мод должен работать.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub enum Side {
    Both,
    Client,
    Server,
    Unknown,
}

impl Side {
    pub fn label(&self) -> String {
        match self {
            Side::Both => crate::i18n::tr("Клиент+сервер"),
            Side::Client => crate::i18n::tr("Только клиент"),
            Side::Server => crate::i18n::tr("Только сервер"),
            Side::Unknown => crate::i18n::tr("Не определён"),
        }
    }
}

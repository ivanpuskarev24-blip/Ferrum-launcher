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
    pub fn label(&self) -> &'static str {
        match self {
            Side::Both => "Клиент+сервер",
            Side::Client => "Только клиент",
            Side::Server => "Только сервер",
            Side::Unknown => "Не определён",
        }
    }
}

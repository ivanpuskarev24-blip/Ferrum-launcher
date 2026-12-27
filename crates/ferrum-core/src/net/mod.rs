//! Сеть «в стиле Radmin», но без драйверов и админ-прав: P2P-туннель для Minecraft
//! (QUIC + пробитие NAT, при необходимости через relay) и LAN-маячок.
pub mod authstub;
pub mod friends;
pub mod join;
pub mod lan;
pub mod share;
pub mod tunnel;

//! A small, quiet bulletin board and network observatory for MeshCore.

pub mod auth;
pub mod bbs;
pub mod bluetooth;
pub mod config;
pub mod engine;
pub mod mesh;
pub mod plugin;
pub mod proto;
pub mod publish;
pub mod service;
pub mod store;
pub mod text;

/// Log one line to stderr, where systemd picks it up. Never pass message text.
#[macro_export]
macro_rules! log {
    ($($a:tt)*) => { eprintln!($($a)*) };
}

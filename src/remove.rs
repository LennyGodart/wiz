//! Löschen, mit und ohne Papierkorb. Verknüpfungen auf andere Ordner werden nur selbst entfernt,
//! ihr Ziel bleibt unberührt. Ist etwas gesperrt, sagt wiz, welches Programm es offen hat.
use crate::sys;
use std::sync::atomic::{AtomicBool, AtomicU64};

#[cfg(windows)]
#[path = "windows/remove.rs"]
mod os;
#[cfg(not(windows))]
#[path = "linux/remove.rs"]
mod os;
pub use os::{forever, to_bin};

#[derive(Default)]
pub struct Job {
    /// gelöschte Dateien
    pub done: AtomicU64,
    pub stop: AtomicBool,
}

/// Was übrig geblieben ist und warum.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Trouble {
    /// erster Pfad, der nicht ging
    pub path: String,
    pub why: String,
    pub left: u64,
    /// Programme, die `path` offen haben
    pub users: Vec<sys::User>,
    pub stopped: bool,
}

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
#[cfg(not(windows))]
use os::forever as once;
#[cfg(windows)]
use os::once;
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

/// Viele auf einmal endgültig löschen; bei `true` nur den Inhalt des Ordners. Was gerade benutzt
/// wird, bleibt ohne Rückfrage liegen und steht danach in `Trouble::left`.
pub fn sweep(list: &[(String, bool)], job: &Job) -> Result<(), Trouble> {
    let mut all: Option<Trouble> = None;
    let mut go = |path: &str| {
        let Err(t) = once(path, job) else { return true };
        let stopped = t.stopped;
        match &mut all {
            Some(a) => (a.left, a.stopped) = (a.left + t.left, stopped),
            None => all = Some(t),
        }
        !stopped
    };
    'all: for (path, inside) in list {
        if !inside {
            if !go(path) {
                break;
            }
            continue;
        }
        // Ordner wie der Papierkorb brauchen ihre desktop.ini
        for e in std::fs::read_dir(path).into_iter().flatten().flatten().filter(|e| !e.file_name().eq_ignore_ascii_case("desktop.ini")) {
            if !go(&e.path().to_string_lossy()) {
                break 'all;
            }
        }
    }
    all.map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::Ordering::Relaxed;

    #[test]
    fn viele_auf_einmal() {
        let d = std::env::temp_dir().join(format!("wiz-viele-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        for p in ["speicher/a/1", "speicher/a/2", "speicher/desktop.ini", "ganz/x/1", "bleibt/1", "datei"] {
            let p = d.join(p);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, "1").unwrap();
        }
        let at = |p: &str| d.join(p).display().to_string();
        let job = Job::default();
        #[cfg(windows)]
        let held = {
            use std::os::windows::fs::OpenOptionsExt;
            fs::write(d.join("speicher/offen"), "1").unwrap();
            fs::OpenOptions::new().read(true).share_mode(1).open(d.join("speicher/offen")).unwrap()
        };
        let res = sweep(&[(at("speicher"), true), (at("ganz"), false), (at("datei"), false), (at("gibt es nicht"), true)], &job);
        #[cfg(windows)]
        {
            let t = res.unwrap_err();
            assert!(t.left == 1 && t.path.ends_with("offen") && !t.stopped, "{t:?}");
            drop(held);
        }
        #[cfg(not(windows))]
        assert_eq!(res, Ok(()));
        assert!(d.join("speicher/desktop.ini").exists() && !d.join("speicher/a").exists());
        assert!(!d.join("ganz").exists() && !d.join("datei").exists() && d.join("bleibt/1").exists());
        assert_eq!(job.done.load(Relaxed), 4);
        job.stop.store(true, Relaxed);
        assert!(sweep(&[(at("bleibt"), false)], &job).unwrap_err().stopped && d.join("bleibt/1").exists());
        fs::remove_dir_all(d).unwrap();
    }
}

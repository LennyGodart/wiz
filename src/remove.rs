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

impl Trouble {
    /// Zu dem, was vorher schon nicht ging, dazuzählen.
    pub fn after(self, first: Option<Trouble>) -> Trouble {
        match first {
            Some(a) => Trouble { left: a.left + self.left, stopped: self.stopped, ..a },
            None => self,
        }
    }
}

/// Eins von vielen endgültig löschen, `inside`: nur den Inhalt des Ordners. Was gerade benutzt
/// wird, bleibt ohne Rückfrage liegen und steht danach in `Trouble::left`. `note` ist die Datei, mit
/// der sich Windows im Papierkorb den alten Ort merkt: Sie geht erst, wenn wirklich alles weg ist.
pub fn sweep(path: &str, inside: bool, note: Option<&str>, job: &Job) -> Result<(), Trouble> {
    once(path, inside, job)?;
    note.map_or(Ok(()), |n| once(n, false, &Job::default()))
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
        let res = sweep(&at("speicher"), true, Some(&at("bleibt/1")), &job);
        #[cfg(windows)]
        {
            let t = res.unwrap_err();
            assert!(t.left == 1 && t.path.ends_with("offen") && !t.stopped, "{t:?}");
            assert!(d.join("bleibt/1").exists(), "die Notiz ging, obwohl etwas übrig ist");
            drop(held);
            // jetzt geht alles, und die Notiz auch
            fs::write(d.join("notiz"), "1").unwrap();
            assert_eq!(sweep(&at("speicher"), true, Some(&at("notiz")), &Job::default()), Ok(()));
            assert!(!d.join("notiz").exists());
        }
        #[cfg(not(windows))]
        {
            assert_eq!(res, Ok(()));
            assert!(!d.join("bleibt/1").exists());
            fs::write(d.join("bleibt/1"), "1").unwrap();
        }
        // eine Datei hat keinen Inhalt zum Leeren, dann geht sie selbst
        for (p, inside) in [("ganz", false), ("datei", true), ("gibt es nicht", true)] {
            assert_eq!(sweep(&at(p), inside, None, &job), Ok(()));
        }
        // Windows-Ordner wie der Papierkorb brauchen ihre desktop.ini
        assert!(d.join("speicher/desktop.ini").exists() == cfg!(windows) && !d.join("speicher/a").exists());
        assert!(!d.join("ganz").exists() && !d.join("datei").exists() && d.join("bleibt/1").exists());
        assert_eq!(job.done.load(Relaxed), if cfg!(windows) { 4 } else { 5 });
        job.stop.store(true, Relaxed);
        assert!(sweep(&at("bleibt"), false, None, &job).unwrap_err().stopped && d.join("bleibt/1").exists());
        fs::remove_dir_all(d).unwrap();
    }

    /// Wer einen Zwischenspeicher gegen eine Verknüpfung tauscht, darf damit nichts anderes leeren.
    #[test]
    fn leert_nicht_hinter_verknuepfungen() {
        let d = std::env::temp_dir().join(format!("wiz-leeren-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("fotos")).unwrap();
        fs::write(d.join("fotos/1.jpg"), "1").unwrap();
        let link = d.join("speicher");
        #[cfg(windows)]
        assert!(std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(&link).arg(d.join("fotos")).output().unwrap().status.success());
        #[cfg(not(windows))]
        std::os::unix::fs::symlink(d.join("fotos"), &link).unwrap();
        let t = sweep(&link.display().to_string(), true, None, &Job::default()).unwrap_err();
        assert_eq!((t.left, t.stopped), (1, false), "{t:?}");
        assert!(d.join("fotos/1.jpg").exists() && link.exists());
        // als Ganzes gelöscht verschwindet nur die Verknüpfung
        assert_eq!(sweep(&link.display().to_string(), false, None, &Job::default()), Ok(()));
        assert!(d.join("fotos/1.jpg").exists() && !link.exists());
        fs::remove_dir_all(d).unwrap();
    }
}

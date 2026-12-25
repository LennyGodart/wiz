//! Löschen, mit und ohne Papierkorb. Verknüpfungen auf andere Ordner werden nur selbst entfernt,
//! ihr Ziel bleibt unberührt. Ist etwas gesperrt, sagt wiz, welches Programm es offen hat.
use crate::sys;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, SystemTime};

#[cfg(windows)]
#[path = "windows/remove.rs"]
mod os;
#[cfg(not(windows))]
#[path = "linux/remove.rs"]
mod os;
use os::once;
pub use os::{all_to_bin, forever, restore, to_bin};

#[derive(Default)]
pub struct Job {
    /// gelöschte Dateien
    pub done: AtomicU64,
    pub stop: AtomicBool,
    /// solange davor noch einmal verglichen wird: wie viele Bytes davon geschafft sind
    pub look: crate::Progress,
}

impl Job {
    pub fn halt(&self) {
        self.stop.store(true, Relaxed);
        self.look.stop.store(true, Relaxed);
    }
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

/// Was aus vielen Dateien wurde, die gemeinsam in den Papierkorb sollten.
#[derive(Debug, Default)]
pub struct Batch {
    /// je Datei: ist weg
    pub gone: Vec<bool>,
    /// weg, aber nicht im Papierkorb
    pub lost: u64,
    /// im Fenster von Windows abgebrochen
    pub stopped: bool,
}

/// Das Laufwerk oder die Freigabe hinter diesem Ordner, 0: unbekannt. `None`: gerade nicht erreichbar.
pub fn volume(dir: &Path) -> Option<u64> {
    dir.is_dir().then(|| sys::file_id(&dir.display().to_string()).map_or(0, |id| id.0))
}

/// Zu welchen davon führt der Weg vom gescannten Ordner `root` inzwischen durch eine Verknüpfung? Beim Scan war
/// dort keine, durch solche geht wiz nicht. Gelöscht würde sonst etwas an einem ganz anderen Ort.
pub fn rerouted<'a>(paths: impl IntoIterator<Item = &'a str>, root: &Path) -> HashSet<&'a str> {
    let mut seen: HashMap<&Path, bool> = HashMap::new();
    let mut link = |p: &'a Path| *seen.entry(p).or_insert_with(|| std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink()));
    let mut up = |path: &'a str| Path::new(path).ancestors().skip(1).take_while(|p| p.starts_with(root) && *p != root).any(&mut link);
    paths.into_iter().filter(|p| up(p)).collect()
}
pub const REROUTED: &str = "der Weg dorthin führt jetzt durch eine Verknüpfung, bitte neu scannen";

/// So fängt `Trouble::why` an, wenn es an diesem Ort nur endgültig geht.
pub const NO_BIN: &str = "geht nicht in den Papierkorb";
/// Seit dem Scan verschwunden, ohne wiz.
pub const MISSING: &str = "war schon weg";
/// Sollte nie vorkommen, wiz hält Windows vorher auf.
pub const LOST: &str = "Windows hat es endgültig gelöscht statt in den Papierkorb gelegt";

impl Trouble {
    pub fn no_bin(&self) -> bool {
        self.why.starts_with(NO_BIN)
    }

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

/// In diesem Papierkorb von `since` bis `until` dazugekommen: alter Ort und die Notiz dazu, je Ort die neueste.
fn lately(bin: &Path, since: SystemTime, until: SystemTime) -> HashMap<String, PathBuf> {
    // manche Dateisysteme runden Zeiten auf zwei Sekunden
    let round = Duration::from_secs(2);
    let time = since - round..=until + round;
    let mut notes: Vec<_> = os::notes(bin).into_iter().filter_map(|p| Some((std::fs::metadata(&p).ok()?.modified().ok().filter(|t| time.contains(t))?, p))).collect();
    notes.sort();
    notes.into_iter().filter_map(|(_, p)| Some((os::key(&p)?, p))).collect()
}

/// Rückgängig: `paths` kamen von `since` bis `until` in den Papierkorb. Was später mit demselben Namen
/// dazukam, ist etwas anderes. Liefert, wie viele zurück sind und was beim ersten anderen im Weg war.
pub fn undo(paths: &[String], since: SystemTime, until: SystemTime) -> (usize, Option<String>) {
    let (mut seen, mut back, mut bad) = (HashMap::new(), 0, None);
    for p in paths {
        let res = os::bin_of(p).and_then(|(bin, key)| {
            let notes = seen.entry(bin.clone()).or_insert_with(|| lately(&bin, since, until));
            match notes.remove(&key) {
                Some(note) => restore(&note, p).map(|()| 1),
                // kam gar nicht erst weg
                None if std::fs::symlink_metadata(p).is_ok() => Ok(0),
                None => Err("liegt nicht mehr im Papierkorb".into()),
            }
        });
        match res {
            Ok(n) => back += n,
            Err(why) => _ = bad.get_or_insert(why),
        }
    }
    sys::refresh_bin();
    (back, bad)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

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
        // angehalten: weder der Ordner noch eine einzelne Datei
        for p in ["bleibt", "bleibt/1"] {
            assert!(sweep(&at(p), false, None, &job).unwrap_err().stopped && d.join("bleibt/1").exists());
        }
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
        assert!(crate::sys::quiet("cmd").args(["/c", "mklink", "/J"]).arg(&link).arg(d.join("fotos")).output().unwrap().status.success());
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

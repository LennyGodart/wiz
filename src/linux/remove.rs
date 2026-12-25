//! Löschen unter Linux. Jeder Schritt geht vom schon geöffneten Ordner aus, deshalb kann niemand
//! zwischendurch einen Ordner gegen eine Verknüpfung tauschen. Eingehängte Laufwerke sind tabu.
use super::{Batch, Job, Trouble, NO_BIN};
use crate::sys;
use rayon::prelude::*;
use rustix::fs::{self as rfs, AtFlags, Dir, FileType, Mode, OFlags, RenameFlags, ResolveFlags, CWD};
use rustix::io::Errno;
use std::ffi::{CString, OsStr};
use std::fs;
use std::io::{self, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;

struct Run<'a> {
    job: &'a Job,
    left: AtomicU64,
    /// das Erste, was nicht ging
    bad: Mutex<Option<(PathBuf, Errno)>>,
}

fn words(e: Errno) -> String {
    match e {
        Errno::ACCESS | Errno::PERM => "keine Berechtigung".into(),
        Errno::ROFS => "das Laufwerk ist schreibgeschützt".into(),
        Errno::BUSY => "wird vom System gerade benutzt".into(),
        Errno::NOTEMPTY => "der Ordner ist nicht leer".into(),
        Errno::LOOP => "dort liegt jetzt eine Verknüpfung".into(),
        Errno::XDEV => "dort beginnt ein anderes Laufwerk oder ein Schnappschuss".into(),
        e => io::Error::from(e).to_string(),
    }
}

/// Unterordner öffnen, ohne Verknüpfungen zu folgen oder auf ein anderes Laufwerk zu wechseln.
fn enter(parent: BorrowedFd, name: &CString) -> Result<OwnedFd, Errno> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    match rfs::openat2(parent, name, flags, Mode::empty(), ResolveFlags::NO_XDEV | ResolveFlags::NO_SYMLINKS) {
        // Kernel vor 5.6, oder ein Container verbietet den Aufruf
        Err(Errno::NOSYS | Errno::PERM) => {
            let fd = rfs::openat(parent, name, flags, Mode::empty())?;
            if rfs::fstat(&fd)?.st_dev != rfs::fstat(parent)?.st_dev { Err(Errno::XDEV) } else { Ok(fd) }
        }
        // btrfs: Schnappschüsse sind nicht eingehängt. In der Liste fehlen sie, also darf sie auch niemand ahnungslos löschen
        Ok(fd) if rfs::fstat(&fd)?.st_dev != rfs::fstat(parent)?.st_dev && sys::is_snapshot(fd.as_raw_fd()) => Err(Errno::XDEV),
        r => r,
    }
}

impl Run<'_> {
    fn check(&self, p: impl FnOnce() -> PathBuf, r: Result<(), Errno>) -> bool {
        match r {
            Ok(()) | Err(Errno::NOENT) => true,
            Err(e) => {
                self.left.fetch_add(1, Relaxed);
                self.bad.lock().unwrap().get_or_insert_with(|| (p(), e));
                false
            }
        }
    }

    fn file(&self, parent: BorrowedFd, name: &CString, at: &Path) -> bool {
        let ok = self.check(|| at.join(OsStr::from_bytes(name.as_bytes())), rfs::unlinkat(parent, name, AtFlags::empty()));
        self.job.done.fetch_add(ok as u64, Relaxed);
        ok
    }

    /// `at` ist der Ordner, in dem `name` liegt; er dient nur für Meldungen.
    /// `keep`: nur leeren, der Ordner selbst bleibt.
    fn dir(&self, parent: BorrowedFd, name: &CString, at: &Path, keep: bool) -> bool {
        if self.job.stop.load(Relaxed) {
            return false;
        }
        let p = at.join(OsStr::from_bytes(name.as_bytes()));
        let fd = match enter(parent, name) {
            Ok(fd) => fd,
            Err(e) => return self.check(|| p, Err(e)),
        };
        let (mut files, mut dirs, mut all) = (Vec::new(), Vec::new(), true);
        match Dir::read_from(&fd) {
            Ok(list) => {
                for e in list {
                    let e = match e {
                        Ok(e) => e,
                        Err(e) => {
                            all &= self.check(|| p.clone(), Err(e));
                            break;
                        }
                    };
                    let name = e.file_name().to_owned();
                    if matches!(name.as_bytes(), b"." | b"..") {
                        continue;
                    }
                    let kind = match e.file_type() {
                        FileType::Unknown => rfs::statat(&fd, &name, AtFlags::SYMLINK_NOFOLLOW).map_or(FileType::Unknown, |s| FileType::from_raw_mode(s.st_mode)),
                        k => k,
                    };
                    if kind == FileType::Directory { dirs.push(name) } else { files.push(name) }
                }
            }
            Err(e) => return self.check(|| p, Err(e)),
        }
        let here = fd.as_fd();
        all &= files.par_iter().with_min_len(64).map(|f| !self.job.stop.load(Relaxed) && self.file(here, f, &p)).reduce(|| true, |a, b| a & b);
        all &= dirs.par_iter().map(|d| self.dir(here, d, &p, false)).reduce(|| true, |a, b| a & b);
        drop(fd);
        // Blieb darin etwas übrig, ist der Grund schon gemeldet
        all && (keep || self.check(|| p, rfs::unlinkat(parent, name, AtFlags::REMOVEDIR)))
    }
}

fn trouble(path: &str, why: impl Into<String>) -> Trouble {
    Trouble { path: path.into(), why: why.into(), left: 1, ..Default::default() }
}

/// Gibt es das noch, und darf es weg? Ok(false) = schon verschwunden.
fn ready(path: &str) -> Result<bool, Trouble> {
    if let Some(m) = sys::mounted_below(Path::new(path)) {
        return Err(trouble(&m, "dort ist ein Laufwerk eingehängt"));
    }
    if crate::twofold(path) {
        return Err(trouble(path, "der Name enthält ungültige Zeichen"));
    }
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        // im Baum stehen nur lesbare Namen, der echte sieht dann anders aus
        Err(e) if e.kind() == io::ErrorKind::NotFound && path.contains('\u{FFFD}') => Err(trouble(path, "der Name enthält ungültige Zeichen")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(trouble(path, e.to_string())),
    }
}

/// Viele Ordner sind gleichzeitig offen, üblich sind nur 1024.
fn more_files() {
    use rustix::process::{getrlimit, setrlimit, Resource, Rlimit};
    let l = getrlimit(Resource::Nofile);
    let _ = setrlimit(Resource::Nofile, Rlimit { current: l.maximum, maximum: l.maximum });
}

/// Sofort und endgültig löschen.
pub fn forever(path: &str, job: &Job) -> Result<(), Trouble> {
    once(path, false, job)
}

/// `keep`: von einem Ordner nur den Inhalt.
pub fn once(path: &str, keep: bool, job: &Job) -> Result<(), Trouble> {
    let halt = || Trouble { path: path.into(), why: "abgebrochen".into(), stopped: true, ..Default::default() };
    if job.stop.load(Relaxed) {
        return Err(halt());
    }
    if !ready(path)? {
        return Ok(());
    }
    more_files();
    let p = Path::new(path);
    let (Some(at), Some(name)) = (p.parent(), p.file_name()) else { return Err(trouble(path, "das lässt sich nicht löschen")) };
    let name = CString::new(name.as_bytes()).map_err(|_| trouble(path, "der Name enthält ungültige Zeichen"))?;
    let run = Run { job, left: AtomicU64::new(0), bad: Mutex::new(None) };
    // wahr, wenn nichts übrig ist
    let go = || -> Result<bool, Errno> {
        let up = rfs::open(at, OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty())?;
        let s = rfs::statat(&up, &name, AtFlags::SYMLINK_NOFOLLOW)?;
        match FileType::from_raw_mode(s.st_mode) {
            FileType::Directory => Ok(run.dir(up.as_fd(), &name, at, keep)),
            FileType::Symlink if keep => Err(Errno::LOOP),
            _ => Ok(run.file(up.as_fd(), &name, at)),
        }
    };
    let note = in_bin(p);
    if crate::pooled(go).map_err(|e| trouble(path, words(e)))? {
        // aus dem Papierkorb gelöscht: Die Notiz zeigte sonst auf nichts mehr
        if let Some(n) = note.filter(|_| !keep) {
            let _ = fs::remove_file(n);
        }
        return Ok(());
    }
    if job.stop.load(Relaxed) {
        return Err(halt());
    }
    match run.bad.into_inner().unwrap() {
        None => Ok(()),
        Some((at, e)) => Err(Trouble { path: at.display().to_string(), why: words(e), left: run.left.into_inner(), ..Default::default() }),
    }
}

// ---------- Papierkorb ----------

/// Papierkorb für diesen Pfad, und der Pfad, wie er dort vermerkt wird (Regeln von freedesktop.org):
/// im Benutzerordner der eigene, auf anderen Laufwerken `.Trash-<Nummer>` ganz oben.
fn bin_for(p: &Path) -> Result<(PathBuf, PathBuf), String> {
    let home = std::env::var_os("HOME").map(PathBuf::from).filter(|h| h.is_absolute()).ok_or("kein Benutzerordner")?;
    let data = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).filter(|d| d.is_absolute()).unwrap_or(home.join(".local/share"));
    p.file_name().ok_or("das lässt sich nicht löschen")?;
    // beim Zurückholen kann der Ordner darüber inzwischen fehlen
    let up = p.ancestors().skip(1).find(|d| fs::metadata(d).is_ok()).ok_or("das lässt sich nicht löschen")?;
    // `sudo` behält manchmal den Benutzerordner. Dort als root etwas anzulegen, nähme dem Benutzer seinen Papierkorb
    let mine = fs::metadata(&home).map_or(true, |m| m.uid() == rustix::process::geteuid().as_raw());
    let dev = |p: &Path| fs::metadata(p).map(|m| m.dev()).map_err(|e| e.to_string());
    let real = fs::canonicalize(up).map_err(|e| e.to_string())?.join(p.strip_prefix(up).map_err(|e| e.to_string())?);
    if !mine && dev(up)? == dev(&home)? {
        return Err(format!("{NO_BIN}, {} gehört einem anderen Benutzer", home.display()));
    }
    if mine {
        fs::DirBuilder::new().recursive(true).mode(0o700).create(&data).map_err(|e| e.to_string())?;
        if dev(up)? == dev(&data)? {
            return Ok((data.join("Trash"), real));
        }
    }
    let top = sys::mounts().into_iter().map(|m| PathBuf::from(m.at)).filter(|m| real.starts_with(m)).max_by_key(|m| m.components().count()).ok_or("kein Papierkorb gefunden")?;
    let inside = real.strip_prefix(&top).map_err(|e| e.to_string())?.to_owned();
    Ok((top.join(format!(".Trash-{}", rustix::process::getuid().as_raw())), inside))
}

/// Liegt das direkt in einem Papierkorb? Dann die Notiz mit dem alten Ort dazu.
fn in_bin(p: &Path) -> Option<PathBuf> {
    let files = p.parent().filter(|d| d.file_name().is_some_and(|n| n == "files"))?;
    let bin = files.parent().filter(|b| b.file_name().and_then(OsStr::to_str).is_some_and(|n| n == "Trash" || n.starts_with(".Trash-")))?;
    let mut note = p.file_name()?.to_owned();
    note.push(".trashinfo");
    Some(bin.join("info").join(note)).filter(|n| n.is_file())
}

fn bin(path: &str) -> Result<(), String> {
    let p = Path::new(path);
    let (bin, note) = bin_for(p)?;
    let none = |_| format!("{NO_BIN}, auf diesem Laufwerk lässt sich keiner anlegen");
    if in_bin(p).is_some() {
        return Err(format!("{NO_BIN}, es liegt schon darin"));
    }
    for d in [bin.clone(), bin.join("files"), bin.join("info")] {
        match fs::DirBuilder::new().mode(0o700).create(&d) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(none(e)),
            _ => {}
        }
        // keine untergeschobene Verknüpfung, nicht der Ordner von jemand anderem
        let m = fs::symlink_metadata(&d).map_err(none)?;
        if !m.is_dir() || m.uid() != rustix::process::geteuid().as_raw() {
            return Err(format!("{NO_BIN}, {} gehört jemand anderem", d.display()));
        }
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let [y, mo, d, h, mi, s] = sys::local(now as i64);
    let text = format!("[Trash Info]\nPath={}\nDeletionDate={y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}\n", sys::percent(&note.to_string_lossy()));
    let name = p.file_name().and_then(OsStr::to_str).ok_or("der Name enthält ungültige Zeichen")?;
    // Platz für Nummer und „.trashinfo“ lassen, ein Name darf höchstens 255 Byte haben
    let mut cut = name.len().min(230);
    while !name.is_char_boundary(cut) {
        cut -= 1;
    }
    for n in 1..10_000 {
        let name = if n == 1 { name[..cut].to_owned() } else { format!("{}.{n}", &name[..cut]) };
        let (info, to) = (bin.join("info").join(format!("{name}.trashinfo")), bin.join("files").join(&name));
        let mut f = match fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&info) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.to_string()),
        };
        let moved = f.write_all(text.as_bytes()).map_err(|e| Errno::from_io_error(&e).unwrap_or(Errno::IO)).and_then(|()| match rfs::renameat_with(CWD, p, CWD, &to, RenameFlags::NOREPLACE) {
            // manche Dateisysteme kennen „nicht überschreiben“ nicht
            Err(Errno::INVAL | Errno::NOSYS) if fs::symlink_metadata(&to).is_err() => rfs::rename(p, &to),
            r => r,
        });
        match moved {
            Ok(()) => return Ok(()),
            Err(e) => {
                let _ = fs::remove_file(&info);
                match e {
                    Errno::EXIST | Errno::NOTEMPTY => continue,
                    Errno::XDEV => return Err(format!("{NO_BIN}, an diesem Ort gibt es keinen")),
                    e => return Err(words(e)),
                }
            }
        }
    }
    Err("der Papierkorb ist voll mit gleichen Namen".into())
}

/// Einzeln geht es hier schnell genug.
pub fn all_to_bin(list: &[(&str, u64)]) -> Batch {
    Batch { gone: vec![false; list.len()], ..Default::default() }
}

pub fn to_bin(path: &str, _size: u64) -> Result<(), Trouble> {
    if !ready(path)? {
        return Err(trouble(path, super::MISSING));
    }
    bin(path).map_err(|why| trouble(path, why))
}

// ---------- Zurückholen ----------

pub fn bin_of(path: &str) -> Result<(PathBuf, String), String> {
    let (bin, note) = bin_for(Path::new(path))?;
    Ok((bin, sys::percent(&note.to_string_lossy())))
}

pub fn notes(bin: &Path) -> Vec<PathBuf> {
    fs::read_dir(bin.join("info")).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "trashinfo")).collect()
}

pub fn key(note: &Path) -> Option<String> {
    Some(fs::read_to_string(note).ok()?.lines().find_map(|l| l.strip_prefix("Path="))?.to_owned())
}

/// Ein Stück aus dem Papierkorb nach `to` zurücklegen. Was dort schon liegt, bleibt unangetastet.
pub fn restore(note: &Path, to: &str) -> Result<(), String> {
    let gone = || "liegt nicht mehr im Papierkorb".to_owned();
    let from = note.parent().and_then(Path::parent).ok_or_else(gone)?.join("files").join(note.file_stem().ok_or_else(gone)?);
    if let Some(up) = Path::new(to).parent() {
        fs::create_dir_all(up).map_err(|e| e.to_string())?;
    }
    let taken = || "am alten Ort liegt schon etwas mit diesem Namen".to_owned();
    let moved = match rfs::renameat_with(CWD, &from, CWD, to, RenameFlags::NOREPLACE) {
        Err(Errno::INVAL | Errno::NOSYS) if fs::symlink_metadata(to).is_ok() => return Err(taken()),
        Err(Errno::INVAL | Errno::NOSYS) => rfs::rename(&from, to),
        r => r,
    };
    match moved {
        Ok(()) => _ = fs::remove_file(note),
        Err(Errno::EXIST | Errno::NOTEMPTY) => return Err(taken()),
        Err(Errno::NOENT) => return Err(gone()),
        Err(e) => return Err(words(e)),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    fn place(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("wiz-weg-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn loescht_alles_aber_nicht_hinter_verknuepfungen() {
        let d = place("baum");
        let (keep, gone) = (d.join("bleibt"), d.join("weg"));
        fs::create_dir_all(keep.join("unter")).unwrap();
        fs::write(keep.join("wichtig.txt"), "da").unwrap();
        let deep = gone.join("x".repeat(200)).join("y".repeat(200)).join("z".repeat(200));
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join(OsStr::from_bytes(b"kaputt\xff")), "1").unwrap();
        for i in 0..500 {
            fs::write(gone.join(format!("{i}.dat")), "1").unwrap();
        }
        symlink(&keep, gone.join("verweis")).unwrap();
        let job = Job::default();
        assert_eq!(forever(gone.to_str().unwrap(), &job), Ok(()));
        assert!(!gone.exists());
        assert_eq!(job.done.load(Relaxed), 502);
        // die Verknüpfung selbst löschen
        symlink(&keep, d.join("verweis")).unwrap();
        assert_eq!(forever(d.join("verweis").to_str().unwrap(), &job), Ok(()));
        assert!(fs::symlink_metadata(d.join("verweis")).is_err() && keep.join("wichtig.txt").exists() && keep.join("unter").exists());
        // was es nicht mehr gibt, ist gelöscht; ein unlesbarer Name aber nicht
        assert_eq!(forever(gone.to_str().unwrap(), &job), Ok(()));
        assert!(forever(d.join("a\u{FFFD}").to_str().unwrap(), &job).is_err());
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn meldet_was_nicht_ging_und_haelt_an() {
        let d = place("rechte");
        let zu = d.join("ordner/zu");
        fs::create_dir_all(&zu).unwrap();
        fs::write(zu.join("a"), "1").unwrap();
        let job = Job::default();
        job.stop.store(true, Relaxed);
        assert!(forever(d.to_str().unwrap(), &job).unwrap_err().stopped);
        assert!(zu.join("a").exists());
        if !sys::is_admin() {
            fs::set_permissions(&zu, fs::Permissions::from_mode(0o500)).unwrap();
            let t = forever(d.to_str().unwrap(), &Job::default()).unwrap_err();
            assert_eq!((t.path.as_str(), t.why.as_str(), t.left), (zu.join("a").to_str().unwrap(), "keine Berechtigung", 1));
            fs::set_permissions(&zu, fs::Permissions::from_mode(0o700)).unwrap();
        }
        // Grundordner mit eingehängten Laufwerken bleiben unberührt
        assert!(forever("/", &Job::default()).is_err() && to_bin("/proc", 0).is_err());
        fs::remove_dir_all(d).unwrap();
    }

    /// Braucht root: hängt einen kleinen Speicher ein und versucht, ihn mitzulöschen.
    #[test]
    #[ignore]
    fn eingehaengtes_bleibt() {
        let d = place("mount");
        let m = d.join("a/b");
        fs::create_dir_all(&m).unwrap();
        fs::write(d.join("a/daneben"), "1").unwrap();
        assert!(std::process::Command::new("mount").args(["-t", "tmpfs", "tmpfs"]).arg(&m).status().unwrap().success());
        fs::write(m.join("wichtig"), "da").unwrap();
        let a = d.join("a");
        // die Vorprüfung lehnt ab, bevor irgendetwas verschwindet
        assert!(forever(a.to_str().unwrap(), &Job::default()).is_err() && to_bin(a.to_str().unwrap(), 0).is_err());
        assert!(a.join("daneben").exists() && m.join("wichtig").exists());
        // und selbst ohne sie geht das Löschen dort nicht hinein
        let job = Job::default();
        let run = Run { job: &job, left: AtomicU64::new(0), bad: Mutex::new(None) };
        let up = rfs::open(&d, OFlags::PATH | OFlags::DIRECTORY, Mode::empty()).unwrap();
        assert!(!run.dir(up.as_fd(), &CString::new("a").unwrap(), &d, false));
        assert_eq!(run.bad.into_inner().unwrap(), Some((m.clone(), Errno::XDEV)));
        assert!(m.join("wichtig").exists());
        assert!(std::process::Command::new("umount").arg(&m).status().unwrap().success());
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn aus_dem_papierkorb_geloescht() {
        let d = place("korb");
        let bin = d.join(".Trash-1000");
        fs::create_dir_all(bin.join("files/ordner")).unwrap();
        fs::create_dir_all(bin.join("info")).unwrap();
        fs::write(bin.join("files/ordner/1"), "1").unwrap();
        let note = bin.join("info/ordner.trashinfo");
        fs::write(&note, "[Trash Info]\nPath=x\n").unwrap();
        let p = bin.join("files/ordner");
        let p = p.to_str().unwrap();
        // noch einmal hinein geht nicht, aber wiz bietet an, es ganz zu löschen
        assert!(to_bin(p, 0).unwrap_err().no_bin());
        assert!(in_bin(&bin.join("files/ordner/1")).is_none() && in_bin(&d.join("files")).is_none());
        // geleert bleibt der Ordner samt Notiz, gelöscht gehen beide
        assert_eq!(once(p, true, &Job::default()), Ok(()));
        assert!(note.exists() && Path::new(p).exists());
        assert_eq!(forever(p, &Job::default()), Ok(()));
        assert!(!note.exists() && !Path::new(p).exists());
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn papierkorb_merkt_sich_den_alten_ort() {
        // echter Papierkorb des Benutzers, mit eindeutigem Namen und danach wieder aufgeräumt
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        let d = home.join(format!("wiz-papierkorb {}", std::process::id()));
        fs::create_dir_all(&d).unwrap();
        let f = d.join("alt ü.txt");
        let (bin, note) = bin_for(&f).unwrap();
        let since = std::time::SystemTime::now();
        for text in ["eins", "zwei"] {
            // die Uhr für Dateizeiten tickt nur alle paar Millisekunden
            std::thread::sleep(std::time::Duration::from_millis(30));
            fs::write(&f, text).unwrap();
            assert_eq!(to_bin(f.to_str().unwrap(), 0), Ok(()));
            assert!(!f.exists());
        }
        // rückgängig holt das zuletzt Gelöschte und überschreibt nichts
        let undo = || super::super::undo(&[f.to_str().unwrap().to_owned()], since, std::time::SystemTime::now());
        assert_eq!(undo(), (1, None));
        assert_eq!(fs::read_to_string(&f).unwrap(), "zwei");
        let (n, why) = undo();
        assert!(n == 0 && why.is_some_and(|w| w.contains("schon etwas")) && fs::read_to_string(&f).unwrap() == "zwei");
        assert_eq!(to_bin(f.to_str().unwrap(), 0), Ok(()));
        // auch wenn der Ordner darüber inzwischen weg ist
        fs::remove_dir(&d).unwrap();
        assert_eq!(undo(), (1, None));
        std::thread::sleep(std::time::Duration::from_millis(30));
        assert_eq!(to_bin(f.to_str().unwrap(), 0), Ok(()));
        let mut found: Vec<String> = Vec::new();
        for e in fs::read_dir(bin.join("info")).unwrap().flatten() {
            let t = fs::read_to_string(e.path()).unwrap();
            if t.contains(&format!("Path={}\n", sys::percent(note.to_str().unwrap()))) {
                let name = e.file_name().to_str().unwrap().trim_end_matches(".trashinfo").to_owned();
                found.push(fs::read_to_string(bin.join("files").join(&name)).unwrap());
                fs::remove_file(bin.join("files").join(&name)).unwrap();
                fs::remove_file(e.path()).unwrap();
            }
        }
        found.sort();
        assert_eq!(found, ["eins", "zwei"]);
        fs::remove_dir_all(d).unwrap();
    }
}

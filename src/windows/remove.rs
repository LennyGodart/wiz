//! Löschen unter Windows.
use super::{Batch, Job, Trouble};
use crate::sys;
use rayon::prelude::*;
use std::fs::{self, Metadata, OpenOptions};
use std::io;
use std::os::windows::fs::{FileTypeExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;
use std::time::Duration;

const LINK: &str = "dort liegt jetzt eine Verknüpfung";

struct Run<'a> {
    job: &'a Job,
    left: AtomicU64,
    /// ein paar Beispiele reichen
    bad: Mutex<Vec<(PathBuf, io::Error)>>,
}

/// Pfad ohne Längenbegrenzung und ohne Sonderbehandlung von Namen wie „nul“.
fn raw(path: &str) -> PathBuf {
    sys::exact(path).into()
}

fn plain(p: &Path) -> String {
    let s = p.display().to_string();
    match s.strip_prefix(r"\\?\UNC\") {
        Some(unc) => format!(r"\\{unc}"),
        None => s.strip_prefix(r"\\?\").unwrap_or(&s).to_owned(),
    }
}

/// Gesperrt: von einem Programm geöffnet (32, 33), oder gerade im Verschwinden (145, 303).
fn passing(e: &io::Error) -> bool {
    matches!(e.raw_os_error(), Some(32 | 33 | 145 | 303))
}

fn words(e: &io::Error) -> String {
    match e.raw_os_error() {
        Some(32 | 33) => "ist gerade geöffnet".into(),
        Some(5) => "Windows erlaubt das Löschen nicht".into(),
        Some(145) => "der Ordner ist nicht leer".into(),
        _ => e.to_string(),
    }
}

impl Run<'_> {
    fn check(&self, p: &Path, r: io::Result<()>) -> bool {
        match r {
            Ok(()) => true,
            Err(e) if e.kind() == io::ErrorKind::NotFound => true,
            Err(e) => {
                self.left.fetch_add(1, Relaxed);
                let mut b = self.bad.lock().unwrap();
                if b.len() < 50 {
                    b.push((p.to_owned(), e));
                }
                false
            }
        }
    }

    fn file(&self, p: &Path) -> bool {
        let ok = self.check(p, fs::remove_file(p));
        self.job.done.fetch_add(ok as u64, Relaxed);
        ok
    }

    /// `keep`: nur leeren, der Ordner selbst bleibt samt seiner desktop.ini.
    fn dir(&self, p: &Path, keep: bool) -> bool {
        if self.job.stop.load(Relaxed) {
            return false;
        }
        // Solange der Ordner offen ist, kann ihn niemand gegen eine Verknüpfung tauschen.
        // FILE_LIST_DIRECTORY, ohne FILE_SHARE_DELETE, Verknüpfungen nicht folgen
        let held = match OpenOptions::new().access_mode(1).share_mode(3).custom_flags(0x0220_0000).open(p) {
            Ok(h) => h,
            Err(e) => return self.check(p, Err(e)),
        };
        match held.metadata() {
            Ok(m) if m.file_type().is_symlink() && keep => return self.check(p, Err(io::Error::other(LINK))),
            Ok(m) if m.file_type().is_symlink() => {
                drop(held);
                return self.check(p, folder(p));
            }
            Ok(_) => {}
            Err(e) => return self.check(p, Err(e)),
        }
        let (mut files, mut dirs, mut links, mut all) = (Vec::new(), Vec::new(), Vec::new(), true);
        match fs::read_dir(p) {
            Ok(list) => {
                for e in list {
                    match e.and_then(|e| Ok((e.file_type()?, e.path()))) {
                        Ok((_, p)) if keep && p.file_name().is_some_and(|n| n.eq_ignore_ascii_case("desktop.ini")) => {}
                        Ok((t, p)) if t.is_symlink_dir() => links.push(p),
                        Ok((t, p)) if t.is_dir() => dirs.push(p),
                        Ok((_, p)) => files.push(p),
                        Err(e) => all &= self.check(p, Err(e)),
                    }
                }
            }
            Err(e) => return self.check(p, Err(e)),
        }
        all &= files.par_iter().with_min_len(16).map(|f| !self.job.stop.load(Relaxed) && self.file(f)).reduce(|| true, |a, b| a & b);
        all &= dirs.par_iter().map(|d| self.dir(d, false)).reduce(|| true, |a, b| a & b);
        for l in &links {
            all &= self.check(l, folder(l));
        }
        drop(held);
        // Blieb darin etwas übrig, ist der Grund schon gemeldet
        all && (keep || self.check(p, folder(p)))
    }

    /// Wahr, wenn nichts übrig ist.
    fn any(&self, p: &Path, m: &Metadata, keep: bool) -> bool {
        let t = m.file_type();
        if t.is_symlink() && keep {
            self.check(p, Err(io::Error::other(LINK)))
        } else if t.is_symlink_dir() {
            self.check(p, folder(p))
        } else if t.is_dir() {
            self.dir(p, keep)
        } else {
            self.file(p)
        }
    }
}

/// Einen leeren Ordner oder eine Verknüpfung entfernen. Schreibgeschützt sind viele Ordner, etwa alle mit eigenem
/// Symbol, und dann weigert sich Windows. Bei Dateien erledigt das schon `remove_file`.
fn folder(p: &Path) -> io::Result<()> {
    let res = fs::remove_dir(p);
    if res.as_ref().is_err_and(|e| e.raw_os_error() == Some(5)) {
        let mut perm = fs::symlink_metadata(p)?.permissions();
        if perm.readonly() {
            perm.set_readonly(false);
            fs::set_permissions(p, perm)?;
            return fs::remove_dir(p);
        }
    }
    res
}

fn garbled(path: &str) -> Trouble {
    Trouble { path: path.into(), why: "der Name enthält ungültige Zeichen, zusammen mit dem Ordner darüber geht es".into(), left: 1, ..Default::default() }
}

fn vital(path: &str) -> Trouble {
    Trouble { path: path.into(), why: "das ist ein Grundordner von Windows oder das eigene Benutzerprofil".into(), left: 1, ..Default::default() }
}

/// Ein Durchgang. `true` neben dem Grund heißt: Warten könnte helfen.
fn round(path: &str, keep: bool, job: &Job) -> Result<(), (Trouble, bool)> {
    let halt = || (Trouble { path: path.into(), why: "abgebrochen".into(), stopped: true, ..Default::default() }, false);
    if job.stop.load(Relaxed) {
        return Err(halt());
    }
    let p = raw(path);
    if crate::twofold(path) {
        return Err((garbled(path), false));
    }
    let m = match fs::symlink_metadata(&p) {
        Ok(m) => m,
        // im Baum stehen nur lesbare Namen, der echte sieht dann anders aus
        Err(e) if e.kind() == io::ErrorKind::NotFound && path.contains('\u{FFFD}') => return Err((garbled(path), false)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err((Trouble { path: path.into(), why: words(&e), left: 1, ..Default::default() }, false)),
    };
    if m.is_dir() && sys::vital(path) {
        return Err((vital(path), false));
    }
    let run = Run { job, left: AtomicU64::new(0), bad: Mutex::new(Vec::new()) };
    if crate::pooled(|| run.any(&p, &m, keep)) {
        return Ok(());
    }
    if job.stop.load(Relaxed) {
        return Err(halt());
    }
    let bad = run.bad.into_inner().unwrap();
    // Was ein Programm offen hat, lässt sich beheben: das zuerst nennen
    let held = bad.iter().find(|b| passing(&b.1));
    let Some((at, e)) = held.or(bad.first()) else { return Ok(()) };
    Err((Trouble { path: plain(at), why: words(e), left: run.left.into_inner(), users: vec![], stopped: false }, held.is_some()))
}

/// Sofort und endgültig löschen, ohne auf etwas zu warten. `keep`: von einem Ordner nur den Inhalt.
pub fn once(path: &str, keep: bool, job: &Job) -> Result<(), Trouble> {
    round(path, keep, job).map_err(|t| t.0)
}

/// Sofort und endgültig löschen. Kurze Sperren (Vorschaubilder, Virenscanner) wartet es ab.
pub fn forever(path: &str, job: &Job) -> Result<(), Trouble> {
    let mut left = 4;
    loop {
        match round(path, false, job) {
            Ok(()) => return Ok(()),
            Err((_, true)) if left > 0 => std::thread::sleep(Duration::from_millis(400)),
            Err((t, _)) if t.stopped => return Err(t),
            Err((t, _)) => return Err(Trouble { users: sys::users(&t.path), ..t }),
        }
        left -= 1;
    }
}

/// In den Papierkorb, `size` Bytes groß. Ist eine Datei offen, meldet wiz das selbst, statt Windows fragen zu lassen.
pub fn to_bin(path: &str, size: u64) -> Result<(), Trouble> {
    let trouble = |why: &str| Trouble { path: path.into(), why: why.into(), left: 1, ..Default::default() };
    let p = raw(path);
    if fs::symlink_metadata(&p).is_ok_and(|m| m.is_file()) {
        for round in 0..6 {
            // Löschrecht anfordern, ohne etwas zu tun
            match OpenOptions::new().access_mode(0x1_0000).share_mode(7).custom_flags(0x0220_0000).open(&p) {
                Err(e) if passing(&e) && round < 5 => std::thread::sleep(Duration::from_millis(400)),
                Err(e) if passing(&e) => return Err(Trouble { path: path.into(), why: words(&e), left: 1, users: sys::users(path), stopped: false }),
                _ => break,
            }
        }
    }
    if path.contains('\u{FFFD}') && (fs::symlink_metadata(&p).is_err() || crate::twofold(path)) {
        return Err(garbled(path));
    }
    if fs::symlink_metadata(&p).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
        return Err(trouble(super::MISSING));
    }
    if sys::vital(path) {
        return Err(vital(path));
    }
    sys::recycle(path, size).map_err(|why| Trouble { stopped: why.is_empty(), ..trouble(&why) })?;
    if fs::symlink_metadata(&p).is_ok() { Err(trouble("Windows hat es liegen lassen")) } else { Ok(()) }
}

/// Viele einzelne Dateien auf einmal, mit ihrer Größe. Alles andere (Ordner, gerade offen, zu groß, seltsamer
/// Name) bleibt liegen, das ist etwas für `to_bin`.
pub fn all_to_bin(list: &[(&str, u64)]) -> Batch {
    let ready = |&(path, size): &(&str, u64)| {
        let p = raw(path);
        fs::symlink_metadata(&p).is_ok_and(|m| m.is_file())
            && !path.contains('\u{FFFD}')
            && OpenOptions::new().access_mode(0x1_0000).share_mode(7).custom_flags(0x0220_0000).open(&p).is_ok()
            && sys::fits(path, size).is_ok()
    };
    let sent: Vec<bool> = list.iter().map(ready).collect();
    let paths: Vec<&str> = list.iter().zip(&sent).filter(|x| *x.1).map(|x| x.0.0).collect();
    if paths.len() < 2 {
        return Batch { gone: vec![false; list.len()], ..Default::default() };
    }
    let (landed, missing, stopped) = sys::recycle_all(&paths);
    let gone: Vec<bool> = list.iter().zip(sent).map(|(x, sent)| sent && fs::symlink_metadata(raw(x.0)).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)).collect();
    // Übersprungenes meldet Windows genauso, liegt aber noch da. Und was ein Programm in diesem Moment selbst
    // weggeräumt hat, fehlt zwar im Papierkorb, war aber nicht Windows
    let lost = gone.iter().filter(|&&g| g).count().saturating_sub(landed).min(missing) as u64;
    Batch { gone, lost, stopped }
}

// ---------- Zurückholen ----------

/// Der Papierkorb, in dem landet, was an diesem Ort gelöscht wird, und der Ort als Schlüssel.
pub fn bin_of(path: &str) -> Result<(PathBuf, String), String> {
    let bin = Path::new(path).ancestors().skip(1).map(|d| d.join("$Recycle.Bin")).find(|b| b.is_dir());
    Ok((bin.ok_or("auf diesem Laufwerk gibt es keinen Papierkorb")?, path.to_lowercase()))
}

/// Alle Notizen, je Benutzer ein Ordner. Fremde lassen sich nicht öffnen.
pub fn notes(bin: &Path) -> Vec<PathBuf> {
    let list = |d: &Path| fs::read_dir(d).into_iter().flatten().flatten().map(|e| e.path()).collect::<Vec<_>>();
    list(bin).iter().flat_map(|user| list(user)).filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("$I"))).collect()
}

pub fn key(note: &Path) -> Option<String> {
    Some(crate::clean::noted(note)?.0.to_lowercase())
}

/// Ein Stück aus dem Papierkorb nach `to` zurücklegen. Was dort schon liegt, bleibt unangetastet.
pub fn restore(note: &Path, to: &str) -> Result<(), String> {
    let name = note.file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_prefix("$I")).ok_or("liegt nicht mehr im Papierkorb")?;
    let (from, to) = (raw(&note.with_file_name(format!("$R{name}")).display().to_string()), raw(to));
    if let Some(up) = to.parent() {
        fs::create_dir_all(up).map_err(|e| words(&e))?;
    }
    sys::shift(&from, &to).map_err(|e| match e.raw_os_error() {
        Some(80 | 183) => "am alten Ort liegt schon etwas mit diesem Namen".into(),
        Some(2 | 3) => "liegt nicht mehr im Papierkorb".into(),
        Some(5) => "Windows erlaubt es nicht".into(),
        _ => words(&e),
    })?;
    let _ = fs::remove_file(note);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::NO_BIN;
    use super::*;

    fn place(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("wiz-weg-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    /// Eine Notiz, wie Windows 10 und 11 sie schreiben.
    fn note(at: &Path, was: &Path) {
        let path: Vec<u16> = was.display().to_string().encode_utf16().chain([0]).collect();
        let mut b = [2u64, 3, 133_000_000_000_000_000].map(u64::to_le_bytes).concat();
        b.extend((path.len() as u32).to_le_bytes());
        b.extend(path.iter().flat_map(|c| c.to_le_bytes()));
        fs::write(at, b).unwrap();
    }

    /// Mit nachgebautem Papierkorb, der echte bleibt außen vor.
    #[test]
    fn rueckgaengig() {
        let d = place("zurueck");
        let bin = d.join("$Recycle.Bin").join("S-1-5-21-1");
        fs::create_dir_all(bin.join("$ROrdner/unter")).unwrap();
        fs::write(bin.join("$ROrdner/unter/a.txt"), "ordner").unwrap();
        for (id, text) in [("Alt.txt", "alt"), ("Neu.txt", "neu"), ("Voll.txt", "zurück?"), ("Fremd.txt", "fremd")] {
            fs::write(bin.join(format!("$R{id}")), text).unwrap();
        }
        let since = std::time::SystemTime::now();
        // zweimal dieselbe Datei gelöscht: die neuere zählt. Ihr Ordner ist auch weg
        note(&bin.join("$IAlt.txt"), &d.join("Mit/Datei.txt".replace('/', "\\")));
        std::thread::sleep(Duration::from_millis(30));
        note(&bin.join("$INeu.txt"), &d.join("mit\\datei.TXT"));
        note(&bin.join("$IOrdner"), &d.join("ordner"));
        note(&bin.join("$IVoll.txt"), &d.join("voll.txt"));
        note(&bin.join("$IFremd.txt"), &d.join("fremd.txt"));
        fs::write(d.join("voll.txt"), "bleibt").unwrap();
        fs::write(d.join("da.txt"), "nie weg gewesen").unwrap();
        let at = |p: &str| d.join(p).display().to_string();
        let undo = |list: &[&str], since| super::super::undo(&list.iter().map(|p| at(p)).collect::<Vec<_>>(), since, since + Duration::from_secs(5));
        // vor langer Zeit gelöscht: das meint niemand mit „rückgängig“
        assert_eq!(undo(&["ordner"], since + Duration::from_secs(60)), (0, Some("liegt nicht mehr im Papierkorb".into())));
        assert_eq!(undo(&["Mit\\Datei.txt", "ordner", "da.txt"], since), (2, None));
        assert_eq!(fs::read_to_string(d.join("Mit/Datei.txt")).unwrap(), "neu");
        assert_eq!(fs::read_to_string(d.join("ordner/unter/a.txt")).unwrap(), "ordner");
        assert!(!bin.join("$INeu.txt").exists() && !bin.join("$ROrdner").exists() && !bin.join("$IOrdner").exists());
        // überschreibt nichts, und das Stück bleibt im Papierkorb
        let (n, why) = undo(&["voll.txt"], since);
        assert!(n == 0 && why.is_some_and(|w| w.contains("schon etwas")));
        assert_eq!(fs::read_to_string(d.join("voll.txt")).unwrap(), "bleibt");
        assert!(bin.join("$RVoll.txt").exists() && bin.join("$IVoll.txt").exists() && bin.join("$RFremd.txt").exists());
        // später im Explorer noch einmal eine Datei mit diesem Namen gelöscht: die ist nicht gemeint
        let late = |id: &str, secs| fs::File::options().write(true).open(bin.join(id)).unwrap().set_modified(since + Duration::from_secs(secs)).unwrap();
        for (id, secs) in [("Damals.txt", 1), ("Danach.txt", 60)] {
            fs::write(bin.join(format!("$R{id}")), id).unwrap();
            note(&bin.join(format!("$I{id}")), &d.join("zweimal.txt"));
            late(&format!("$I{id}"), secs);
        }
        assert_eq!(undo(&["zweimal.txt"], since), (1, None));
        assert_eq!(fs::read_to_string(d.join("zweimal.txt")).unwrap(), "Damals.txt");
        // aus dem Menü: genau dieses Stück
        assert_eq!(restore(&bin.join("$IAlt.txt"), &at("alt.txt")), Ok(()));
        assert_eq!(fs::read_to_string(d.join("alt.txt")).unwrap(), "alt");
        assert_eq!(restore(&bin.join("$IWeg.txt"), &at("weg.txt")), Err("liegt nicht mehr im Papierkorb".into()));
        fs::remove_dir_all(d).unwrap();
    }

    /// Für Windows sind `bericht.` und `bericht` dasselbe: In den Papierkorb käme die falsche Datei.
    #[test]
    fn seltsame_namen() {
        let d = place("namen");
        let at = |n: &str| format!(r"{}\{n}", d.display());
        for n in ["bericht", "bericht.", "bericht ", "ordner"] {
            fs::write(raw(&at(n)), n).unwrap();
        }
        fs::create_dir(raw(&at("ordner."))).unwrap();
        fs::write(raw(&at(r"ordner.\x")), "x").unwrap();
        for n in ["bericht.", "bericht ", r"ordner.\x", "*"] {
            assert!(to_bin(&at(n), 1).unwrap_err().no_bin(), "{n}");
        }
        assert!(!sys::odd(&at("bericht")) && !sys::odd(r"\\nas\freigabe\.config\a b..c"));
        // endgültig trifft es die richtige
        for n in ["bericht.", "bericht ", "ordner."] {
            assert_eq!(forever(&at(n), &Job::default()), Ok(()));
        }
        assert_eq!(fs::read_to_string(at("bericht")).unwrap(), "bericht");
        assert_eq!(fs::read_dir(&d).unwrap().count(), 2);
        fs::remove_dir_all(d).unwrap();
    }

    /// Über das Netz und für Riesen gibt es keinen Papierkorb. Dann muss alles bleiben, wo es ist.
    /// Namen mit halben Zeichen (ungültiges UTF-16) zeigt der Baum mit „\u{FFFD}“.
    #[test]
    fn unlesbare_namen() {
        use std::os::windows::ffi::OsStringExt;
        let d = place("kaputt");
        let real = d.join(std::ffi::OsString::from_wide(&[b'a' as u16, 0xD800, b'b' as u16]));
        fs::write(&real, "x").unwrap();
        let t = crate::scan(d.to_str().unwrap(), &Default::default()).unwrap();
        let shown = t.label(t.kids(0)[0]);
        assert!(shown.ends_with("a\u{FFFD}b"), "{shown}");
        for r in [forever(&shown, &Job::default()), to_bin(&shown, 1)] {
            assert!(r.is_err_and(|t| t.why.contains("ungültige Zeichen") && t.left == 1));
        }
        assert!(real.exists());
        // daneben liegt eine, die wirklich so heißt: Gemeint war vielleicht die andere
        fs::write(&shown, "x").unwrap();
        for r in [forever(&shown, &Job::default()), to_bin(&shown, 1)] {
            assert!(r.is_err_and(|t| t.why.contains("ungültige Zeichen")));
        }
        assert!(real.exists() && fs::exists(&shown).unwrap());
        // zusammen mit dem Ordner geht es
        assert_eq!(forever(d.to_str().unwrap(), &Job::default()), Ok(()));
        assert!(!d.exists());
    }

    #[test]
    fn nie_endgueltig_statt_papierkorb() {
        let d = place("netz");
        fs::write(d.join("a.txt"), "wichtig").unwrap();
        fs::create_dir(d.join("ordner")).unwrap();
        fs::write(d.join("ordner/b.txt"), "auch").unwrap();
        let local = d.display().to_string();
        let far = format!(r"\\localhost\{}${}", &local[..1], &local[2..]);
        for p in ["a.txt", "ordner"].iter().filter(|_| Path::new(&far).is_dir()) {
            let t = to_bin(&format!(r"{far}\{p}"), 7).unwrap_err();
            assert!(t.no_bin() && !t.stopped, "{t:?}");
        }
        assert_eq!(sys::bin_room(&far).filter(|_| Path::new(&far).is_dir()).unwrap_or_default(), (0, 0));
        // ist die Grenze nicht eingetragen, läge die Datei gleich wirklich im Papierkorb
        if sys::bin_room(&local).is_some() {
            assert!(sys::recycle(&format!(r"{local}\a.txt"), u64::MAX).is_err_and(|e| e.starts_with(NO_BIN)));
        }
        assert_eq!(["a.txt", "ordner/b.txt"].map(|p| fs::read_to_string(d.join(p)).unwrap()), ["wichtig", "auch"]);
        fs::remove_dir_all(d).unwrap();
    }

    /// Legt eigene Dateien in den echten Papierkorb und holt sie wieder.
    #[test]
    #[ignore = "benutzt den echten Papierkorb"]
    fn rueckgaengig_mit_windows() {
        let d = place("echt");
        let since = std::time::SystemTime::now();
        fs::create_dir_all(d.join("Ordner mit ü/unter")).unwrap();
        fs::write(d.join("Ordner mit ü/unter/a.txt"), "a").unwrap();
        fs::write(d.join("datei ß.txt"), "b").unwrap();
        fs::write(d.join("ohne"), "c").unwrap();
        let paths: Vec<String> = ["Ordner mit ü", "datei ß.txt", "ohne"].iter().map(|p| d.join(p).display().to_string()).collect();
        for p in &paths {
            assert_eq!(to_bin(p, 1), Ok(()));
            assert!(!Path::new(p).exists());
        }
        let t = std::time::Instant::now();
        assert_eq!(super::super::undo(&paths, since, std::time::SystemTime::now()), (3, None));
        println!("zurückgeholt in {:?}", t.elapsed());
        assert_eq!(["Ordner mit ü/unter/a.txt", "datei ß.txt", "ohne"].map(|p| fs::read_to_string(d.join(p)).unwrap()), ["a", "b", "c"]);
        assert!(super::super::undo(&paths[..1], since, std::time::SystemTime::now()).1.is_none(), "nichts mehr zu tun");
        // sehr langer Pfad
        let deep = format!(r"{}\{}", d.display(), vec!["lang".repeat(20); 4].join(r"\"));
        fs::create_dir_all(raw(&deep)).unwrap();
        let long = format!(r"{deep}\tief.txt");
        fs::write(raw(&long), "tief").unwrap();
        assert_eq!(to_bin(&long, 4), Ok(()));
        assert!(!raw(&long).exists());
        assert_eq!(super::super::undo(std::slice::from_ref(&long), since, std::time::SystemTime::now()), (1, None));
        assert_eq!(fs::read_to_string(raw(&long)).unwrap(), "tief");
        fs::remove_dir_all(raw(&d.display().to_string())).unwrap();
    }

    #[test]
    #[ignore = "benutzt den echten Papierkorb"]
    fn viele_auf_einmal() {
        let d = place("viele");
        let since = std::time::SystemTime::now();
        let at = |n: &str| d.join(n).display().to_string();
        let mut paths: Vec<String> = (0..30).map(|i| at(&format!("ü {i}.txt"))).collect();
        paths.iter().for_each(|p| fs::write(p, "a").unwrap());
        // das alles bleibt liegen
        fs::create_dir(d.join("ordner")).unwrap();
        fs::write(raw(&at("punkt.")), "a").unwrap();
        fs::write(d.join("offen"), "a").unwrap();
        let hold = OpenOptions::new().read(true).share_mode(1).open(d.join("offen")).unwrap();
        paths.extend(["ordner", "punkt.", "offen", "gibt es nicht"].map(at));
        let t = std::time::Instant::now();
        let Batch { gone, lost, stopped } = all_to_bin(&paths.iter().map(|p| (p.as_str(), 1)).collect::<Vec<_>>());
        println!("30 Dateien in {:?}", t.elapsed());
        assert_eq!((gone.iter().filter(|&&g| g).count(), lost, stopped), (30, 0, false));
        assert!(gone[..30].iter().all(|&g| g) && paths[..30].iter().all(|p| !Path::new(p).exists()));
        assert_eq!(fs::read_dir(&d).unwrap().count(), 3);
        assert_eq!(super::super::undo(&paths[..30], since, std::time::SystemTime::now()), (30, None));
        assert!(paths[..30].iter().all(|p| fs::read_to_string(p).unwrap() == "a"));
        drop(hold);
        assert_eq!(forever(&at("punkt."), &Job::default()), Ok(()));
        fs::remove_dir_all(&d).unwrap();
    }

    /// Mit Adminrechten liest wiz die Dateiliste selbst. Was in den Papierkorb kommt, zurückgeholt oder gelöscht
    /// wird, muss danach auch mit F5 stimmen, samt allem darin.
    #[test]
    #[ignore = "braucht Adminrechte, benutzt den echten Papierkorb"]
    fn mit_adminrechten() {
        let d = place("admin");
        let (top, gone) = (d.display().to_string(), d.join("Ordner mit ü"));
        let path = gone.display().to_string();
        let mut t = crate::scan(&format!("{}\\", &top[..2]), &Default::default()).unwrap();
        assert!(t.mark.is_some(), "nicht über die Dateiliste gelesen: {}", t.method);
        let renew = |t: &mut crate::Tree| t.update(crate::changes(t, &Default::default()).unwrap().expect("nur die Änderungen"));
        let size = |t: &crate::Tree, i: u32| t.dir(i).map(|a| (a.files, a.folders, a.size));
        fs::create_dir_all(gone.join("unter/leer")).unwrap();
        fs::write(gone.join("a.bin"), vec![1; 70_000]).unwrap();
        fs::write(gone.join("unter/b.bin"), vec![1; 5_000]).unwrap();
        renew(&mut t);
        let id = t.find(&path).unwrap();
        let whole = size(&t, id);
        assert_eq!(whole.map(|a| (a.0, a.2)), Some((2, 75_000)));
        for round in 0..3 {
            let since = std::time::SystemTime::now();
            assert_eq!(to_bin(&path, 2), Ok(()));
            // so macht es das Fenster: erst selbst austragen, dann nachsehen
            t.remove(id);
            assert!(t.find(&path).is_none());
            renew(&mut t);
            assert!(t.label(id).contains("$Recycle.Bin") && t.find(&path).is_none(), "{round}: {}", t.label(id));
            assert_eq!(size(&t, id), whole, "{round}: im Papierkorb");
            assert_eq!(super::super::undo(std::slice::from_ref(&path), since, std::time::SystemTime::now()), (1, None));
            renew(&mut t);
            assert_eq!((t.find(&path), size(&t, id)), (Some(id), whole), "{round}: zurückgeholt");
        }
        let mut perm = fs::metadata(gone.join("unter")).unwrap().permissions();
        perm.set_readonly(true);
        fs::set_permissions(gone.join("unter"), perm).unwrap();
        assert_eq!(forever(&path, &Job::default()), Ok(()));
        t.remove(id);
        renew(&mut t);
        assert!(t.find(&path).is_none() && !gone.exists());
        assert_eq!(size(&t, t.find(&top).unwrap()).map(|a| (a.0, a.2)), Some((0, 0)));
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn loescht_alles_aber_nicht_hinter_verknuepfungen() {
        let d = place("baum");
        let (keep, gone) = (d.join("bleibt"), d.join("weg"));
        fs::create_dir_all(keep.join("unter")).unwrap();
        fs::write(keep.join("wichtig.txt"), "da").unwrap();
        fs::write(keep.join("unter/auch.txt"), "da").unwrap();
        // langer Pfad, schreibgeschützt, seltsamer Name, viele Dateien
        let deep = raw(&gone.join("x".repeat(120)).join("y".repeat(120)).join("z".repeat(60)).display().to_string());
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("nul"), "1").unwrap();
        fs::write(gone.join("schutz.txt"), "1").unwrap();
        fs::create_dir_all(gone.join("symbol/leer")).unwrap();
        for i in 0..500 {
            fs::write(gone.join(format!("{i}.dat")), "1").unwrap();
        }
        let link = |at: &Path| {
            let o = sys::quiet("cmd").args(["/c", "mklink", "/J"]).arg(at).arg(&keep).output().unwrap();
            assert!(o.status.success());
        };
        link(&gone.join("verweis"));
        // schreibgeschützt sind auch Ordner, der oberste und die Verknüpfung (deren Ziel bleibt, wie es ist)
        for p in ["schutz.txt", "symbol/leer", "symbol", "verweis", ""].map(|p| gone.join(p)) {
            let mut perm = fs::symlink_metadata(&p).unwrap().permissions();
            perm.set_readonly(true);
            fs::set_permissions(&p, perm).unwrap();
        }
        let job = Job::default();
        assert_eq!(forever(&gone.display().to_string(), &job), Ok(()));
        assert!(!gone.exists());
        assert_eq!(job.done.load(Relaxed), 502);
        // was schon weg ist, hat niemand gesperrt
        assert_eq!(to_bin(&gone.display().to_string(), 1).unwrap_err().why, super::super::MISSING);
        // die Verknüpfung selbst löschen
        link(&d.join("verweis"));
        assert_eq!(forever(&d.join("verweis").display().to_string(), &job), Ok(()));
        assert!(fs::symlink_metadata(d.join("verweis")).is_err());
        assert!(keep.join("wichtig.txt").exists() && keep.join("unter/auch.txt").exists());
        // was es nicht mehr gibt, ist gelöscht
        assert_eq!(forever(&gone.display().to_string(), &job), Ok(()));
        fs::remove_dir_all(d).unwrap();
    }

    /// Jeder Ordner enthält nur den nächsten: Scan, F5 und Löschen dürfen nicht auf dem Stapel des
    /// Aufrufers in die Tiefe gehen. Der ist hier absichtlich winzig.
    #[test]
    fn sehr_tief() {
        let d = place("ebenen");
        // unoptimiert braucht jede Ebene ein Vielfaches, und im Test ist auch der Stapel der Rechner klein
        const LEVELS: usize = if cfg!(debug_assertions) { 120 } else { 400 };
        let deep = |n: usize| raw(&format!("{}{}", d.display(), r"\a".repeat(n)));
        fs::create_dir_all(deep(LEVELS)).unwrap();
        fs::write(deep(LEVELS).join("ende"), vec![1; 5000]).unwrap();
        let top = d.display().to_string();
        let small = |f: Box<dyn FnOnce() + Send>| std::thread::Builder::new().stack_size(160 << 10).spawn(f).unwrap().join().unwrap();
        let (tree, late) = (std::sync::Arc::new(Mutex::new(None)), deep(1).join("neu"));
        let (t, p) = (tree.clone(), top.clone());
        small(Box::new(move || *t.lock().unwrap() = Some(crate::scan(&p, &Default::default()).unwrap())));
        // noch einmal so tief, neu dazugekommen
        fs::create_dir_all(raw(&format!("{}{}", late.display(), r"\b".repeat(LEVELS)))).unwrap();
        let t = tree.clone();
        small(Box::new(move || {
            let mut t = t.lock().unwrap();
            let t = t.as_mut().unwrap();
            if let Some(news) = crate::changes(t, &Default::default()).unwrap() {
                t.update(news);
                assert_eq!(t.dir(t.root).unwrap().folders as usize, 2 * LEVELS + 1);
            }
        }));
        assert_eq!(tree.lock().unwrap().as_ref().unwrap().dir(0).unwrap().files, 1);
        // so viel macht die Karte im Fenster
        small(Box::new(move || {
            let t = tree.lock().unwrap();
            let t = t.as_ref().unwrap();
            t.sort_ahead(0, 0);
            assert!(crate::report(t, 0, 5000, 5, 0).contains(" ende"));
        }));
        small(Box::new(move || assert_eq!(forever(&top, &Job::default()), Ok(()))));
        assert!(!d.exists());
    }

    #[test]
    fn nennt_das_programm_das_die_datei_offen_hat() {
        let d = place("offen");
        fs::write(d.join("frei.txt"), "1").unwrap();
        let f = d.join("film.mkv");
        fs::write(&f, "1").unwrap();
        let hold = OpenOptions::new().read(true).share_mode(1).open(&f).unwrap();
        let t = forever(&d.display().to_string(), &Job::default()).unwrap_err();
        assert_eq!((t.path.as_str(), t.left), (f.display().to_string().as_str(), 1));
        assert!(t.users.iter().any(|u| u.pid == std::process::id() && !u.closable), "{t:?}");
        assert!(!d.join("frei.txt").exists() && f.exists());
        // auch der Papierkorb fragt nicht erst Windows
        let t = to_bin(&f.display().to_string(), 1).unwrap_err();
        assert!(!t.users.is_empty() && f.exists());
        // eine kurze Sperre wartet es ab
        let (p, wait) = (d.display().to_string(), std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(600));
            drop(hold);
        }));
        assert_eq!(forever(&p, &Job::default()), Ok(()));
        wait.join().unwrap();
        assert!(!d.exists());
    }

    #[test]
    fn schliesst_nur_das_genannte_programm() {
        let d = place("schliessen");
        let f = d.join("film.mkv");
        fs::write(&f, "1").unwrap();
        let cmd = format!("$f=[IO.File]::Open('{}','Open','Read','Read'); Start-Sleep 60", f.display());
        let mut child = sys::quiet("powershell").args(["-NoProfile", "-Command", &cmd]).spawn().unwrap();
        let path = f.display().to_string();
        // Windows PowerShell kann auf einem ausgelasteten Rechner lange zum Starten brauchen
        let users = (0..400).find_map(|_| {
            std::thread::sleep(Duration::from_millis(100));
            Some(sys::users(&path)).filter(|u| !u.is_empty())
        });
        let users = users.expect("Sperre nicht gefunden");
        assert!(users.len() == 1 && users[0].pid == child.id() && users[0].closable, "{users:?}");
        // jemand anderes als vereinbart: Finger weg
        assert!(sys::close_users(&path, &[]).is_err());
        assert!(child.try_wait().unwrap().is_none());
        assert_eq!(sys::close_users(&path, &users), Ok(()));
        assert_eq!(forever(&path, &Job::default()), Ok(()));
        let _ = child.wait();
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn abbrechen_laesst_den_rest_stehen() {
        let d = place("halt");
        fs::write(d.join("a"), "1").unwrap();
        let job = Job::default();
        job.stop.store(true, Relaxed);
        assert!(forever(&d.display().to_string(), &job).unwrap_err().stopped);
        assert!(d.join("a").exists());
        fs::remove_dir_all(d).unwrap();
    }
}

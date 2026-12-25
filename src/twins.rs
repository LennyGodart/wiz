//! Doppelte Dateien. Erst zählt die Größe, dann Anfang und Ende, zuletzt jedes einzelne Byte.
//! Dateien, die nur in der Cloud liegen, bleiben unberührt: Lesen würde sie herunterladen.
use crate::tree::CLOUD;
use crate::{clean, human, sys, Progress, Tree};
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::fs::File;
use std::hash::{DefaultHasher, Hasher};
use std::io::{Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

pub mod archive;
use archive::Archive;

/// Kleinere Dateien bringen kaum Platz.
pub const LEAST: u64 = 1 << 20;
/// So viele Dateien sind je Vergleich höchstens gleichzeitig offen.
const MOST: usize = 200;
const ENDS: usize = 4096;

/// Dateien mit genau demselben Inhalt.
#[derive(Debug, PartialEq)]
pub struct Set {
    /// Größe jeder einzelnen
    pub size: u64,
    /// die älteste zuerst
    pub files: Vec<Twin>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Twin {
    pub id: u32,
    /// Änderung in Unix-Sekunden
    pub mtime: u32,
    /// Prüfsumme des Pfads. Nach einem Rescan kann die Nummer einer anderen Datei gehören
    place: u64,
    /// `sys::touched`, kurz bevor sie gelesen wurde. 0: unbekannt
    touched: i64,
}

fn place(path: &str) -> u64 {
    let mut h = DefaultHasher::new();
    h.write(path.as_bytes());
    h.finish()
}

impl Twin {
    pub fn new(id: u32, path: &str, mtime: u32) -> Twin {
        Twin { id, mtime, place: place(path), touched: sys::touched(path) }
    }

    /// Steht sie im Baum noch genauso da wie bei der Suche?
    pub fn here(&self, t: &Tree, size: u64) -> bool {
        t.exists(self.id) && t.nodes[self.id as usize].size == size && t.mtime(self.id) == self.mtime && place(&t.label(self.id)) == self.place
    }
}

impl Set {
    /// So viel wird frei, wenn nur eine bleibt.
    pub fn spare(&self) -> u64 {
        self.size * (self.files.len() as u64 - 1)
    }
}

/// Ordner, in denen dieselben Dateien am selben Platz liegen: eine Sicherung, eine zweite Fassung, ein
/// kopierter Fotoordner. Sonst stünde jede Datei darin als eigene Gruppe da.
pub struct Folders {
    /// nach Pfad sortiert
    pub tops: Vec<u32>,
    /// je Ordner seine Dateien, in der Reihenfolge von `sets`
    pub files: Vec<Vec<u32>>,
    /// Nummern der Gruppen
    pub sets: Vec<usize>,
    /// Platz, der frei wird, wenn nur ein Ordner sie behält
    pub spare: u64,
}

/// Darunter ist eine Zeile je Datei übersichtlicher.
const FEW: usize = 3;

/// Gruppen zusammenfassen, deren Dateien sich nur durch den Ordner weiter oben unterscheiden, das meiste zuerst.
pub fn folders(t: &Tree, sets: &[Set]) -> Vec<Folders> {
    let mut all: HashMap<Vec<u32>, Folders> = HashMap::new();
    for (i, s) in sets.iter().enumerate() {
        // alle zugleich nach oben, solange sie gleich heißen
        let mut at: Vec<(u32, u32)> = s.files.iter().map(|f| (f.id, f.id)).collect();
        while at.iter().all(|x| x.0 != t.root && t.name(x.0) == t.name(at[0].0)) {
            at.iter_mut().for_each(|x| x.0 = t.nodes[x.0 as usize].parent);
        }
        if at[0].0 == at[0].1 {
            continue; // schon die Dateien heißen verschieden
        }
        at.sort_unstable();
        let tops: Vec<u32> = at.iter().map(|x| x.0).collect();
        let f = all.entry(tops.clone()).or_insert_with(|| Folders { files: vec![vec![]; tops.len()], tops, sets: vec![], spare: 0 });
        f.files.iter_mut().zip(&at).for_each(|(list, x)| list.push(x.1));
        f.sets.push(i);
        f.spare += s.spare();
    }
    let mut all: Vec<Folders> = all.into_values().filter(|f| f.sets.len() >= FEW).collect();
    for f in &mut all {
        let mut both: Vec<(String, u32, Vec<u32>)> = f.tops.iter().zip(f.files.drain(..)).map(|(&i, list)| (t.label(i), i, list)).collect();
        both.sort();
        (f.tops, f.files) = both.into_iter().map(|x| (x.1, x.2)).unzip();
    }
    all.sort_by_key(|f| (std::cmp::Reverse(f.spare), f.sets[0]));
    all
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Row {
    Folders(usize),
    Set(usize),
}

/// Ordner und alle Gruppen, die in keinem davon stecken, das meiste zuerst.
pub fn rows(sets: &[Set], folders: &[Folders]) -> Vec<Row> {
    let held: HashSet<usize> = folders.iter().flat_map(|f| f.sets.iter().copied()).collect();
    let mut all: Vec<(u64, Row)> = folders.iter().enumerate().map(|(i, f)| (f.spare, Row::Folders(i))).collect();
    all.extend(sets.iter().enumerate().filter(|(i, _)| !held.contains(i)).map(|(i, s)| (s.spare(), Row::Set(i))));
    all.sort_by_key(|x| std::cmp::Reverse(x.0));
    all.into_iter().map(|x| x.1).collect()
}

/// Als Text, für Terminal und KI.
pub fn list(t: &Tree, found: &Found, most: usize) -> String {
    let sets = &found.sets;
    let folders = folders(t, sets);
    let rows = rows(sets, &folders);
    let mut out = String::new();
    for &r in rows.iter().take(most) {
        let (spare, what, ids): (u64, String, Vec<u32>) = match r {
            Row::Folders(i) => (folders[i].spare, format!("{} gleiche Dateien in diesen Ordnern", folders[i].sets.len()), folders[i].tops.clone()),
            Row::Set(i) => (sets[i].spare(), format!("{} mal {}", sets[i].files.len(), human(sets[i].size)), sets[i].files.iter().map(|f| f.id).collect()),
        };
        let _ = writeln!(out, "{:>10} zu viel, {what}", human(spare));
        for i in ids {
            let _ = writeln!(out, "            {}", t.label(i));
        }
    }
    if rows.len() > most {
        let _ = writeln!(out, "… {} weitere", rows.len() - most);
    }
    if !found.archives.is_empty() {
        let sum = found.archives.iter().map(|z| t.alloc(z.file.id)).sum();
        let _ = writeln!(out, "\n{:>10} in {} ZIP- und RAR-Dateien, deren Inhalt unverändert ausgepackt daneben liegt", human(sum), found.archives.len());
        for z in found.archives.iter().take(most) {
            let _ = writeln!(out, "{:>22}  {}", human(t.alloc(z.file.id)), t.label(z.file.id));
        }
        if found.archives.len() > most {
            let _ = writeln!(out, "{:>22}  … {} weitere", "", found.archives.len() - most);
        }
    }
    out
}

struct One {
    id: u32,
    mtime: u32,
    path: String,
}

/// Der Auftrag. Er hält den Baum nicht fest, damit sich der inzwischen ändern darf.
pub struct Search {
    groups: Vec<(u64, Vec<One>)>,
    /// ZIP und RAR: (Größe, Datei)
    archives: Vec<(u64, One)>,
    /// auf einer Festplatte mit Kopf nacheinander lesen
    threads: usize,
}

pub struct Found {
    /// das meiste zuerst
    pub sets: Vec<Set>,
    /// schon ausgepackt, das größte zuerst
    pub archives: Vec<Archive>,
    /// ließen sich nicht lesen
    pub skipped: u64,
}

impl Search {
    /// Alles unter `below`. Programme und Windows bleiben außen vor, dort sind Kopien Absicht.
    pub fn new(t: &Tree, below: u32, now: u32) -> Self {
        // was sich schon als Ganzes aufräumen lässt, muss hier nicht noch einmal auftauchen
        let junk: HashSet<u32> = clean::find(t, now).into_iter().filter(|g| g.how != clean::How::Pick).flat_map(|g| g.ids).filter(|&i| t.is_dir(i)).collect();
        let mut all: Vec<(u64, u32)> = t
            .nodes
            .par_iter()
            .enumerate()
            .filter(|(_, n)| n.size >= LEAST && n.name != 0 && !n.is_dir() && n.alloc > 0 && n.tag & CLOUD == 0 && t.dir(n.parent).is_some())
            .map(|(i, n)| (n.size, i as u32))
            .collect();
        all.par_sort_unstable();
        // `x.` hält Windows beim Lesen für `x`, dann vergliche wiz eine Datei mit sich selbst
        let one = |i: u32| Some(One { id: i, mtime: t.mtime(i), path: t.label(i) }).filter(|o| !sys::odd(&o.path));
        let mine = |i: u32| !clean::foreign(t, i, &junk) && t.is_under(i, below);
        let packed: Vec<usize> = (0..).zip(&t.exts).filter(|x| matches!(&*x.1.name, "zip" | "rar")).map(|x| x.0).collect();
        let mut archives: Vec<(u64, One)> = all.iter().filter(|x| packed.contains(&(t.nodes[x.1 as usize].ext() as usize)) && mine(x.1)).filter_map(|x| Some((x.0, one(x.1)?))).collect();
        let several: Vec<&[(u64, u32)]> = all.chunk_by(|a, b| a.0 == b.0).filter(|g| g.len() > 1).collect();
        let mut groups: Vec<(u64, Vec<One>)> = several
            .into_par_iter()
            .map(|g| (g[0].0, g.iter().filter(|x| mine(x.1)).filter_map(|x| one(x.1)).collect::<Vec<_>>()))
            .filter(|g| g.1.len() > 1)
            .collect();
        if t.is_remote() {
            groups.clear();
            archives.clear();
        }
        // Großes zuerst
        groups.reverse();
        archives.reverse();
        Search { groups, archives, threads: if sys::spins(&t.root_path) { 1 } else { 8 } }
    }

    /// Dauert, je nachdem wie viel zu lesen ist. `prog` zählt im Schritt 0 Dateien, im Schritt 1 Bytes.
    pub fn run(self, prog: &Progress) -> Result<Found, String> {
        // eigene Threads: Die gemeinsamen braucht die Oberfläche zum Suchen und Zeichnen
        let pool = rayon::ThreadPoolBuilder::new().num_threads(self.threads).build().map_err(|e| e.to_string())?;
        let skipped = AtomicU64::new(0);
        let start = Instant::now();
        let begin = |step: u32, total: u64| {
            prog.done.store(0, Relaxed);
            prog.total.store(total.max(1), Relaxed);
            prog.step.store(step, Relaxed);
        };
        begin(0, self.groups.iter().map(|g| g.1.len() as u64).sum::<u64>() + self.archives.len() as u64);
        let (mut sets, archives): (Vec<Set>, Vec<Archive>) = pool.install(|| {
            let alike: Vec<(u64, Vec<One>)> = self.groups.into_par_iter().with_max_len(1).flat_map_iter(|(size, g)| alike(size, g, &skipped, prog).into_iter().map(move |c| (size, c))).collect();
            crate::prof("Doppelte: Anfang und Ende verglichen", start.elapsed());
            let likely = |(size, one)| {
                let z = archive::likely(one, size).filter(|_| prog.go_on().is_ok());
                prog.done.fetch_add(1, Relaxed);
                z
            };
            let archives: Vec<archive::Likely> = self.archives.into_par_iter().with_max_len(1).filter_map(likely).collect();
            crate::prof("Doppelte: Archive angesehen", start.elapsed());
            begin(1, alike.iter().map(|(size, g)| size * g.len() as u64).sum::<u64>() + archives.iter().map(|z| z.bytes()).sum::<u64>());
            // zugleich: Am Ende liest oft nur noch ein einziger Vergleich großer Dateien
            let sets = || alike.into_par_iter().with_max_len(1).flat_map_iter(|(size, g)| equal(size, g, &skipped, prog).into_iter().map(move |files| Set { size, files })).collect();
            rayon::join(sets, || archives.into_par_iter().with_max_len(1).filter_map(|z| archive::check(z, prog)).collect())
        });
        prog.go_on().map_err(|_| "Suche gestoppt")?;
        sets.sort_by_key(|s| (std::cmp::Reverse(s.spare()), s.files[0].id));
        Ok(Found { sets, archives, skipped: skipped.into_inner() })
    }
}

/// Speicher zum Lesen. Unter Windows an ganzen Blöcken ausgerichtet, das verlangt `raw`.
#[cfg(windows)]
use crate::disk::Buf;
#[cfg(not(windows))]
struct Buf(Vec<u8>);
#[cfg(not(windows))]
impl Buf {
    fn new(n: usize) -> Self {
        Buf(vec![0; n])
    }
}
#[cfg(not(windows))]
impl std::ops::Deref for Buf {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.0
    }
}
#[cfg(not(windows))]
impl std::ops::DerefMut for Buf {
    fn deref_mut(&mut self) -> &mut [u8] {
        &mut self.0
    }
}

/// Zum Lesen öffnen, ohne dass etwas aus der Cloud geladen wird. Hat sie sich seit dem Scan geändert, zählt
/// sie nicht mit. `raw` liest unter Windows am Zwischenspeicher vorbei: schneller, und er bleibt, wie er ist.
#[cfg_attr(not(windows), allow(unused_variables))]
fn open(f: &One, size: u64, raw: bool) -> Option<File> {
    let mut o = File::options();
    o.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        o.share_mode(7).custom_flags(0x0010_0000 | if raw { 0x2000_0000 } else { 0 }); // OPEN_NO_RECALL, NO_BUFFERING
    }
    let file = o.open(&f.path).ok()?;
    let m = file.metadata().ok()?;
    (m.is_file() && m.len() == size && unix(&m) == f.mtime).then_some(file)
}

fn unix(m: &std::fs::Metadata) -> u32 {
    m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs().min(u32::MAX as u64) as u32)
}

/// Gibt es diese Datei noch, unverändert seit dem Scan?
fn still(path: &str, size: u64, mtime: u32) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.len() == size && unix(&m) == mtime)
}

/// Sind beide noch gleich, und wirklich zwei Dateien statt zwei Wege zur selben? Manche Programme stellen nach
/// dem Schreiben das alte Datum wieder ein (VeraCrypt bei seinen Containern). Wurde seit der Suche eine der
/// beiden angefasst oder lässt sich das nicht sagen, wird darum noch einmal verglichen.
pub fn both(a: (&str, &Twin), b: (&str, &Twin), size: u64, look: &Progress) -> bool {
    [a, b].iter().all(|x| still(x.0, size, x.1.mtime))
        && matches!((sys::file_id(a.0), sys::file_id(b.0)), (Some(x), Some(y)) if x != y)
        && ([a, b].iter().all(|x| x.1.touched != 0 && sys::touched(x.0) == x.1.touched) || same([a, b].map(|x| One { id: x.1.id, mtime: x.1.mtime, path: x.0.into() }), size, look))
}

/// Solange das lebt, ist der Vergleich im Fenster zu sehen.
struct Shown<'a>(&'a Progress);
impl<'a> Shown<'a> {
    fn new(look: &'a Progress, bytes: u64) -> Self {
        look.done.store(0, Relaxed);
        look.total.store(bytes, Relaxed);
        Shown(look)
    }
}
impl Drop for Shown<'_> {
    fn drop(&mut self) {
        self.0.total.store(0, Relaxed);
    }
}

/// Byte für Byte derselbe Inhalt?
fn same(pair: [One; 2], size: u64, look: &Progress) -> bool {
    let _shown = Shown::new(look, size);
    let mut open = pair.iter().filter_map(|one| Some((open(one, size, true)?, Buf::new(1 << 20))));
    let (Some((mut a, mut x)), Some((mut b, mut y))) = (open.next(), open.next()) else { return false };
    let mut left = size;
    while left > 0 {
        let n = left.min(1 << 20) as usize;
        // beide zugleich, sonst wartet über das Netz immer eine auf die andere
        if look.go_on().is_err() || rayon::join(|| fill(&mut a, &mut x, n), || fill(&mut b, &mut y, n)) != (true, true) || x[..n] != y[..n] {
            return false;
        }
        left -= n as u64;
        look.done.fetch_add(n as u64, Relaxed);
    }
    true
}

/// Nach Anfang und Ende trennen. Mehrere Namen derselben Datei belegen keinen Platz, einer genügt.
fn alike(size: u64, g: Vec<One>, skipped: &AtomicU64, prog: &Progress) -> Vec<Vec<One>> {
    let mut by: HashMap<u64, Vec<One>> = HashMap::new();
    for f in g {
        if prog.go_on().is_err() {
            return vec![];
        }
        let hash = open(&f, size, false).and_then(|mut file| {
            let (mut b, mut h) = ([0u8; ENDS], DefaultHasher::new());
            file.read_exact(&mut b).ok()?;
            h.write(&b);
            file.seek(SeekFrom::End(-(ENDS as i64))).ok()?;
            file.read_exact(&mut b).ok()?;
            h.write(&b);
            Some(h.finish())
        });
        match hash {
            Some(h) => by.entry(h).or_default().push(f),
            None => _ = skipped.fetch_add(1, Relaxed),
        }
        prog.done.fetch_add(1, Relaxed);
    }
    let mut out = Vec::new();
    for mut c in by.into_values().filter(|c| c.len() > 1) {
        let mut seen = HashSet::new();
        c.retain(|f| sys::file_id(&f.path).is_some_and(|id| seen.insert(id)));
        while c.len() > 1 {
            let rest = c.split_off(c.len().min(MOST));
            out.push(std::mem::replace(&mut c, rest));
        }
    }
    out
}

/// Das nächste Stück mit `n` Bytes. Verlangt wird immer ein voller Puffer, am Ende der Datei kommt weniger.
fn fill(file: &mut File, buf: &mut [u8], n: usize) -> bool {
    let mut got = 0;
    while got < n {
        match file.read(&mut buf[got..]) {
            Ok(more) if more > 0 => got += more,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            _ => return false,
        }
    }
    true
}

/// Alle nebeneinander lesen und trennen, sobald sich ein Stück unterscheidet.
fn equal(size: u64, g: Vec<One>, skipped: &AtomicU64, prog: &Progress) -> Vec<Vec<Twin>> {
    struct Open {
        one: One,
        twin: Twin,
        file: File,
        buf: Buf,
    }
    let all = size * g.len() as u64;
    let part = ((4 << 20) / g.len()).clamp(16 << 10, 1 << 20) & !4095;
    let bad = || skipped.fetch_add(1, Relaxed);
    let first: Vec<Open> = g
        .into_iter()
        .filter_map(|one| match open(&one, size, true) {
            Some(file) => Some(Open { twin: Twin::new(one.id, &one.path, one.mtime), one, file, buf: Buf::new(part) }),
            None => {
                bad();
                None
            }
        })
        .collect();
    let (mut classes, mut at, mut read) = (vec![first], 0u64, 0u64);
    while at < size && !classes.is_empty() && prog.go_on().is_ok() {
        let n = part.min((size - at) as usize);
        let mut next: Vec<Vec<Open>> = Vec::new();
        for c in classes {
            let from = next.len();
            for mut f in c {
                if !fill(&mut f.file, &mut f.buf, n) {
                    bad();
                    continue;
                }
                read += n as u64;
                prog.done.fetch_add(n as u64, Relaxed);
                match next[from..].iter_mut().find(|o| o[0].buf[..n] == f.buf[..n]) {
                    Some(o) => o.push(f),
                    None => next.push(vec![f]),
                }
            }
        }
        next.retain(|c| c.len() > 1);
        classes = next;
        at += n as u64;
    }
    if prog.go_on().is_err() {
        return vec![];
    }
    prog.done.fetch_add(all - read, Relaxed); // früh verschieden, der Rest entfällt
    let mut out = Vec::new();
    for c in classes {
        // vielleicht wurde gerade in eine geschrieben
        let mut c: Vec<(One, Twin)> = c.into_iter().map(|f| (f.one, f.twin)).filter(|(f, _)| still(&f.path, size, f.mtime)).collect();
        c.sort_by(|(a, _), (b, _)| (a.mtime, a.path.len(), &a.path).cmp(&(b.mtime, b.path.len(), &b.path)));
        if c.len() > 1 {
            out.push(c.into_iter().map(|x| x.1).collect());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// `x.` und `x` sind für Windows sonst dieselbe Datei: Dann verglichen wir eine mit sich selbst.
    #[cfg(windows)]
    #[test]
    fn punkt_am_ende() {
        let top = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("target/punkt-{}", std::process::id()));
        let raw = |p: &str| std::path::PathBuf::from(format!(r"\\?\{}\{p}", top.display().to_string().replace('/', "\\")));
        let _ = fs::remove_dir_all(raw(""));
        for (dir, name, b) in [("", "x", 1u8), ("", "x.", 2), ("a", "y", 3), ("a.", "y", 4), ("", "gleich", 5), ("", "auch", 5)] {
            fs::create_dir_all(raw(dir)).unwrap();
            let p = raw(&format!("{dir}\\{name}").trim_start_matches('\\'));
            fs::write(&p, vec![b; 1_200_000]).unwrap();
            fs::File::options().write(true).open(&p).unwrap().set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000)).unwrap();
        }
        let t = crate::scan(&top.display().to_string().replace('/', "\\"), &Progress::default()).unwrap();
        let found = Search::new(&t, t.root, 0).run(&Progress::default()).unwrap();
        let mut got: Vec<Vec<&str>> = found.sets.iter().map(|s| s.files.iter().map(|f| t.name(f.id)).collect()).collect();
        got.iter_mut().for_each(|g| g.sort());
        assert_eq!(got, [["auch", "gleich"]]);
        fs::remove_dir_all(raw("")).unwrap();
    }

    /// Zwei Fassungen desselben Ordners stehen einmal da, nicht einmal je Datei.
    #[test]
    fn gleiche_ordner() {
        let top = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("target/ordner-{}", std::process::id()));
        let _ = fs::remove_dir_all(&top);
        let make = |p: &str| {
            fs::create_dir_all(top.join(p).parent().unwrap()).unwrap();
            fs::write(top.join(p), "x").unwrap();
        };
        // `alt` liegt mitten in `neu`, das vierte Paar nur in zwei anderen Ordnern, das fünfte heißt verschieden
        let all: [&[&str]; 6] = [
            &["neu/x/a.bin", "neu/alt/x/a.bin"],
            &["neu/alt/x/b.bin", "neu/x/b.bin"],
            &["neu/c.bin", "neu/alt/c.bin"],
            &["neu/d.bin", "fotos/d.bin"],
            &["fotos/e.bin", "fotos/e (2).bin"],
            &["neu/f.bin", "neu/alt/f.bin", "fotos/f.bin"],
        ];
        all.iter().flat_map(|s| s.iter()).for_each(|p| make(p));
        let t = crate::scan(top.to_str().unwrap(), &Progress::default()).unwrap();
        let id = |p: &str| t.find(&top.join(p).display().to_string().replace('/', std::path::MAIN_SEPARATOR_STR)).unwrap();
        let sets: Vec<Set> = all.iter().map(|s| Set { size: 10, files: s.iter().map(|p| Twin { id: id(p), mtime: 0, place: 0, touched: 0 }).collect() }).collect();
        let got = folders(&t, &sets);
        assert_eq!(got.len(), 1);
        assert_eq!((&got[0].tops, &got[0].sets, got[0].spare), (&vec![id("neu"), id("neu/alt")], &vec![0, 1, 2], 30));
        assert_eq!(got[0].files, [["neu/x/a.bin", "neu/x/b.bin", "neu/c.bin"].map(id), ["neu/alt/x/a.bin", "neu/alt/x/b.bin", "neu/alt/c.bin"].map(id)]);
        assert_eq!(rows(&sets, &got), [Row::Folders(0), Row::Set(5), Row::Set(3), Row::Set(4)]);
        let text = list(&t, &Found { sets, archives: vec![], skipped: 0 }, 2);
        assert!(text.contains("30 B zu viel, 3 gleiche Dateien in diesen Ordnern\n") && text.contains(&format!("            {}\n", t.label(id("neu/alt")))), "{text}");
        assert!(text.contains("20 B zu viel, 3 mal 10 B\n") && text.ends_with("… 2 weitere\n") && !text.contains("a.bin"), "{text}");
        fs::remove_dir_all(&top).unwrap();
    }

    #[test]
    fn nur_wirklich_gleiche() {
        let top = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("target/twins-{}", std::process::id()));
        let _ = fs::remove_dir_all(&top);
        let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        let put = |p: &str, at: usize, n: usize| {
            let p = top.join(p);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            let mut b = vec![7u8; n];
            b[at] ^= 1;
            fs::write(p, b).unwrap();
        };
        const N: usize = 3 << 20;
        put("a/film.mp4", 0, N);
        put("b/Kopie von film.mp4", 0, N);
        put("c/film (2).mp4", 0, N);
        File::options().write(true).open(top.join("c/film (2).mp4")).unwrap().set_modified(old).unwrap();
        // gleich groß, Anfang und Ende gleich, ein einziges Byte in der Mitte anders
        put("a/fast.bin", N / 2, N);
        put("b/fast.bin", N / 2 + 1, N);
        // zweimal zwei gleiche mit derselben Größe
        put("d/eins", N / 2 + 9, N);
        put("d/zwei", N / 2 + 9, N);
        // zu klein, und nur ein zweiter Name
        put("a/klein", 0, 5000);
        put("b/klein", 0, 5000);
        put("a/allein.iso", 0, N + 1);
        fs::hard_link(top.join("a/allein.iso"), top.join("b/zweiter Name.iso")).unwrap();
        put("Program Files/film.mp4", 0, N);
        let t = crate::scan(top.to_str().unwrap(), &Progress::default()).unwrap();
        let prog = Progress::default();
        let found = Search::new(&t, t.root, 0).run(&prog).unwrap();
        let mut got: Vec<Vec<&str>> = found.sets.iter().map(|s| s.files.iter().map(|f| t.name(f.id)).collect()).collect();
        got[1].sort();
        assert_eq!(got, [vec!["film (2).mp4", "film.mp4", "Kopie von film.mp4"], vec!["eins", "zwei"]]);
        assert_eq!((found.sets[0].spare(), found.skipped), (2 * N as u64, 0));
        assert_eq!(prog.done.load(Relaxed), prog.total.load(Relaxed));

        // Ein USB-Stick sagt nicht, wann zuletzt geschrieben wurde: dann zählt der Inhalt
        let blind = |p: &str| {
            let p = top.join(p).display().to_string();
            assert_ne!(sys::touched(&p), 0);
            (Twin { touched: 0, ..Twin::new(0, &p, unix(&fs::metadata(&p).unwrap())) }, p)
        };
        let ((a, x), (b, y)) = (blind("d/eins"), blind("d/zwei"));
        let look = Progress::default();
        let equal = || both((&x, &a), (&y, &b), N as u64, &look);
        assert!(equal() && (look.done.load(Relaxed), look.total.load(Relaxed)) == (N as u64, 0));
        let when = fs::metadata(&y).unwrap().modified().unwrap();
        put("d/zwei", N / 2, N);
        File::options().write(true).open(&y).unwrap().set_modified(when).unwrap();
        assert!(!equal());

        // seit dem Scan verändert, verschwunden, gestoppt
        put("b/Kopie von film.mp4", 5, N);
        File::options().write(true).open(top.join("b/Kopie von film.mp4")).unwrap().set_modified(old).unwrap();
        fs::remove_file(top.join("d/zwei")).unwrap();
        let found = Search::new(&t, t.root, 0).run(&Progress::default()).unwrap();
        assert_eq!((found.sets.len(), found.sets[0].files.len(), found.skipped), (1, 2, 2));
        let halt = Progress::default();
        halt.stop.store(true, Relaxed);
        assert!(Search::new(&t, t.root, 0).run(&halt).is_err());
        fs::remove_dir_all(&top).unwrap();
    }
}

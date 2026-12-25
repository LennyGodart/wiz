//! Doppelte Dateien. Erst zählt die Größe, dann Anfang und Ende, zuletzt jedes einzelne Byte.
//! Dateien, die nur in der Cloud liegen, bleiben unberührt: Lesen würde sie herunterladen.
use crate::{clean, sys, Progress, Tree};
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::hash::{DefaultHasher, Hasher};
use std::io::{Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

/// Kleinere Dateien bringen kaum Platz.
pub const LEAST: u64 = 1 << 20;
/// So viele Dateien sind je Vergleich höchstens gleichzeitig offen.
const MOST: usize = 200;
/// OFFLINE, RECALL_ON_OPEN, RECALL_ON_DATA_ACCESS
const CLOUD: u32 = 0x1000 | 0x4_0000 | 0x40_0000;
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
}

fn place(path: &str) -> u64 {
    let mut h = DefaultHasher::new();
    h.write(path.as_bytes());
    h.finish()
}

impl Twin {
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

struct One {
    id: u32,
    mtime: u32,
    path: String,
}

/// Der Auftrag. Er hält den Baum nicht fest, damit sich der inzwischen ändern darf.
pub struct Search {
    groups: Vec<(u64, Vec<One>)>,
    /// auf einer Festplatte mit Kopf nacheinander lesen
    threads: usize,
}

pub struct Found {
    /// das meiste zuerst
    pub sets: Vec<Set>,
    /// ließen sich nicht lesen
    pub skipped: u64,
}

impl Search {
    /// Alles unter `below`. Programme und Windows bleiben außen vor, dort sind Kopien Absicht.
    pub fn new(t: &Tree, below: u32, now: u32) -> Self {
        // was sich schon als Ganzes aufräumen lässt, muss hier nicht noch einmal auftauchen
        let junk: HashSet<u32> = clean::find(t, now).into_iter().flat_map(|g| g.ids).filter(|&i| t.is_dir(i)).collect();
        let mut all: Vec<(u64, u32)> = t
            .nodes
            .par_iter()
            .enumerate()
            .filter(|(_, n)| n.size >= LEAST && n.name != 0 && !n.is_dir() && n.alloc > 0 && n.attrs & CLOUD == 0 && t.dir(n.parent).is_some())
            .map(|(i, n)| (n.size, i as u32))
            .collect();
        all.par_sort_unstable();
        let several: Vec<&[(u64, u32)]> = all.chunk_by(|a, b| a.0 == b.0).filter(|g| g.len() > 1).collect();
        let mut groups: Vec<(u64, Vec<One>)> = several
            .into_par_iter()
            .map(|g| (g[0].0, g.iter().filter(|x| !clean::foreign(t, x.1, &junk) && t.is_under(x.1, below)).map(|x| One { id: x.1, mtime: t.mtime(x.1), path: t.label(x.1) }).collect::<Vec<_>>()))
            .filter(|g| g.1.len() > 1)
            .collect();
        if t.is_remote() {
            groups.clear();
        }
        groups.reverse(); // Großes zuerst
        Search { groups, threads: if sys::spins(&t.root_path) { 1 } else { 8 } }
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
        begin(0, self.groups.iter().map(|g| g.1.len() as u64).sum());
        let mut sets: Vec<Set> = pool.install(|| {
            let alike: Vec<(u64, Vec<One>)> = self.groups.into_par_iter().with_max_len(1).flat_map_iter(|(size, g)| alike(size, g, &skipped, prog).into_iter().map(move |c| (size, c))).collect();
            crate::prof("Doppelte: Anfang und Ende verglichen", start.elapsed());
            begin(1, alike.iter().map(|(size, g)| size * g.len() as u64).sum());
            alike.into_par_iter().with_max_len(1).flat_map_iter(|(size, g)| equal(size, g, &skipped, prog).into_iter().map(move |files| Set { size, files })).collect()
        });
        prog.go_on().map_err(|_| "Suche gestoppt")?;
        sets.sort_by_key(|s| (std::cmp::Reverse(s.spare()), s.files[0].id));
        Ok(Found { sets, skipped: skipped.into_inner() })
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

/// Beide (Pfad, Änderung) noch unverändert, und wirklich zwei Dateien statt zwei Wege zur selben?
pub fn both(a: (&str, u32), b: (&str, u32), size: u64) -> bool {
    still(a.0, size, a.1) && still(b.0, size, b.1) && matches!((sys::file_id(a.0), sys::file_id(b.0)), (Some(x), Some(y)) if x != y)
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
        file: File,
        buf: Buf,
    }
    let all = size * g.len() as u64;
    let part = ((4 << 20) / g.len()).clamp(16 << 10, 1 << 20) & !4095;
    let bad = || skipped.fetch_add(1, Relaxed);
    let first: Vec<Open> = g
        .into_iter()
        .filter_map(|one| match open(&one, size, true) {
            Some(file) => Some(Open { one, file, buf: Buf::new(part) }),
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
        let mut c: Vec<One> = c.into_iter().map(|f| f.one).filter(|f| still(&f.path, size, f.mtime)).collect();
        c.sort_by(|a, b| (a.mtime, a.path.len(), &a.path).cmp(&(b.mtime, b.path.len(), &b.path)));
        if c.len() > 1 {
            out.push(c.iter().map(|f| Twin { id: f.id, mtime: f.mtime, place: place(&f.path) }).collect());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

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

//! Der Verzeichnisbaum: flache Tabellen statt Millionen einzelner Objekte.
//! Ein Knoten = ein MFT-Eintrag (40 Byte), Namen liegen hintereinander in der `Arena`.
use crate::names::{Arena, ExtTable};
use rayon::prelude::*;
use std::cell::UnsafeCell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::*};
use std::sync::{Arc, Mutex};

pub const NONE: u32 = u32::MAX;
/// Eigenes Bit in `Node::attrs`; Windows benutzt es dort nicht.
pub const DIR: u32 = 1 << 31;
/// So viele größte Dateien merkt sich der Baum.
pub const BIGGEST: usize = 1000;

/// Nur Zahlen. Alles 0 = leerer Platz.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Node {
    /// Dateien: Größe des Inhalts. Ordner: 0 (die Summen stehen in `DirAgg`)
    pub size: u64,
    /// belegter Platz (bei Ordnern: nur der Ordner-Index selbst)
    pub alloc: u64,
    pub parent: u32,
    /// Position in der Arena, 0 = Platz unbenutzt
    pub name: u32,
    /// Unix-Sekunden
    pub mtime: u32,
    pub attrs: u32,
    /// Index in `Tree::exts` (nur Dateien)
    pub ext: u32,
    /// 1 = Name ist nur der DOS-Kurzname
    pub short: u32,
}

impl Node {
    #[inline]
    pub fn is_dir(&self) -> bool {
        self.attrs & DIR != 0
    }
    /// Andere Datei, anderer Ort oder andere Größe? Beide Namen liegen in derselben Arena, aber an
    /// verschiedenen Stellen.
    pub fn differs(&self, o: &Node, arena: &Arena) -> bool {
        (self.name == 0) != (o.name == 0)
            || (self.size, self.alloc, self.parent, self.mtime, self.attrs) != (o.size, o.alloc, o.parent, o.mtime, o.attrs)
            || self.name != 0 && arena.get(self.name) != arena.get(o.name)
    }
}

/// Summen eines Ordners samt allem darunter.
#[derive(Clone, Copy, Default, Debug)]
pub struct DirAgg {
    pub size: u64,
    pub alloc: u64,
    pub files: u32,
    pub folders: u32,
    /// neueste Änderung im ganzen Teilbaum
    pub mtime: u32,
    kid_start: u32,
    kid_len: u32,
}

#[derive(Clone, Debug, Default)]
pub struct ExtStat {
    /// klein geschrieben, ohne Punkt; leer = ohne Endung
    pub name: String,
    pub size: u64,
    pub alloc: u64,
    pub files: u64,
}

/// Wonach sortiert und gezeichnet wird.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum Metric {
    /// wirklich belegter Platz auf der Platte
    #[default]
    Alloc,
    /// Größe des Inhalts (kann bei komprimierten und Cloud-Dateien viel größer sein)
    Size,
}

pub struct Tree {
    pub metric: Metric,
    pub nodes: Vec<Node>,
    pub arena: Arc<Arena>,
    pub table: Arc<ExtTable>,
    /// Stand im Änderungsjournal; None = der nächste Scan muss alles lesen
    pub mark: Option<crate::Mark>,
    /// dasselbe für Ergebnisse, die Ordner für Ordner entstanden sind
    pub trail: Option<crate::Trail>,
    /// Die Nummern der Knoten sind dieselben wie im Ergebnis davor.
    pub follows: bool,
    /// Knoten, die Ordner sein könnten, aufsteigend und ohne Doppelte. Keiner darf fehlen; leer = unbekannt.
    pub known: Vec<u32>,
    /// nur bei Servern: echte (Dateien, Ordner) je Knoten, denn Kleinkram kommt dort zusammengefasst an
    pub counts: Option<Vec<(u32, u32)>>,
    pub root: u32,
    pub root_path: PathBuf,
    /// Knoten -> Platz in `dirs` (NONE = Datei, leer oder nicht erreichbar)
    dir_ix: Vec<u32>,
    dirs: Vec<DirAgg>,
    kids: Kids,
    /// Statistik je Endung, Index = `Node::ext`
    pub exts: Vec<ExtStat>,
    /// Endungen nach Größe, größte zuerst
    pub ext_order: Vec<u32>,
    /// größte Dateien, absteigend
    pub biggest: Vec<u32>,
    pub errors: u64,
    pub secs: f64,
    pub method: String,
}

/// Zeiger, den mehrere Threads benutzen dürfen, solange jeder nur seine eigenen Plätze beschreibt.
pub(crate) struct Ptr<T>(pub *mut T);
unsafe impl<T> Sync for Ptr<T> {}
unsafe impl<T> Send for Ptr<T> {}
impl<T> Ptr<T> {
    /// # Safety: Index gültig, kein zweiter Zugriff auf denselben Platz
    #[inline]
    pub unsafe fn at(&self, i: usize) -> *mut T {
        self.0.add(i)
    }
}

/// Inhalt aller Ordner hintereinander. Sortiert wird ein Ordner erst, wenn ihn jemand ansieht:
/// das sind ein paar Hundert von Hunderttausenden.
#[derive(Default)]
struct Kids {
    ids: UnsafeCell<Vec<u32>>,
    /// je Ordner: sortiert und damit ab jetzt unveränderlich
    done: Vec<AtomicBool>,
    lock: Mutex<()>,
}
// Verändert wird ein Bereich nur unter `lock` und nur, solange `done` nicht gesetzt ist; gelesen
// wird er erst danach. Alles andere braucht &mut.
unsafe impl Sync for Kids {}

#[derive(Default)]
struct Acc {
    size: AtomicU64,
    alloc: AtomicU64,
    files: AtomicU32,
    folders: AtomicU32,
    mtime: AtomicU32,
    kids: AtomicU32,
    /// Unterordner, und wie viele davon schon fertig summiert sind
    subs: AtomicU32,
    ready: AtomicU32,
}

/// Leeren, Platz für `n`. Der alte Speicher wird weiter benutzt, wenn er reicht.
fn renew(v: &mut Vec<u32>, n: usize) {
    v.clear();
    if v.capacity() < n {
        *v = vec![];
        v.reserve_exact(n + SPARE);
    }
}

/// So viele Einträge dürfen bis zum nächsten Umzug dazukommen.
pub(crate) const SPARE: usize = 1 << 16;

/// Platz für `more` weitere Knoten. Wächst sonst auf das Doppelte, und das wären schnell 100 MB.
#[cfg(windows)]
pub(crate) fn make_room(nodes: &mut Vec<Node>, more: usize) {
    if nodes.capacity() - nodes.len() < more {
        nodes.reserve_exact(more + SPARE);
    }
}

/// Auf die `BIGGEST` größten kürzen.
fn cut(big: &mut Vec<(u64, u32)>) {
    if big.len() > BIGGEST {
        big.select_nth_unstable_by(BIGGEST - 1, |a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        big.truncate(BIGGEST);
    }
}

impl Tree {
    pub fn new(nodes: Vec<Node>, arena: impl Into<Arc<Arena>>, table: impl Into<Arc<ExtTable>>, root: u32, root_path: PathBuf) -> Self {
        Tree {
            metric: Metric::default(),
            nodes,
            arena: arena.into(),
            table: table.into(),
            mark: None,
            trail: None,
            follows: false,
            known: vec![],
            counts: None,
            root,
            root_path,
            dir_ix: vec![],
            dirs: vec![],
            kids: Kids::default(),
            exts: vec![],
            ext_order: vec![],
            biggest: vec![],
            errors: 0,
            secs: 0.0,
            method: String::new(),
        }
    }

    pub fn name(&self, i: u32) -> &str {
        self.arena.get(self.nodes[i as usize].name)
    }
    pub fn is_dir(&self, i: u32) -> bool {
        self.nodes[i as usize].is_dir()
    }
    pub fn dir(&self, i: u32) -> Option<&DirAgg> {
        self.dirs.get(*self.dir_ix.get(i as usize)? as usize)
    }
    /// Inhalt eines Ordners, Größtes zuerst.
    pub fn kids(&self, i: u32) -> &[u32] {
        let Some(&d) = self.dir_ix.get(i as usize).filter(|&&d| d != NONE) else { return &[] };
        let a = &self.dirs[d as usize];
        let (from, len) = (a.kid_start as usize, a.kid_len as usize);
        assert!(from + len <= unsafe { &*self.kids.ids.get() }.len());
        let at = unsafe { (*self.kids.ids.get()).as_ptr().add(from) };
        if !self.kids.done[d as usize].load(Acquire) {
            let _one = self.kids.lock.lock().unwrap_or_else(|e| e.into_inner());
            if !self.kids.done[d as usize].load(Relaxed) {
                let list = unsafe { std::slice::from_raw_parts_mut(at.cast_mut(), len) };
                let mut keyed: Vec<(u64, u32)> = list.iter().map(|&k| (self.weight(k), k)).collect();
                keyed.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
                for (to, k) in list.iter_mut().zip(keyed) {
                    *to = k.1;
                }
                self.kids.done[d as usize].store(true, Release);
            }
        }
        unsafe { std::slice::from_raw_parts(at, len) }
    }
    pub fn size(&self, i: u32) -> u64 {
        self.dir(i).map_or_else(|| self.nodes[i as usize].size, |d| d.size)
    }
    pub fn alloc(&self, i: u32) -> u64 {
        self.dir(i).map_or_else(|| self.nodes[i as usize].alloc, |d| d.alloc)
    }
    /// Wert im gewählten Maßstab.
    pub fn weight(&self, i: u32) -> u64 {
        if self.metric == Metric::Alloc { self.alloc(i) } else { self.size(i) }
    }
    pub fn mtime(&self, i: u32) -> u32 {
        self.dir(i).map_or_else(|| self.nodes[i as usize].mtime, |d| d.mtime)
    }
    pub fn exists(&self, i: u32) -> bool {
        self.nodes.get(i as usize).is_some_and(|n| n.name != 0)
    }

    /// Namen vom Knoten hinauf bis unter die Wurzel.
    fn parts(&self, mut i: u32) -> Vec<&str> {
        let mut parts = Vec::new();
        while i != self.root && (i as usize) < self.nodes.len() && parts.len() < 4096 {
            parts.push(self.name(i));
            i = self.nodes[i as usize].parent;
        }
        parts
    }

    pub fn path_of(&self, i: u32) -> PathBuf {
        let mut p = self.root_path.clone();
        p.extend(self.parts(i).iter().rev());
        p
    }

    /// Hier hängt ein anderes Laufwerk, sein Inhalt fehlt in diesem Baum. Nicht bei
    /// Windows-Platten, dort heißt dasselbe Bit Verknüpfung.
    pub fn elsewhere(&self, i: u32) -> bool {
        (cfg!(not(windows)) || self.is_remote()) && self.is_dir(i) && self.nodes[i as usize].attrs & 0x400 != 0
    }

    /// Liegt auf einem Server, also nicht zum Öffnen oder Löschen.
    pub fn is_remote(&self) -> bool {
        self.counts.is_some()
    }

    /// Pfad zum Anzeigen: `C:\\Ordner` oder `NAS:/ordner`.
    pub fn label(&self, i: u32) -> String {
        if !self.is_remote() {
            return self.path_of(i).display().to_string();
        }
        let mut s = self.root_path.display().to_string();
        for p in self.parts(i).iter().rev() {
            if !s.ends_with('/') {
                s.push('/');
            }
            s += p;
        }
        s
    }

    pub fn is_under(&self, mut i: u32, anc: u32) -> bool {
        for _ in 0..4096 {
            if i == anc {
                return true;
            }
            if i == self.root || i as usize >= self.nodes.len() {
                return false;
            }
            i = self.nodes[i as usize].parent;
        }
        false
    }

    /// Alle erreichbaren Dateien, in Reihenfolge der MFT.
    pub fn all_files(&self) -> Vec<u32> {
        self.nodes
            .par_iter()
            .enumerate()
            .filter(|(_, n)| n.name != 0 && !n.is_dir() && self.dir(n.parent).is_some())
            .map(|(i, _)| i as u32)
            .collect()
    }

    /// Zum Ändern: Knoten, Namen und der Inhalt jedes Ordners in beliebiger Reihenfolge. Danach muss
    /// `finish` laufen.
    #[cfg(windows)]
    pub(crate) fn raw<'a>(&'a mut self) -> (&'a mut Vec<Node>, &'a Arena, impl Fn(u32) -> &'a [u32] + 'a) {
        let Tree { nodes, arena, dir_ix, dirs, kids, .. } = self;
        let (dir_ix, dirs, ids): (&[u32], &[DirAgg], &[u32]) = (dir_ix, dirs, kids.ids.get_mut());
        let inside = move |i: u32| match dir_ix.get(i as usize).and_then(|&d| dirs.get(d as usize)) {
            Some(d) => &ids[d.kid_start as usize..][..d.kid_len as usize],
            None => &[],
        };
        (nodes, arena, inside)
    }

    /// Ordner verknüpfen, Summen bilden, sortieren, Statistik. Darf beliebig oft neu laufen.
    pub fn finish(&mut self) {
        const CH: usize = 1 << 15;
        let t0 = std::time::Instant::now();
        let root = self.root;
        let by_alloc = self.metric == Metric::Alloc;
        let n = self.nodes.len();
        // Beim nächsten Mal erst freigeben, sonst liegt alles doppelt im Speicher
        self.dirs = vec![];
        let (mut dir_ix, mut kids) = (std::mem::take(&mut self.dir_ix), std::mem::take(&mut self.kids).ids.into_inner());
        renew(&mut dir_ix, n);
        let nodes = &self.nodes[..];

        // 1. Ordner durchnummerieren. Wer sie schon kennt, erspart den Gang durch alle Knoten.
        let is = |i: &u32| nodes.get(*i as usize).is_some_and(|n| n.name != 0 && n.is_dir());
        let dir_ids: Vec<u32> = match std::mem::take(&mut self.known) {
            k if k.is_empty() => {
                let per: Vec<Vec<u32>> = (0..n).into_par_iter().step_by(CH).map(|c| (c as u32..(c + CH).min(n) as u32).filter(is).collect()).collect();
                per.concat()
            }
            k => k.into_par_iter().with_min_len(4096).filter(is).collect(),
        };
        debug_assert!(dir_ids.windows(2).all(|w| w[0] < w[1]));
        let p = Ptr(dir_ix.as_mut_ptr());
        (0..n).into_par_iter().step_by(CH).for_each(|c| unsafe { std::ptr::write_bytes(p.at(c), 0xFF, CH.min(n - c)) }); // alles NONE
        unsafe { dir_ix.set_len(n) };
        dir_ids.par_iter().enumerate().with_min_len(4096).for_each(|(d, &i)| unsafe { *p.at(i as usize) = d as u32 });
        crate::prof("  ordner nummeriert", t0.elapsed());

        // 2. Wer reicht bis zur Wurzel? Der Rest (beschädigte MFT, Kreise) fällt raus. Jeder Thread
        // läuft so weit hinauf, bis die Antwort bekannt ist; doppelt ausgerechnet schadet nicht.
        const NEW: u32 = 0;
        const GOOD: u32 = 1;
        const DEAD: u32 = 2;
        let nd = dir_ids.len();
        let up: Vec<u32> = dir_ids.par_iter().with_min_len(4096).map(|&i| dir_ix.get(nodes[i as usize].parent as usize).copied().unwrap_or(NONE)).collect();
        let fate: Vec<AtomicU32> = (0..nd).into_par_iter().with_min_len(4096).map(|_| AtomicU32::new(NEW)).collect();
        if let Some(&r) = dir_ix.get(root as usize).filter(|&&r| r != NONE) {
            fate[r as usize].store(GOOD, Relaxed);
        }
        let dead: Vec<u32> = (0..nd as u32)
            .into_par_iter()
            .with_min_len(4096)
            .filter(|&start| {
                let (mut d, mut steps) = (start, 0);
                let end = loop {
                    let f = fate[d as usize].load(Relaxed);
                    if f != NEW {
                        break f;
                    }
                    d = up[d as usize];
                    steps += 1;
                    if d == NONE || steps > nd {
                        break DEAD; // kein Ordner darüber, oder im Kreis
                    }
                };
                let mut d = start;
                while d != NONE && fate[d as usize].load(Relaxed) == NEW {
                    fate[d as usize].store(end, Relaxed);
                    d = up[d as usize];
                }
                end == DEAD
            })
            .collect();
        for &d in &dead {
            dir_ix[dir_ids[d as usize] as usize] = NONE;
        }
        crate::prof("  tiefe", t0.elapsed());

        // 3. Jede Datei auf ihren Ordner buchen, Endungen und größte Dateien gleich mit
        let acc: Vec<Acc> = (0..nd).into_par_iter().with_min_len(4096).map(|_| Acc::default()).collect();
        let names = self.table.names();
        struct Part {
            ext: Vec<(u64, u64, u64)>,
            big: Vec<(u64, u32)>,
            /// (Ordner, Knoten) für Schritt 5: erspart einen weiteren Gang durch alle Knoten
            kids: Vec<(u32, u32)>,
        }
        let step = n.div_ceil(rayon::current_num_threads() * 4).max(CH);
        let parts: Vec<Part> = nodes
            .par_chunks(step)
            .enumerate()
            .map(|(c, ch)| {
                let mut p = Part { ext: vec![(0, 0, 0); names.len()], big: Vec::with_capacity(BIGGEST * 4), kids: Vec::with_capacity(ch.len()) };
                let mut floor = 0u64; // was kleiner ist, kommt sicher nicht unter die größten
                // Nachbarn in der MFT haben oft denselben Ordner: erst sammeln, dann einmal buchen
                let (mut cur, mut cd) = (NONE, NONE);
                let (mut s, mut a, mut f, mut k, mut m) = (0u64, 0u64, 0u32, 0u32, 0u32);
                let book = |d: u32, s: u64, a: u64, f: u32, k: u32, m: u32| {
                    if d == NONE {
                        return;
                    }
                    let t = &acc[d as usize];
                    t.kids.fetch_add(k, Relaxed);
                    if f > 0 {
                        t.size.fetch_add(s, Relaxed);
                        t.alloc.fetch_add(a, Relaxed);
                        t.files.fetch_add(f, Relaxed);
                        t.mtime.fetch_max(m, Relaxed);
                    }
                };
                for (j, x) in ch.iter().enumerate() {
                    let i = (c * step + j) as u32;
                    if x.name == 0 || i == root {
                        continue;
                    }
                    if x.parent != cur {
                        book(cd, s, a, f, k, m);
                        (s, a, f, k, m) = (0, 0, 0, 0, 0);
                        cur = x.parent;
                        cd = dir_ix.get(cur as usize).copied().unwrap_or(NONE);
                    }
                    if cd == NONE {
                        continue;
                    }
                    k += 1;
                    p.kids.push((cd, i));
                    if x.is_dir() {
                        acc[cd as usize].subs.fetch_add(1, Relaxed);
                        continue;
                    }
                    s = s.wrapping_add(x.size);
                    a = a.wrapping_add(x.alloc);
                    f += 1;
                    m = m.max(x.mtime);
                    if let Some(e) = p.ext.get_mut(x.ext as usize) {
                        e.0 = e.0.wrapping_add(x.size);
                        e.1 = e.1.wrapping_add(x.alloc);
                        e.2 += 1;
                    }
                    let w = if by_alloc { x.alloc } else { x.size };
                    if w >= floor {
                        p.big.push((w, i));
                        if p.big.len() == BIGGEST * 4 {
                            cut(&mut p.big);
                            floor = p.big.iter().map(|b| b.0).min().unwrap_or(0);
                        }
                    }
                }
                book(cd, s, a, f, k, m);
                p
            })
            .collect();
        crate::prof("  gebucht", t0.elapsed());

        // 4. Platz je Ordner festlegen, dann von unten nach oben summieren: Wer keine Unterordner
        // hat, gibt seine Summe nach oben. Der letzte Unterordner, der das tut, nimmt den Ordner mit.
        let sums: Vec<u32> = acc.par_chunks(4096).map(|c| c.iter().map(|a| a.kids.load(Relaxed)).sum()).collect();
        let mut total = 0u32;
        let mut starts = Vec::with_capacity(sums.len());
        for k in sums {
            starts.push(total);
            total += k;
        }
        (0..nd as u32).into_par_iter().with_min_len(1024).filter(|&d| fate[d as usize].load(Relaxed) == GOOD && acc[d as usize].subs.load(Relaxed) == 0).for_each(|mut d| loop {
            let (a, own) = (&acc[d as usize], &nodes[dir_ids[d as usize] as usize]);
            let (alloc, mtime) = (a.alloc.fetch_add(own.alloc, Relaxed) + own.alloc, a.mtime.fetch_max(own.mtime, Relaxed).max(own.mtime));
            if dir_ids[d as usize] == root {
                break;
            }
            d = up[d as usize];
            let p = &acc[d as usize];
            p.size.fetch_add(a.size.load(Relaxed), Relaxed);
            p.alloc.fetch_add(alloc, Relaxed);
            p.files.fetch_add(a.files.load(Relaxed), Relaxed);
            p.folders.fetch_add(a.folders.load(Relaxed) + 1, Relaxed);
            p.mtime.fetch_max(mtime, Relaxed);
            if p.ready.fetch_add(1, AcqRel) + 1 != p.subs.load(Relaxed) {
                break;
            }
        });
        let mut dirs = vec![DirAgg::default(); nd];
        dirs.par_chunks_mut(4096).zip(acc.par_chunks(4096)).zip(starts).for_each(|((ds, accs), mut at)| {
            for (d, a) in ds.iter_mut().zip(accs) {
                let kid_len = a.kids.swap(0, Relaxed); // danach: Schreibposition
                *d = DirAgg { size: a.size.load(Relaxed), alloc: a.alloc.load(Relaxed), files: a.files.load(Relaxed), folders: a.folders.load(Relaxed), mtime: a.mtime.load(Relaxed), kid_start: at, kid_len };
                at += kid_len;
            }
        });
        crate::prof("  summen", t0.elapsed());

        // 5. Kinder auf ihre Ordner verteilen
        renew(&mut kids, total as usize);
        let op = Ptr(kids.as_mut_ptr());
        parts.par_iter().for_each(|p| {
            for &(d, i) in &p.kids {
                let k = acc[d as usize].kids.fetch_add(1, Relaxed);
                assert!(k < dirs[d as usize].kid_len, "Kinder falsch gezählt"); // sonst fremder Speicher
                unsafe { op.at((dirs[d as usize].kid_start + k) as usize).write(i) };
            }
        });
        assert_eq!(parts.iter().map(|p| p.kids.len()).sum::<usize>(), total as usize);
        unsafe { kids.set_len(total as usize) };
        let done = (0..nd).into_par_iter().with_min_len(65536).map(|_| AtomicBool::new(false)).collect();
        crate::prof("  kinder verteilt", t0.elapsed());

        // 6. Teilergebnisse der Threads zusammenführen
        let mut exts: Vec<ExtStat> = names.into_iter().map(|name| ExtStat { name, ..Default::default() }).collect();
        let mut big = Vec::new();
        for p in &parts {
            for (e, x) in exts.iter_mut().zip(&p.ext) {
                e.size = e.size.wrapping_add(x.0);
                e.alloc = e.alloc.wrapping_add(x.1);
                e.files += x.2;
            }
            big.extend_from_slice(&p.big);
        }
        cut(&mut big);
        big.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        self.biggest = big.into_iter().map(|b| b.1).collect();
        self.exts = exts;
        self.known = dir_ids;
        self.dir_ix = dir_ix;
        self.dirs = dirs;
        self.kids = Kids { ids: UnsafeCell::new(kids), done, lock: Mutex::new(()) };
        if let Some(c) = &self.counts {
            for (&d, &(files, folders)) in self.dir_ix.iter().zip(c).filter(|(&d, _)| d != NONE) {
                let d = &mut self.dirs[d as usize];
                (d.files, d.folders) = (files, folders);
            }
        }
        self.sort_exts();
        // Hunderte MB Arbeitsspeicher zurückzugeben dauert: nicht darauf warten
        std::thread::spawn(move || drop((acc, parts, fate, up)));
        crate::prof("  fertig", t0.elapsed());
    }

    fn sort_exts(&mut self) {
        let e = &self.exts;
        let key = |i: u32| if self.metric == Metric::Alloc { e[i as usize].alloc } else { e[i as usize].size };
        let mut o: Vec<u32> = (0..e.len() as u32).filter(|&i| e[i as usize].files > 0).collect();
        o.sort_unstable_by(|&a, &b| key(b).cmp(&key(a)).then(a.cmp(&b)));
        self.ext_order = o;
    }

    /// Knoten aus dem Baum nehmen, nachdem er auf der Platte gelöscht wurde.
    pub fn remove(&mut self, id: u32) {
        if id == self.root || !self.exists(id) {
            return;
        }
        let (size, alloc, parent) = (self.size(id), self.alloc(id), self.nodes[id as usize].parent);
        let (files, folders) = self.dir(id).map_or((1, 0), |d| (d.files, d.folders + 1));
        let mut all = vec![id];
        let mut at = 0;
        while at < all.len() {
            let i = all[at];
            at += 1;
            if self.is_dir(i) {
                all.extend_from_slice(self.kids(i));
            } else {
                let n = self.nodes[i as usize];
                if let Some(e) = self.exts.get_mut(n.ext as usize) {
                    e.size = e.size.saturating_sub(n.size);
                    e.alloc = e.alloc.saturating_sub(n.alloc);
                    e.files = e.files.saturating_sub(1);
                }
            }
        }
        let slot = |t: &Tree, i: u32| t.dir_ix.get(i as usize).copied().filter(|&d| d != NONE);
        let mut p = parent;
        for _ in 0..4096 {
            let Some(d) = slot(self, p) else { break };
            let a = &mut self.dirs[d as usize];
            a.size = a.size.saturating_sub(size);
            a.alloc = a.alloc.saturating_sub(alloc);
            a.files = a.files.saturating_sub(files);
            a.folders = a.folders.saturating_sub(folders);
            if p == self.root {
                break;
            }
            p = self.nodes[p as usize].parent;
        }
        if let Some(d) = slot(self, parent) {
            let a = &mut self.dirs[d as usize];
            let list = &mut self.kids.ids.get_mut()[a.kid_start as usize..(a.kid_start + a.kid_len) as usize];
            if let Some(pos) = list.iter().position(|&k| k == id) {
                list.copy_within(pos + 1.., pos);
                a.kid_len -= 1;
            }
        }
        for i in all {
            self.nodes[i as usize] = Node::default();
            self.dir_ix[i as usize] = NONE;
        }
        let nodes = &self.nodes;
        self.biggest.retain(|&b| nodes[b as usize].name != 0);
        self.sort_exts();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::names::{ExtCache, NameWriter};

    fn build(list: &[(u32, u32, &str, bool, u64)]) -> Tree {
        let (arena, table) = (Arena::new(), ExtTable::default());
        let mut nodes = vec![Node::default(); 64];
        {
            let (mut w, mut c) = (NameWriter::new(&arena), ExtCache::new(&table, &arena));
            for &(id, parent, name, dir, size) in list {
                let s = w.push_str(name);
                nodes[id as usize] = Node { size, alloc: size * 2, parent, name: s.at, mtime: id, attrs: if dir { DIR } else { 0 }, ext: if dir { 0 } else { c.id(s) }, short: 0 };
            }
        }
        let mut t = Tree::new(nodes, arena, table, 5, "C:\\".into());
        t.finish();
        t
    }

    #[test]
    fn summen_waisen_kreise_loeschen() {
        let mut t = build(&[
            (5, 5, "C:", true, 0),
            (10, 5, "a", true, 0),
            (11, 10, "b", true, 0),
            (12, 11, "gross.bin", false, 500),
            (13, 10, "klein.TXT", false, 3),
            (14, 5, "mittel.bin", false, 100),
            (20, 63, "waise.bin", false, 9999),   // Ordner fehlt
            (21, 14, "in_datei.bin", false, 9999), // „Ordner“ ist eine Datei
            (30, 31, "kreis1", true, 0),
            (31, 30, "kreis2", true, 0),
            (32, 30, "kreis.bin", false, 9999),
        ]);
        let r = *t.dir(5).unwrap();
        assert_eq!((r.size, r.alloc, r.files, r.folders, r.mtime), (603, 1206, 3, 2, 14));
        assert_eq!(t.kids(5), &[10, 14]);
        assert_eq!(t.kids(10), &[11, 13]);
        assert_eq!(t.biggest, vec![12, 14, 13]);
        assert_eq!(t.path_of(12), ["C:\\", "a", "b", "gross.bin"].iter().collect::<PathBuf>());
        assert!(t.dir(30).is_none() && t.kids(30).is_empty());
        assert_eq!(t.all_files(), vec![12, 13, 14]);
        let bin = &t.exts[t.ext_order[0] as usize];
        assert_eq!((bin.name.as_str(), bin.size, bin.files), ("bin", 600, 2));

        // erneut rechnen ändert nichts
        t.finish();
        assert_eq!(t.size(5), 603);

        t.remove(11);
        let r = *t.dir(5).unwrap();
        assert_eq!((r.size, r.files, r.folders), (103, 2, 1));
        assert_eq!(t.kids(10), &[13]);
        assert_eq!(t.biggest, vec![14, 13]);
        assert!(!t.exists(12));
        t.finish();
        assert_eq!((t.size(5), t.dir(5).unwrap().files), (103, 2));
    }
}

//! Der Verzeichnisbaum: flache Tabellen statt Millionen einzelner Objekte.
//! Ein Knoten = ein MFT-Eintrag (32 Byte), Namen liegen hintereinander in der `Arena`.
use crate::names::{Arena, ExtTable};
use crate::nodes::Nodes;
use rayon::prelude::*;
use std::cell::UnsafeCell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicU8, Ordering::*};
use std::sync::Arc;

pub const NONE: u32 = u32::MAX;
/// Bits in `Node::tag`. `DIR` darf auch in Merkmalen von Windows stehen, die benutzen das Bit nicht.
pub const DIR: u32 = 1 << 31;
/// Verknüpfung, oder hier hängt ein anderes Laufwerk
pub const LINK: u32 = 1 << 30;
/// liegt ganz oder teilweise nur in der Cloud
pub const CLOUD: u32 = 1 << 29;
/// der Name ist nur der DOS-Kurzname
pub const SHORT: u32 = 1 << 28;
/// der Haupteintrag in der MFT ist gelesen
pub const READ: u32 = 1 << 27;
/// Ordner, den ein vorzeitig beendeter Scan nicht mehr gelesen hat
pub const UNREAD: u32 = 1 << 26;
/// irgendwo darin (oder er selbst) ist ein Ordner `UNREAD`
pub const PART: u32 = 1 << 25;
/// Ordner, den dieser Benutzer nicht (ganz) lesen darf
pub const LOCKED: u32 = 1 << 24;
/// Der Rest ist die Nummer der Endung.
pub const EXT: u32 = (1 << 24) - 1;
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
    /// `DIR`, `LINK`, … und die Nummer der Endung
    pub tag: u32,
}
const _: () = assert!(std::mem::size_of::<Node>() == 32); // davon gibt es Millionen

/// Was wiz von den Merkmalen braucht, die Windows zu einer Datei speichert.
#[inline]
pub fn flags(attrs: u32) -> u32 {
    let set = |any: u32, bit: u32| if attrs & any != 0 { bit } else { 0 };
    // CLOUD: OFFLINE, RECALL_ON_OPEN, RECALL_ON_DATA_ACCESS
    attrs & DIR | set(0x400, LINK) | set(0x1000 | 0x4_0000 | 0x40_0000, CLOUD)
}

impl Node {
    #[inline]
    pub fn is_dir(&self) -> bool {
        self.tag & DIR != 0
    }
    /// Index in `Tree::exts`, 0 bei Ordnern
    #[inline]
    pub fn ext(&self) -> u32 {
        self.tag & EXT
    }
    pub fn flags(&self) -> u32 {
        self.tag & (DIR | LINK | CLOUD)
    }
    /// Andere Datei, anderer Ort oder andere Größe? Beide Namen liegen in derselben Arena, aber an
    /// verschiedenen Stellen.
    pub fn differs(&self, o: &Node, arena: &Arena) -> bool {
        (self.name == 0) != (o.name == 0)
            || (self.size, self.alloc, self.parent, self.mtime, self.flags()) != (o.size, o.alloc, o.parent, o.mtime, o.flags())
            || self.name != 0 && arena.get(self.name) != arena.get(o.name)
    }
}

/// Summen eines Ordners samt allem darunter.
#[derive(Clone, Copy, Default, Debug)]
#[repr(C)] // siehe `Acc`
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
    pub nodes: Nodes,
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
    /// Statistik je Endung, Index = `Node::ext()`
    pub exts: Vec<ExtStat>,
    /// Endungen nach Größe, größte zuerst
    pub ext_order: Vec<u32>,
    /// größte Dateien, absteigend
    pub biggest: Vec<u32>,
    pub errors: u64,
    /// so viele Ordner fehlen, weil der Scan vorzeitig beendet wurde
    pub missing: u64,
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
    /// je Ordner `RAW`, `BUSY`, `TOP` oder `SORTED`
    state: Vec<AtomicU8>,
}
const RAW: u8 = 0;
const BUSY: u8 = 1;
/// das Größte steht vorn, der Rest noch irgendwie
const TOP: u8 = 2;
/// ab jetzt unveränderlich
const SORTED: u8 = 3;
// Vor `SORTED` darf einen Bereich nur der Thread anfassen, der ihn auf `BUSY` gestellt hat, auch zum
// Lesen. Alles andere braucht &mut.
unsafe impl Sync for Kids {}

/// Ein `DirAgg`, an dem alle Threads gleichzeitig rechnen. Am Ende wird die ganze Liste umgedeutet
/// statt kopiert, das spart bei Millionen Dateien gut 20 MB.
#[derive(Default)]
#[repr(C)]
struct Acc {
    size: AtomicU64,
    alloc: AtomicU64,
    files: AtomicU32,
    folders: AtomicU32,
    mtime: AtomicU32,
    /// erst die Zahl der Unterordner, am Ende der Anfang in `Kids`
    subs: AtomicU32,
    kids: AtomicU32,
    /// so viele Unterordner sind schon fertig summiert
    ready: AtomicU32,
}

fn settle(acc: Vec<Acc>) -> Vec<DirAgg> {
    use std::mem::{align_of, offset_of, size_of, ManuallyDrop};
    const {
        assert!(size_of::<Acc>() == size_of::<DirAgg>() && align_of::<Acc>() == align_of::<DirAgg>());
        assert!(offset_of!(Acc, size) == offset_of!(DirAgg, size) && offset_of!(Acc, alloc) == offset_of!(DirAgg, alloc));
        assert!(offset_of!(Acc, files) == offset_of!(DirAgg, files) && offset_of!(Acc, folders) == offset_of!(DirAgg, folders));
        assert!(offset_of!(Acc, mtime) == offset_of!(DirAgg, mtime));
        assert!(offset_of!(Acc, subs) == offset_of!(DirAgg, kid_start) && offset_of!(Acc, kids) == offset_of!(DirAgg, kid_len));
    }
    let mut acc = ManuallyDrop::new(acc);
    // Größe, Ausrichtung und jedes Feld stimmen überein, und Zahlen dürfen jeden Wert haben
    unsafe { Vec::from_raw_parts(acc.as_mut_ptr().cast(), acc.len(), acc.capacity()) }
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
const SPARE: usize = 1 << 16;

/// Auf die `BIGGEST` größten kürzen.
fn cut(big: &mut Vec<(u64, u32)>) {
    if big.len() > BIGGEST {
        big.select_nth_unstable_by(BIGGEST - 1, |a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        big.truncate(BIGGEST);
    }
}

impl Tree {
    pub fn new(nodes: impl Into<Nodes>, arena: impl Into<Arc<Arena>>, table: impl Into<Arc<ExtTable>>, root: u32, root_path: PathBuf) -> Self {
        Tree {
            metric: Metric::default(),
            nodes: nodes.into(),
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
            missing: 0,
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
    /// Der Scan wurde beendet, bevor dieser Ordner an der Reihe war.
    pub fn unread(&self, i: u32) -> bool {
        self.nodes[i as usize].tag & UNREAD != 0
    }
    pub fn locked(&self, i: u32) -> bool {
        self.nodes[i as usize].tag & LOCKED != 0
    }
    /// In Wirklichkeit liegt hier vielleicht mehr, als der Baum weiß.
    pub fn partly(&self, i: u32) -> bool {
        self.nodes[i as usize].tag & PART != 0
    }
    pub fn dir(&self, i: u32) -> Option<&DirAgg> {
        self.dirs.get(*self.dir_ix.get(i as usize)? as usize)
    }
    /// Inhalt eines Ordners, Größtes zuerst.
    pub fn kids(&self, i: u32) -> &[u32] {
        let Some(&d) = self.dir_ix.get(i as usize).filter(|&&d| d != NONE) else { return &[] };
        let (list, state) = self.slot(d);
        loop {
            match state.load(Acquire) {
                SORTED => return unsafe { &*list },
                now @ (RAW | TOP) if state.compare_exchange(now, BUSY, Acquire, Relaxed).is_ok() => {
                    let list = unsafe { &mut *list };
                    let mut keyed: Vec<(u64, u32)> = list.iter().map(|&k| (self.weight(k), k)).collect();
                    keyed.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
                    for (to, k) in list.iter_mut().zip(keyed) {
                        *to = k.1;
                    }
                    state.store(SORTED, Release);
                }
                _ => std::thread::yield_now(), // ein anderer ist gerade dabei
            }
        }
    }
    /// Das Erste aus `kids`, ohne dafür alles zu sortieren.
    pub fn heaviest(&self, i: u32) -> Option<u32> {
        let &d = self.dir_ix.get(i as usize).filter(|&&d| d != NONE)?;
        let (list, state) = self.slot(d);
        loop {
            match state.load(Acquire) {
                SORTED => return unsafe { &*list }.first().copied(),
                now @ (RAW | TOP) if state.compare_exchange(now, BUSY, Acquire, Relaxed).is_ok() => {
                    let list = unsafe { &mut *list };
                    if now == RAW {
                        let top = (0..list.len()).max_by_key(|&n| (self.weight(list[n]), std::cmp::Reverse(list[n])));
                        top.into_iter().for_each(|n| list.swap(0, n));
                    }
                    let top = list.first().copied();
                    state.store(TOP, Release);
                    return top;
                }
                _ => std::thread::yield_now(),
            }
        }
    }
    fn slot(&self, d: u32) -> (*mut [u32], &AtomicU8) {
        let a = &self.dirs[d as usize];
        let ids = unsafe { &*self.kids.ids.get() };
        assert!((a.kid_start + a.kid_len) as usize <= ids.len());
        let at = unsafe { ids.as_ptr().add(a.kid_start as usize) };
        (std::ptr::slice_from_raw_parts_mut(at.cast_mut(), a.kid_len as usize), &self.kids.state[d as usize])
    }
    /// Den Inhalt aller Ordner ab `least` Platz vorab sortieren, auf allen Kernen.
    pub fn sort_ahead(&self, from: u32, least: u64) {
        crate::pooled(|| self.sort_below(from, least));
    }
    fn sort_below(&self, from: u32, least: u64) {
        let kids = self.kids(from);
        let big = &kids[..kids.partition_point(|&k| self.weight(k) >= least.max(1))];
        big.par_iter().filter(|&&k| self.is_dir(k)).for_each(|&k| self.sort_below(k, least));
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
        (cfg!(not(windows)) || self.is_remote()) && self.is_dir(i) && self.nodes[i as usize].tag & LINK != 0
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

    /// Der Eintrag mit diesem Pfad, geschrieben wie bei `label`.
    pub fn find(&self, path: &str) -> Option<u32> {
        let cut = if cfg!(windows) && !self.is_remote() { '\\' } else { '/' };
        let below = path.strip_prefix(&self.label(self.root)).filter(|r| r.is_empty() || r.starts_with(cut) || self.label(self.root).ends_with(cut))?;
        below.split(cut).filter(|p| !p.is_empty()).try_fold(self.root, |i, name| self.kids(i).iter().copied().find(|&k| self.name(k) == name))
    }

    /// Dasselbe, aber unter Windows gilt auch ein anders geschriebener Name (`Fotos` statt `fotos`).
    pub fn find_any(&self, path: &str) -> Option<u32> {
        if cfg!(not(windows)) || self.is_remote() {
            return self.find(path);
        }
        let low = |s: &str| s.chars().flat_map(char::to_lowercase).collect::<Vec<_>>();
        let below = low(path).strip_prefix(&low(&self.label(self.root))[..])?.iter().collect::<String>();
        let same = |k: u32, name: &str| self.name(k).chars().flat_map(char::to_lowercase).eq(name.chars());
        below.split('\\').filter(|p| !p.is_empty()).try_fold(self.root, |i, name| self.kids(i).iter().copied().find(|&k| same(k, name)))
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
    pub(crate) fn raw<'a>(&'a mut self) -> (&'a mut Nodes, &'a Arena, impl Fn(u32) -> &'a [u32] + 'a) {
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
        // Manche Dateien tragen ein Datum in ferner Zukunft. Für die Ordner darüber zählt es nicht.
        let late = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(u32::MAX, |d| d.as_secs() as u32 + 86_400);
        struct Part {
            ext: Vec<(u64, u64, u64)>,
            big: Vec<(u64, u32)>,
            /// Für Schritt 5, erspart einen weiteren Gang durch alle Knoten: ein Ordner (`HEAD`), dann
            /// was darin liegt, dann der nächste Ordner …
            kids: Vec<u32>,
        }
        const HEAD: u32 = 1 << 31;
        assert!(n < HEAD as usize, "zu viele Dateien");
        let step = n.div_ceil(rayon::current_num_threads() * 4).max(CH);
        let parts: Vec<Part> = nodes
            .par_chunks(step)
            .enumerate()
            .map(|(c, ch)| {
                let mut p = Part { ext: vec![(0, 0, 0); names.len()], big: Vec::with_capacity(BIGGEST * 4), kids: Vec::with_capacity(ch.len() + ch.len() / 4) };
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
                        if cd != NONE {
                            p.kids.push(cd | HEAD);
                        }
                    }
                    if cd == NONE {
                        continue;
                    }
                    k += 1;
                    p.kids.push(i);
                    if x.is_dir() {
                        acc[cd as usize].subs.fetch_add(1, Relaxed);
                        continue;
                    }
                    s = s.wrapping_add(x.size);
                    a = a.wrapping_add(x.alloc);
                    f += 1;
                    m = if x.mtime > late { m } else { m.max(x.mtime) };
                    if let Some(e) = p.ext.get_mut(x.ext() as usize) {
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
            let when = if own.mtime > late { 0 } else { own.mtime };
            let (alloc, mtime) = (a.alloc.fetch_add(own.alloc, Relaxed) + own.alloc, a.mtime.fetch_max(when, Relaxed).max(when));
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
        let next = fate; // ab hier: wie viele Kinder schon an ihrem Platz sind
        acc.par_chunks(4096).zip(next.par_chunks(4096)).zip(starts).for_each(|((acc, next), mut at)| {
            for (a, n) in acc.iter().zip(next) {
                a.subs.store(at, Relaxed);
                n.store(0, Relaxed);
                at += a.kids.load(Relaxed);
            }
        });
        let dirs = settle(acc);
        crate::prof("  summen", t0.elapsed());

        // 5. Kinder auf ihre Ordner verteilen
        renew(&mut kids, total as usize);
        let op = Ptr(kids.as_mut_ptr());
        parts.par_iter().for_each(|p| {
            for group in p.kids.chunk_by(|_, b| b & HEAD == 0) {
                let (d, list) = ((group[0] & !HEAD) as usize, &group[1..]);
                let k = next[d].fetch_add(list.len() as u32, Relaxed);
                assert!(k + list.len() as u32 <= dirs[d].kid_len, "Kinder falsch gezählt"); // sonst fremder Speicher
                unsafe { std::ptr::copy_nonoverlapping(list.as_ptr(), op.at((dirs[d].kid_start + k) as usize), list.len()) };
            }
        });
        assert!(next.par_iter().zip(&dirs).with_min_len(4096).all(|(n, d)| n.load(Relaxed) == d.kid_len));
        unsafe { kids.set_len(total as usize) };
        let state = (0..nd).into_par_iter().with_min_len(65536).map(|_| AtomicU8::new(RAW)).collect();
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
        self.kids = Kids { ids: UnsafeCell::new(kids), state };
        if let Some(c) = &self.counts {
            for (&d, &(files, folders)) in self.dir_ix.iter().zip(c).filter(|(&d, _)| d != NONE) {
                let d = &mut self.dirs[d as usize];
                (d.files, d.folders) = (files, folders);
            }
        }
        self.sort_exts();
        // Hunderte MB Arbeitsspeicher zurückzugeben dauert: nicht darauf warten
        std::thread::spawn(move || drop((parts, next, up)));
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
                if let Some(&DirAgg { kid_start, kid_len, .. }) = self.dir(i) {
                    all.extend_from_slice(&self.kids.ids.get_mut()[kid_start as usize..][..kid_len as usize]);
                }
            } else {
                let n = self.nodes[i as usize];
                if let Some(e) = self.exts.get_mut(n.ext() as usize) {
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
            // was geschrumpft ist, steht nicht mehr am richtigen Platz
            *self.kids.state[d as usize].get_mut() = RAW;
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
        let half = self.partly(id);
        #[cfg(windows)]
        if let Some(t) = &mut self.trail {
            t.gone(&all);
        }
        #[cfg(windows)]
        if let Some(m) = &mut self.mark {
            m.gone(&all);
        }
        for i in all {
            self.missing -= self.unread(i) as u64;
            self.nodes[i as usize] = Node::default();
            self.dir_ix[i as usize] = NONE;
        }
        // Vielleicht war das der letzte ungelesene Ordner hier, dann stimmen die Größen darüber jetzt
        let mut p = parent;
        while half && !self.unread(p) {
            let Some(a) = slot(self, p).map(|d| self.dirs[d as usize]) else { break };
            let list = &self.kids.ids.get_mut()[a.kid_start as usize..][..a.kid_len as usize];
            if list.iter().any(|&k| self.nodes[k as usize].tag & PART != 0) {
                break;
            }
            self.nodes[p as usize].tag &= !PART;
            if p == self.root {
                break;
            }
            p = self.nodes[p as usize].parent;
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
                nodes[id as usize] = Node { size, alloc: size * 2, parent, name: s.at, mtime: id, tag: if dir { DIR } else { c.id(s) } };
            }
        }
        let mut t = Tree::new(nodes, arena, table, 5, "C:\\".into());
        t.finish();
        t
    }

    #[test]
    fn reihenfolge_nach_dem_loeschen() {
        let mut t = build(&[
            (5, 5, "C:", true, 0),
            (10, 5, "gross", true, 0),
            (11, 10, "viel.bin", false, 900),
            (12, 10, "rest.bin", false, 1),
            (20, 5, "mittel", true, 0),
            (21, 20, "b.bin", false, 300),
            (22, 20, "a.bin", false, 200),
            (23, 20, "c.bin", false, 300),
            (30, 5, "leer", true, 0),
        ]);
        assert_eq!((t.heaviest(20), t.heaviest(5), t.heaviest(30), t.heaviest(11)), (Some(21), Some(10), None, None));
        assert_eq!((t.kids(5), t.kids(20)), (&[10, 20, 30][..], &[21, 23, 22][..]));
        t.remove(11);
        assert_eq!((t.kids(5), t.heaviest(5), t.kids(10)), (&[20, 10, 30][..], Some(20), &[12][..]));
        t.remove(21);
        assert_eq!((t.heaviest(20), t.kids(20)), (Some(23), &[23, 22][..]));
        t.remove(20);
        assert_eq!((t.kids(5), t.dir(5).unwrap().size), (&[10, 30][..], 1));
    }

    /// Viele Kerne wollen gleichzeitig dasselbe sortiert haben.
    #[test]
    fn sortieren_auf_allen_kernen() {
        let names: Vec<String> = (0..60).map(|i| i.to_string()).collect();
        let list: Vec<(u32, u32, &str, bool, u64)> = std::iter::once((0, 0, "C:", true, 0))
            .chain((1..60).map(|i| (i, if i < 6 { 0 } else { i % 6 }, &*names[i as usize], i < 6, if i < 6 { 0 } else { (i as u64 * 7919) % 101 })))
            .collect();
        for _ in 0..200 {
            let mut t = build(&list);
            t.root = 0;
            t.finish();
            let t = &t;
            std::thread::scope(|s| {
                for n in 0..8 {
                    s.spawn(move || match n % 3 {
                        0 => t.sort_ahead(0, 0),
                        1 => (0..6).for_each(|i| assert!(t.heaviest(i).is_some())),
                        _ => (0..6).for_each(|i| assert!(t.kids(i).windows(2).all(|w| t.weight(w[0]) >= t.weight(w[1])))),
                    });
                }
            });
            assert!((0..6).all(|i| t.heaviest(i) == t.kids(i).first().copied()));
        }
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
        // ein Datum in ferner Zukunft reicht nicht nach oben
        t.nodes[13].mtime = u32::MAX;
        t.finish();
        assert_eq!((t.mtime(13), t.mtime(10)), (u32::MAX, 12));
        t.nodes[13].mtime = 13;
        t.finish();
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

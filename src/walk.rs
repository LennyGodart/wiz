//! Ordner für Ordner lesen: ohne Adminrechte, für einzelne Ordner, Netzlaufwerke, exFAT.
use crate::names::{space, Arena, ExtCache, ExtTable, NameWriter};
use crate::tree::{Node, Ptr, Tree, DIR, SPARE};
use crate::sys::{self, Edge};
use crate::Progress;
use rayon::prelude::*;
use std::collections::HashSet;
use std::path::{Path, MAIN_SEPARATOR};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::*};
use std::sync::Mutex;
use std::time::Instant;

/// Ein Eintrag aus der Liste eines Ordners.
pub struct Entry<'a> {
    pub name: &'a str,
    pub attrs: u32,
    pub size: u64,
    pub alloc: u64,
    /// Unix-Sekunden
    pub mtime: u32,
    /// Kennung einer Datei mit mehreren Namen, sonst 0 (nur Linux)
    pub twin: u64,
    /// Kennung, soweit verlangt (nur NTFS)
    pub id: u64,
}

/// Alle Einträge eines Scans hintereinander. Viele Threads schreiben gleichzeitig, jeder Ordner in
/// sein eigenes Stück am endgültigen Platz; belegt wird Speicher erst nach Bedarf.
pub(crate) struct Store {
    base: *mut Node,
    next: AtomicUsize,
    /// so viele Bytes sind belegt
    ready: AtomicUsize,
    grow: Mutex<()>,
}
unsafe impl Send for Store {}
unsafe impl Sync for Store {}

impl Store {
    const CAP: usize = 8 << 30;
    const STEP: usize = 4 << 20;

    fn new() -> Self {
        let base = space::reserve(Self::CAP).cast::<Node>();
        assert!(!base.is_null(), "kein Adressraum für Einträge");
        Store { base, next: AtomicUsize::new(0), ready: AtomicUsize::new(0), grow: Mutex::new(()) }
    }

    /// Hinten anhängen; liefert die Nummer des ersten.
    fn add(&self, items: &[Node]) -> u32 {
        let at = self.next.fetch_add(items.len(), Relaxed);
        let end = (at + items.len()) * size_of::<Node>();
        assert!(end <= Self::CAP, "zu viele Einträge");
        if end > self.ready.load(Acquire) {
            let _one = self.grow.lock().unwrap();
            let have = self.ready.load(Relaxed);
            if end > have {
                let want = end.next_multiple_of(Self::STEP);
                assert!(unsafe { space::commit(self.base.cast::<u8>().add(have), want - have) }, "Speicher voll");
                self.ready.store(want, Release);
            }
        }
        // dieses Stück gehört nur diesem Aufruf
        unsafe { std::ptr::copy_nonoverlapping(items.as_ptr(), self.base.add(at), items.len()) };
        at as u32
    }

    #[cfg(windows)]
    pub fn items(&mut self) -> &mut [Node] {
        unsafe { std::slice::from_raw_parts_mut(self.base, *self.next.get_mut()) }
    }

    /// Umziehen und dabei den alten Platz Stück für Stück freigeben: So liegt nie alles doppelt im Speicher.
    fn into_vec(mut self) -> Vec<Node> {
        const PART: usize = 1 << 15; // geht bei jeder Größe von `Node` auf ganze Seiten auf
        let n = *self.next.get_mut();
        let mut out = Vec::with_capacity(n + SPARE);
        let (from, to) = (Ptr(self.base), Ptr(out.as_mut_ptr()));
        (0..n).into_par_iter().step_by(PART).for_each(|at| unsafe {
            std::ptr::copy_nonoverlapping(from.at(at), to.at(at), PART.min(n - at));
            if at + PART <= n {
                space::empty(from.at(at).cast(), PART * size_of::<Node>());
            }
        });
        unsafe { out.set_len(n) };
        out
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        unsafe { space::release(self.base.cast(), Self::CAP) };
    }
}

/// Was alle Threads gemeinsam benutzen.
pub(crate) struct Shared<'a> {
    prog: &'a Progress,
    arena: &'a Arena,
    table: &'a ExtTable,
    pub store: Store,
    /// (Kennung, Platz) der gelesenen Unterordner, wenn verlangt
    pub dirs: Option<Mutex<Vec<(u64, u32)>>>,
    /// Unterordner, die sich nicht (ganz) lesen ließen
    pub errors: AtomicU64,
    /// Dateien mit mehreren Namen, die schon gezählt sind
    twins: Mutex<HashSet<u64>>,
    edges: sys::Edges,
}

impl<'a> Shared<'a> {
    /// `ids`: Kennungen der Ordner mitlesen
    pub fn new(root: &Path, prog: &'a Progress, arena: &'a Arena, table: &'a ExtTable, ids: bool) -> Self {
        Shared { prog, arena, table, store: Store::new(), dirs: ids.then(Mutex::default), errors: AtomicU64::new(0), twins: Mutex::default(), edges: sys::Edges::new(root) }
    }
}

pub fn scan(root: &Path, prog: &Progress, t0: Instant, method: String) -> Result<Tree, String> {
    let (arena, table) = (Arena::new(), ExtTable::default());
    // zuerst: was sich während des Lesens ändert, holt der nächste Scan
    #[cfg(windows)]
    let mut trail = crate::Trail::start(root);
    #[cfg(not(windows))]
    let trail: Option<crate::Trail> = None;
    let all = Shared::new(root, prog, &arena, &table, trail.is_some());
    let rs = root.to_string_lossy().into_owned();
    let own = if cfg!(windows) { 0 } else { sys::file_size(&rs).map_or(0, |x| x.1) };
    all.store.add(&[Node { alloc: own, name: NameWriter::new(&arena).push_str(&rs).at, attrs: DIR, ..Default::default() }]);
    let top = folder(&rs, 0, &all, None);
    prog.go_on()?;
    crate::prof("Ordner gelesen", t0.elapsed());
    #[cfg_attr(not(windows), allow(unused_variables))]
    let Shared { store, dirs, errors, .. } = all;
    #[cfg(windows)]
    if let (Some(t), Some(d)) = (&mut trail, dirs) {
        t.add(d.into_inner().unwrap());
    }
    let nodes = store.into_vec();
    crate::prof("zusammengesetzt", t0.elapsed());
    let mut t = Tree::new(nodes, arena, table, 0, root.to_path_buf());
    t.finish();
    t.trail = trail;
    t.errors = errors.into_inner() + !top.ok as u64;
    t.method = method;
    t.secs = t0.elapsed().as_secs_f64();
    Ok(t)
}

fn join(path: &str, name: &str) -> String {
    if path.ends_with(MAIN_SEPARATOR) { format!("{path}{name}") } else { format!("{path}{MAIN_SEPARATOR}{name}") }
}

/// Wo die Einträge eines gelesenen Ordners im `Store` liegen.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) struct Block {
    pub first: u32,
    pub len: u32,
    /// ließ sich ganz lesen
    pub ok: bool,
}

/// Einen Ordner und alles darunter lesen. `parent`: Nummer, die seine Einträge als Ordner bekommen.
/// `known`: Unterordner (Kennung, Name), die nicht noch einmal gelesen werden sollen.
pub(crate) fn folder(path: &str, parent: u32, all: &Shared, known: Option<&dyn Fn(u64, &str) -> bool>) -> Block {
    if all.prog.go_on().is_err() {
        return Block { first: 0, len: 0, ok: true };
    }
    let (arena, table) = (all.arena, all.table);
    thread_local! {
        // angefangene Namensblöcke je Thread wiederverwenden: (Nummer der Arena, Position, Ende)
        static SPOT: std::cell::Cell<(u64, usize, usize)> = const { std::cell::Cell::new((0, 0, 0)) };
        static ITEMS: std::cell::RefCell<Vec<Node>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let key = arena.id;
    let spot = SPOT.get();
    let mut w = if spot.0 == key { NameWriter::resume(arena, spot.1, spot.2) } else { NameWriter::new(arena) };
    let mut ec = ExtCache::small(table, arena);
    let mut dirs = Vec::new();
    let (block, room) = ITEMS.with_borrow_mut(|items| {
        items.clear();
        let ok = sys::list_dir(path, all.dirs.is_some(), |e| {
            let Entry { name, mut attrs, size, mut alloc, mtime, twin, id } = e;
            let dir = attrs & 0x10 != 0;
            let mut inside = dir;
            if dir && attrs & 0x400 != 0 {
                match all.edges.at(&join(path, name)) {
                    Edge::Into => attrs &= !0x400,
                    Edge::Show => (inside, alloc) = (false, 0),
                    Edge::Hide => return, // würde doppelt zählen oder im Kreis laufen
                }
            }
            if twin != 0 && !all.twins.lock().unwrap().insert(twin) {
                return; // zweiter Name einer schon gezählten Datei
            }
            let st = w.push_str(name);
            if inside && !known.is_some_and(|k| k(id, name)) {
                dirs.push((items.len() as u32, id, name.to_string()));
            }
            let (size, alloc, ext) = if dir { (0, alloc, 0) } else { (size, alloc, ec.id(st)) };
            items.push(Node { size, alloc, parent, name: st.at, mtime, attrs: attrs & !DIR | if dir { DIR } else { 0 }, ext, short: 0 });
        });
        (Block { first: all.store.add(items), len: items.len() as u32, ok }, items.iter().map(|n| n.alloc).sum())
    });
    let (p, e) = w.position();
    SPOT.set((key, p, e));
    all.prog.done.fetch_add(block.len as u64, Relaxed);
    all.prog.room.fetch_add(room, Relaxed);
    if let Some(d) = all.dirs.as_ref().filter(|_| !dirs.is_empty()) {
        d.lock().unwrap().extend(dirs.iter().map(|d| (d.1, block.first + d.0)));
    }
    dirs.into_par_iter().for_each(|(at, _, name)| {
        if !folder(&join(path, &name), block.first + at, all, None).ok {
            all.errors.fetch_add(1, Relaxed);
        }
    });
    block
}

#[cfg(all(test, not(windows)))]
mod tests {
    use crate::{scan, Progress};

    /// Hardlinks, Verknüpfungen, Ordner selbst: `du` muss auf das Byte dasselbe sagen.
    #[test]
    fn zaehlt_wie_du() {
        let d = std::env::temp_dir().join(format!("wiz-du-{}", std::process::id()));
        std::fs::create_dir_all(d.join("a/b")).unwrap();
        std::fs::write(d.join("a/eins"), vec![1u8; 100_000]).unwrap();
        std::fs::hard_link(d.join("a/eins"), d.join("a/b/zwei")).unwrap();
        std::os::unix::fs::symlink("/usr", d.join("a/verweis")).unwrap();
        for p in [d.to_str().unwrap(), "/usr"] {
            let out = std::process::Command::new("du").args(["-sxB1", p]).output().unwrap();
            let want: u64 = String::from_utf8_lossy(&out.stdout).split_whitespace().next().unwrap().parse().unwrap();
            let t = scan(p, &Progress::default()).unwrap();
            assert_eq!(t.alloc(t.root), want, "{p}");
        }
        std::fs::remove_dir_all(d).unwrap();
    }
}

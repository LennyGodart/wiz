//! Ordner für Ordner lesen: ohne Adminrechte, für einzelne Ordner, Netzlaufwerke, exFAT.
use crate::names::{Arena, ExtCache, ExtTable, NameWriter, Seen};
use crate::nodes::Store;
use crate::tree::{flags, Node, Tree, DIR, LOCKED, PART, UNREAD};
use crate::sys::{self, Edge};
use crate::Progress;
use rayon::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::path::{Path, MAIN_SEPARATOR};
use std::sync::atomic::{AtomicU64, Ordering::*};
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

/// Was alle Threads gemeinsam benutzen.
pub(crate) struct Shared<'a> {
    prog: &'a Progress,
    arena: &'a Arena,
    table: &'a ExtTable,
    seen: Seen,
    pub store: Store,
    /// (Kennung, Platz) der gelesenen Unterordner, wenn verlangt
    pub dirs: Option<Mutex<Vec<(u64, u32)>>>,
    /// (Kennung, Platz) der Unterordner, die sich nicht (ganz) lesen ließen
    pub shut: Mutex<Vec<(u64, u32)>>,
    /// Ordner, die nach `Progress::enough` nicht mehr an die Reihe kamen
    missed: Mutex<Vec<u32>>,
    /// (Platz, Datum) der Unterordner, für die im Ordner darüber noch ein altes stand
    pub dates: Mutex<Vec<(u32, u32)>>,
    /// Dateien mit mehreren Namen, die schon gezählt sind
    twins: Mutex<HashSet<u64>>,
    edges: sys::Edges,
}

impl<'a> Shared<'a> {
    /// `ids`: Kennungen der Ordner mitlesen
    pub fn new(root: &Path, prog: &'a Progress, arena: &'a Arena, table: &'a ExtTable, ids: bool) -> Self {
        Shared { prog, arena, table, seen: Seen::default(), store: Store::new(), dirs: ids.then(Mutex::default), shut: Mutex::default(), missed: Mutex::default(), dates: Mutex::default(), twins: Mutex::default(), edges: sys::Edges::new(root) }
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
    all.store.add(&[Node { alloc: own, name: NameWriter::new(&arena).push_str(&rs).at, tag: DIR, ..Default::default() }]);
    let top = crate::pooled(|| list(&rs, 0, &all, None, Sum::Top));
    clear();
    prog.go_on()?;
    if !top.ok && top.len == 0 {
        let how = if sys::is_admin() { "" } else if cfg!(windows) { ", das geht nur als Admin" } else { ", das geht nur mit sudo im Terminal" };
        return Err(format!("{rs} ist gesperrt{how}"));
    }
    crate::prof("Ordner gelesen", t0.elapsed());
    #[cfg_attr(not(windows), allow(unused_variables))]
    let Shared { store, dirs, shut, missed, dates, .. } = all;
    let shut = shut.into_inner().unwrap();
    let errors = shut.len() as u64 + !top.ok as u64;
    #[cfg(windows)]
    if let (Some(t), Some(d)) = (&mut trail, dirs) {
        t.add(d.into_inner().unwrap(), shut.iter().map(|s| s.0).collect());
    }
    let (mut nodes, missed) = (store.done(), missed.into_inner().unwrap());
    shut.iter().for_each(|s| nodes[s.1 as usize].tag |= LOCKED);
    dates.into_inner().unwrap().iter().for_each(|d| nodes[d.0 as usize].mtime = d.1);
    for &i in &missed {
        nodes[i as usize].tag |= UNREAD;
        let mut up = i;
        while nodes[up as usize].tag & PART == 0 {
            nodes[up as usize].tag |= PART;
            up = nodes[up as usize].parent;
        }
    }
    let mut t = Tree::new(nodes, arena, table, 0, root.to_path_buf());
    t.finish();
    t.missing = missed.len() as u64;
    // was fehlt, holt nur ein ganzer Scan
    t.trail = trail.filter(|_| missed.is_empty());
    t.errors = errors;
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
    /// Datum des Ordners selbst, 0 = unbekannt
    pub when: u32,
}

/// Wo mitgezählt wird, was ein Ordner belegt.
#[derive(Clone, Copy)]
enum Sum<'a> {
    #[cfg_attr(not(windows), allow(dead_code))]
    None,
    /// ganz oben: jeder Unterordner bekommt seine eigene Summe in `Progress::tops`
    Top,
    In(&'a AtomicU64),
}

/// Einen Ordner und alles darunter lesen. `parent`: Nummer, die seine Einträge als Ordner bekommen.
/// `known`: Unterordner (Kennung, Name), die nicht noch einmal gelesen werden sollen.
#[cfg(windows)]
pub(crate) fn folder(path: &str, parent: u32, all: &Shared, known: Option<&dyn Fn(u64, &str) -> bool>) -> Block {
    list(path, parent, all, known, Sum::None)
}

thread_local! {
    /// angefangene Namensblöcke je Thread wiederverwenden: (Nummer der Arena, Position, Ende)
    static SPOT: Cell<(u64, usize, usize)> = const { Cell::new((0, 0, 0)) };
    static ITEMS: RefCell<Vec<Node>> = const { RefCell::new(Vec::new()) };
}

/// Nach dem Lesen: Was jeder Thread dafür an Platz behalten hat, sind zusammen gut 20 MB.
pub(crate) fn clear() {
    rayon::broadcast(|_| {
        ITEMS.take();
        #[cfg(windows)]
        sys::clear();
    });
}

fn list(path: &str, parent: u32, all: &Shared, known: Option<&dyn Fn(u64, &str) -> bool>, sum: Sum) -> Block {
    let enough = all.prog.enough.load(Relaxed);
    if enough || all.prog.go_on().is_err() {
        if enough {
            all.missed.lock().unwrap().push(parent);
        }
        return Block { first: 0, len: 0, ok: true, when: 0 };
    }
    let (arena, table) = (all.arena, all.table);
    let key = arena.id;
    let spot = SPOT.get();
    let w = if spot.0 == key { NameWriter::resume(arena, spot.1, spot.2) } else { NameWriter::new(arena) };
    let mut w = w.sharing(&all.seen);
    let mut ec = ExtCache::small(table, arena);
    let mut dirs = Vec::new();
    let (block, room) = ITEMS.with_borrow_mut(|items| {
        items.clear();
        let (ok, when) = sys::list_dir(path, all.dirs.is_some(), |e| {
            let Entry { name, mut attrs, size, mut alloc, mtime, twin, id } = e;
            let dir = attrs & 0x10 != 0;
            let mut inside = dir;
            #[cfg(not(windows))]
            if dir && attrs & 0x400 == 0 && all.edges.again(&join(path, name)) {
                attrs |= 0x400;
            }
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
                dirs.push((items.len() as u32, id, name.to_string(), mtime));
            }
            let (size, alloc, ext) = if dir { (0, alloc, 0) } else { (size, alloc, ec.id(st)) };
            items.push(Node { size, alloc, parent, name: st.at, mtime, tag: flags(attrs & !DIR) | if dir { DIR } else { ext } });
        });
        (Block { first: all.store.add(items), len: items.len() as u32, ok, when }, items.iter().map(|n| n.alloc).sum())
    });
    let (p, e) = w.pause();
    SPOT.set((key, p, e));
    all.prog.done.fetch_add(block.len as u64, Relaxed);
    all.prog.room.fetch_add(room, Relaxed);
    if let Sum::In(n) = sum {
        n.fetch_add(room, Relaxed);
    }
    if let Some(d) = all.dirs.as_ref().filter(|_| !dirs.is_empty()) {
        d.lock().unwrap().extend(dirs.iter().map(|d| (d.1, block.first + d.0)));
    }
    let tops = matches!(sum, Sum::Top).then(|| all.prog.tops.get_or_init(|| dirs.iter().map(|d| (d.2.clone(), AtomicU64::new(0))).collect()));
    dirs.into_par_iter().enumerate().for_each(|(i, (at, id, name, listed))| {
        let sum = tops.and_then(|t| t.get(i)).map_or(sum, |t| Sum::In(&t.1));
        let b = list(&join(path, &name), block.first + at, all, None, sum);
        if !b.ok {
            all.shut.lock().unwrap().push((id, block.first + at));
        }
        if b.when > 0 && b.when != listed {
            all.dates.lock().unwrap().push((block.first + at, b.when));
        }
    });
    block
}

#[cfg(test)]
mod tests {
    use crate::{scan, Progress};
    use std::sync::atomic::Ordering::Relaxed;

    /// „Hier liegt nichts“ wäre gelogen.
    #[test]
    #[cfg(windows)]
    fn gesperrt_ist_nicht_leer() {
        use std::os::windows::fs::OpenOptionsExt;
        let d = std::env::temp_dir().join(format!("wiz-gesperrt-{}", std::process::id()));
        std::fs::create_dir_all(d.join("x")).unwrap();
        let held = std::fs::OpenOptions::new().access_mode(1).share_mode(0).custom_flags(0x0200_0000).open(&d).unwrap();
        let locked = scan(d.to_str().unwrap(), &Progress::default());
        drop(held);
        let free = scan(d.join("x").to_str().unwrap(), &Progress::default());
        std::fs::remove_dir_all(&d).unwrap();
        assert!(locked.is_err_and(|e| e.contains("gesperrt")));
        assert_eq!(free.unwrap().errors, 0, "leer ist nicht gesperrt");
    }

    /// Vorzeitig beendet: Was gelesen ist, stimmt. Was fehlt, ist als fehlend zu erkennen.
    #[test]
    fn vorzeitig_beendet() {
        let d = std::env::temp_dir().join(format!("wiz-halb-{}", std::process::id()));
        for i in 0..900 {
            let x = d.join(format!("{}/{}/{i}", i % 9, i % 30));
            std::fs::create_dir_all(&x).unwrap();
            std::fs::write(x.join("datei"), [1; 10]).unwrap();
        }
        let halfway = || {
            let prog = Progress::default();
            let t = std::thread::scope(|s| {
                s.spawn(|| {
                    while prog.done.load(Relaxed) < 60 {
                        std::hint::spin_loop();
                    }
                    prog.enough.store(true, Relaxed);
                });
                scan(d.to_str().unwrap(), &prog).unwrap()
            });
            (t, prog)
        };
        // auf einem ausgelasteten Rechner kommt das Beenden auch mal zu spät
        let (mut t, prog) = (0..50).map(|_| halfway()).find(|x| x.0.missing > 0).unwrap();
        let all = 0..t.nodes.len() as u32;
        let unread: Vec<u32> = all.clone().filter(|&i| t.unread(i)).collect();
        assert!(!unread.is_empty() && unread.len() as u64 == t.missing, "{} fehlen", unread.len());
        assert!(all.clone().filter(|&i| t.is_dir(i)).count() > 9);
        for i in all.filter(|&i| t.is_dir(i)) {
            let real = std::fs::read_dir(t.path_of(i)).unwrap().count();
            assert_eq!(t.kids(i).len(), if t.unread(i) { 0 } else { real }, "{}", t.label(i));
            assert_eq!(t.partly(i), unread.iter().any(|&u| t.is_under(u, i)), "{}", t.label(i));
        }
        // die Summen je oberstem Ordner sind dieselben wie im Baum
        let tops = prog.tops.get().unwrap();
        assert_eq!(tops.len(), 9);
        for &k in t.kids(t.root) {
            let own = t.nodes[k as usize].alloc; // zählt beim Ordner darüber mit
            assert_eq!(tops.iter().find(|x| x.0 == t.name(k)).unwrap().1.load(Relaxed), t.alloc(k) - own);
        }
        #[cfg(windows)]
        assert!(t.trail.is_none() && crate::changes(&t, &Progress::default()).unwrap().is_none());

        // alles Unvollständige gelöscht: Der Rest stimmt wieder
        while let Some(k) = t.kids(t.root).iter().copied().flat_map(|k| [t.kids(k), &[k]].concat()).find(|&k| t.partly(k)) {
            let left = (0..t.nodes.len() as u32).filter(|&i| t.unread(i) && !t.is_under(i, k)).count();
            t.remove(k);
            assert_eq!(t.missing as usize, left);
            assert_eq!(t.partly(t.root), t.missing > 0);
        }
        assert!(t.missing == 0 && (0..t.nodes.len() as u32).all(|i| !t.partly(i)));

        // ohne Abbruch fehlt nichts, auch wenn derselbe Fortschritt schon für einen kleineren Ordner lief
        let prog = Progress::default();
        scan(d.join("0/0/0").to_str().unwrap(), &prog).unwrap();
        assert!(scan(d.to_str().unwrap(), &prog).unwrap().missing == 0 && prog.tops.get().unwrap().len() != 9);
        let t = scan(d.to_str().unwrap(), &Progress::default()).unwrap();
        assert!(t.missing == 0 && !t.partly(t.root) && t.size(t.root) == 9000);
        std::fs::remove_dir_all(d).unwrap();
    }

    /// Hardlinks, Verknüpfungen, Ordner selbst: `du` muss auf das Byte dasselbe sagen.
    #[cfg(not(windows))]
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

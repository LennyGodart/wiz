//! Ordner für Ordner lesen: ohne Adminrechte, für einzelne Ordner, Netzlaufwerke, exFAT.
use crate::names::{Arena, ExtCache, ExtTable, NameWriter};
use crate::tree::{Node, Tree, DIR};
use crate::sys::{self, Edge};
use crate::Progress;
use rayon::prelude::*;
use std::collections::HashSet;
use std::path::{Path, MAIN_SEPARATOR};
use std::sync::atomic::Ordering::Relaxed;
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

/// Ein Unterordner.
pub(crate) struct Sub {
    /// Platz in `Folder::items`
    pub at: usize,
    /// Kennung bei NTFS
    #[cfg_attr(not(windows), allow(dead_code))]
    pub id: u64,
    /// None = schon bekannt und deshalb nicht noch einmal gelesen
    pub inside: Option<Folder>,
}

/// Inhalt eines gelesenen Ordners; `Node::parent` wird erst beim Zusammensetzen gefüllt.
#[derive(Default)]
pub(crate) struct Folder {
    pub items: Vec<Node>,
    pub subs: Vec<Sub>,
    /// ließ sich nicht (ganz) lesen
    pub bad: bool,
}

/// Was alle Threads gemeinsam benutzen.
pub(crate) struct Shared<'a> {
    prog: &'a Progress,
    arena: &'a Arena,
    table: &'a ExtTable,
    /// Kennungen der Ordner mitlesen
    ids: bool,
    /// Dateien mit mehreren Namen, die schon gezählt sind
    twins: Mutex<HashSet<u64>>,
    edges: sys::Edges,
}

impl<'a> Shared<'a> {
    pub fn new(root: &Path, prog: &'a Progress, arena: &'a Arena, table: &'a ExtTable, ids: bool) -> Self {
        Shared { prog, arena, table, ids, twins: Mutex::default(), edges: sys::Edges::new(root) }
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
    let top = folder(&rs, &all, None);
    prog.go_on()?;
    let own = if cfg!(windows) { 0 } else { sys::file_size(&rs).map_or(0, |x| x.1) };
    let mut nodes = vec![Node { alloc: own, name: NameWriter::new(&arena).push_str(&rs).at, attrs: DIR, ..Default::default() }];
    let (mut todo, mut errors) = (vec![(0u32, top)], 0);
    while let Some((parent, f)) = todo.pop() {
        let at = nodes.len() as u32;
        errors += f.bad as u64;
        nodes.extend(f.items.into_iter().map(|n| Node { parent, ..n }));
        for s in f.subs {
            let id = at + s.at as u32;
            #[cfg(windows)]
            if let Some(t) = &mut trail {
                t.add(s.id, id);
            }
            todo.extend(s.inside.map(|f| (id, f)));
        }
    }
    #[cfg(windows)]
    if let Some(t) = &mut trail {
        t.sort();
    }
    let mut t = Tree::new(nodes, arena, table, 0, root.to_path_buf());
    t.finish();
    t.trail = trail;
    t.errors = errors;
    t.method = method;
    t.secs = t0.elapsed().as_secs_f64();
    Ok(t)
}

fn join(path: &str, name: &str) -> String {
    if path.ends_with(MAIN_SEPARATOR) { format!("{path}{name}") } else { format!("{path}{MAIN_SEPARATOR}{name}") }
}

/// `known`: Unterordner (Kennung, Name), die nicht noch einmal gelesen werden sollen.
pub(crate) fn folder(path: &str, all: &Shared, known: Option<&dyn Fn(u64, &str) -> bool>) -> Folder {
    if all.prog.go_on().is_err() {
        return Folder::default();
    }
    let (arena, table) = (all.arena, all.table);
    thread_local! {
        // angefangene Namensblöcke je Thread wiederverwenden: (Nummer der Arena, Position, Ende)
        static SPOT: std::cell::Cell<(u64, usize, usize)> = const { std::cell::Cell::new((0, 0, 0)) };
    }
    let key = arena.id;
    let spot = SPOT.get();
    let mut w = if spot.0 == key { NameWriter::resume(arena, spot.1, spot.2) } else { NameWriter::new(arena) };
    let mut ec = ExtCache::small(table, arena);
    let (mut items, mut dirs) = (Vec::new(), Vec::new());
    let ok = sys::list_dir(path, all.ids, |e| {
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
        if inside {
            let read = !known.is_some_and(|k| k(id, name));
            dirs.push((items.len(), id, read.then(|| name.to_string())));
        }
        let (size, alloc, ext) = if dir { (0, alloc, 0) } else { (size, alloc, ec.id(st)) };
        items.push(Node { size, alloc, parent: 0, name: st.at, mtime, attrs: attrs & !DIR | if dir { DIR } else { 0 }, ext, short: 0 });
    });
    let (p, e) = w.position();
    SPOT.set((key, p, e));
    all.prog.done.fetch_add(items.len() as u64, Relaxed);
    all.prog.room.fetch_add(items.iter().map(|n| n.alloc).sum(), Relaxed);
    let subs = dirs.into_par_iter().map(|(at, id, name)| Sub { at, id, inside: name.map(|n| folder(&join(path, &n), all, None)) }).collect();
    Folder { items, subs, bad: !ok }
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

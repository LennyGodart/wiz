//! Ordner für Ordner lesen: ohne Adminrechte, für einzelne Ordner, Netzlaufwerke, exFAT.
use crate::names::{Arena, ExtCache, ExtTable, NameWriter};
use crate::tree::{Node, Tree, DIR};
use crate::sys::{self, Edge};
use crate::Progress;
use rayon::prelude::*;
use std::collections::HashSet;
use std::path::{Path, MAIN_SEPARATOR};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;
use std::time::Instant;

/// Inhalt eines gelesenen Ordners; `Node::parent` wird erst beim Zusammensetzen gefüllt.
struct Folder {
    items: Vec<Node>,
    /// (Platz in `items`, Inhalt)
    sub: Vec<(usize, Folder)>,
}

/// Was alle Threads gemeinsam benutzen.
struct Shared<'a> {
    prog: &'a Progress,
    errors: AtomicU64,
    arena: &'a Arena,
    table: &'a ExtTable,
    /// Dateien mit mehreren Namen, die schon gezählt sind
    twins: Mutex<HashSet<u64>>,
    edges: sys::Edges,
}

pub fn scan(root: &Path, prog: &Progress, t0: Instant, method: String) -> Result<Tree, String> {
    let (arena, table) = (Arena::new(), ExtTable::default());
    let all = Shared { prog, errors: AtomicU64::new(0), arena: &arena, table: &table, twins: Mutex::default(), edges: sys::Edges::new(root) };
    let rs = root.to_string_lossy().into_owned();
    let top = folder(&rs, &all);
    prog.go_on()?;
    let errors = all.errors.into_inner();
    let own = if cfg!(windows) { 0 } else { sys::file_size(&rs).map_or(0, |x| x.1) };
    let mut nodes = vec![Node { alloc: own, name: NameWriter::new(&arena).push_str(&rs).at, attrs: DIR, ..Default::default() }];
    let mut todo = vec![(0u32, top)];
    while let Some((parent, f)) = todo.pop() {
        let at = nodes.len() as u32;
        nodes.extend(f.items.into_iter().map(|n| Node { parent, ..n }));
        todo.extend(f.sub.into_iter().map(|(i, s)| (at + i as u32, s)));
    }
    let mut t = Tree::new(nodes, arena, table, 0, root.to_path_buf());
    t.finish();
    t.errors = errors;
    t.method = method;
    t.secs = t0.elapsed().as_secs_f64();
    Ok(t)
}

fn join(path: &str, name: &str) -> String {
    if path.ends_with(MAIN_SEPARATOR) { format!("{path}{name}") } else { format!("{path}{MAIN_SEPARATOR}{name}") }
}

fn folder(path: &str, all: &Shared) -> Folder {
    if all.prog.go_on().is_err() {
        return Folder { items: Vec::new(), sub: Vec::new() };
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
    let ok = sys::list_dir(path, |name, mut attrs, size, mut alloc, mtime, twin| {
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
            dirs.push((items.len(), name.to_string()));
        }
        let (size, alloc, ext) = if dir { (0, alloc, 0) } else { (size, alloc, ec.id(st)) };
        items.push(Node { size, alloc, parent: 0, name: st.at, mtime, attrs: attrs & !DIR | if dir { DIR } else { 0 }, ext, short: 0 });
    });
    let (p, e) = w.position();
    SPOT.set((key, p, e));
    if !ok {
        all.errors.fetch_add(1, Relaxed);
    }
    all.prog.done.fetch_add(items.len() as u64, Relaxed);
    let sub = dirs
        .into_par_iter()
        .map(|(i, name)| {
            (i, folder(&join(path, &name), all))
        })
        .collect();
    Folder { items, sub }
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

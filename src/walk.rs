//! Ordner für Ordner lesen: ohne Adminrechte, für einzelne Ordner, Netzlaufwerke, exFAT.
use crate::names::{Arena, ExtCache, ExtTable, NameWriter};
use crate::tree::{Node, Tree, DIR};
use crate::{ntfs, sys, Progress};
use rayon::prelude::*;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

/// Inhalt eines gelesenen Ordners; `Node::parent` wird erst beim Zusammensetzen gefüllt.
struct Folder {
    items: Vec<Node>,
    /// (Platz in `items`, Inhalt)
    sub: Vec<(usize, Folder)>,
}

pub fn scan(root: &Path, prog: &Progress, t0: Instant, method: String) -> Tree {
    let (arena, table, errors) = (Arena::new(), ExtTable::default(), AtomicU64::new(0));
    let rs = root.to_string_lossy().into_owned();
    let top = folder(&rs, prog, &errors, &arena, &table);
    let mut nodes = vec![Node { name: NameWriter::new(&arena).push_str(&rs).at, attrs: DIR, ..Default::default() }];
    let mut todo = vec![(0u32, top)];
    while let Some((parent, f)) = todo.pop() {
        let at = nodes.len() as u32;
        nodes.extend(f.items.into_iter().map(|n| Node { parent, ..n }));
        todo.extend(f.sub.into_iter().map(|(i, s)| (at + i as u32, s)));
    }
    let mut t = Tree::new(nodes, arena, table, 0, root.to_path_buf());
    t.finish();
    t.errors = errors.into_inner();
    t.method = method;
    t.secs = t0.elapsed().as_secs_f64();
    t
}

fn folder(path: &str, prog: &Progress, errors: &AtomicU64, arena: &Arena, table: &ExtTable) -> Folder {
    thread_local! {
        // angefangene Namensblöcke je Thread wiederverwenden: (Arena-Adresse, Position, Ende)
        static SPOT: std::cell::Cell<(usize, usize, usize)> = const { std::cell::Cell::new((0, 0, 0)) };
    }
    let key = arena as *const Arena as usize;
    let spot = SPOT.get();
    let mut w = if spot.0 == key { NameWriter::resume(arena, spot.1, spot.2) } else { NameWriter::new(arena) };
    let mut ec = ExtCache::small(table, arena);
    let (mut items, mut dirs) = (Vec::new(), Vec::new());
    let ok = sys::list_dir(path, |name, attrs, size, alloc, mtime| {
        let dir = attrs & 0x10 != 0;
        if dir && attrs & 0x400 != 0 {
            return; // Verknüpfung auf einen anderen Ordner: würde doppelt zählen oder im Kreis laufen
        }
        let st = w.push_str(name);
        if dir {
            dirs.push((items.len(), name.to_string()));
        }
        let (size, alloc, ext) = if dir { (0, 0, 0) } else { (size, alloc, ec.id(st)) };
        items.push(Node { size, alloc, parent: 0, name: st.at, mtime: ntfs::unix(mtime), attrs: attrs & !DIR | if dir { DIR } else { 0 }, ext, short: 0 });
    });
    let (p, e) = w.position();
    SPOT.set((key, p, e));
    if !ok {
        errors.fetch_add(1, Relaxed);
    }
    prog.done.fetch_add(items.len() as u64, Relaxed);
    let sub = dirs
        .into_par_iter()
        .map(|(i, name)| {
            let p = if path.ends_with('\\') { format!("{path}{name}") } else { format!("{path}\\{name}") };
            (i, folder(&p, prog, errors, arena, table))
        })
        .collect();
    Folder { items, sub }
}

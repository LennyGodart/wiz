//! Folder walk: works without admin. Parallel over subfolders, one NtQueryDirectoryFile batch per 256 KB.
use crate::{finish, sys, Node, Progress, Tree};
use rayon::prelude::*;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

struct Tmp {
    node: Node,
    kids: Vec<Tmp>,
}

pub fn scan(root: &Path, prog: &Progress, t0: Instant, method: String) -> Tree {
    let errors = AtomicU64::new(0);
    let rs = root.to_string_lossy().into_owned();
    let kids = scan_dir(&rs, prog, &errors);
    let mut nodes = vec![Node { name: rs.as_str().into(), parent: 0, is_dir: true, ..Node::empty() }];
    for k in kids {
        flatten(k, 0, &mut nodes);
    }
    finish(nodes, 0, root.to_path_buf(), errors.into_inner(), method, t0)
}

fn scan_dir(path: &str, prog: &Progress, errors: &AtomicU64) -> Vec<Tmp> {
    let mut out = Vec::new();
    let mut dirs = Vec::new();
    let ok = sys::list_dir(path, |name, attrs, size, alloc, mtime| {
        let is_dir = attrs & 0x10 != 0;
        if is_dir && attrs & 0x400 != 0 {
            return; // junction / dir symlink: skip, avoids double counting and loops
        }
        let (size, alloc) = if is_dir { (0, 0) } else { (size, alloc) };
        let node = Node { name: name.into(), size, alloc, mtime, attrs, is_dir, ..Node::empty() };
        if is_dir {
            dirs.push(node)
        } else {
            out.push(Tmp { node, kids: Vec::new() })
        }
    });
    if !ok {
        errors.fetch_add(1, Relaxed);
    }
    prog.done.fetch_add((out.len() + dirs.len()) as u64, Relaxed);
    let sub: Vec<Tmp> = dirs
        .into_par_iter()
        .map(|node| {
            let p = if path.ends_with('\\') { format!("{path}{}", node.name) } else { format!("{path}\\{}", node.name) };
            let kids = scan_dir(&p, prog, errors);
            Tmp { node, kids }
        })
        .collect();
    out.extend(sub);
    out
}

fn flatten(t: Tmp, parent: u32, nodes: &mut Vec<Node>) {
    let id = nodes.len() as u32;
    let mut n = t.node;
    n.parent = parent;
    nodes.push(n);
    for k in t.kids {
        flatten(k, id, nodes);
    }
}

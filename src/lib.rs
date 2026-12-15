pub mod mft;
pub mod sys;
pub mod walk;

use rayon::prelude::*;
use std::collections::HashMap;
use std::fmt::Write;
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::time::Instant;

pub const NONE: u32 = u32::MAX;

/// Phase timing to stderr when WIZ_PROFILE is set. elapsed is time since scan start.
pub fn prof(label: &str, elapsed: std::time::Duration) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *ON.get_or_init(|| std::env::var_os("WIZ_PROFILE").is_some()) {
        eprintln!("  {:>7.3}s  {label}", elapsed.as_secs_f64());
    }
}

/// One file or folder. All nodes live in one flat Vec; links are indices.
#[derive(Default)]
pub struct Node {
    pub name: Box<str>,
    /// NONE = unused slot
    pub parent: u32,
    /// biggest first (after `finish`)
    pub kids: Vec<u32>,
    pub size: u64,
    pub alloc: u64,
    /// FILETIME; for folders the newest in the subtree
    pub mtime: u64,
    pub attrs: u32,
    /// totals in subtree (folders only)
    pub files: u32,
    pub folders: u32,
    /// index into Tree::exts (files only)
    pub ext: u32,
    pub is_dir: bool,
}

impl Node {
    pub fn empty() -> Self {
        Node { parent: NONE, ..Default::default() }
    }
}

pub struct ExtStat {
    pub name: String,
    pub size: u64,
    pub alloc: u64,
    pub files: u64,
}

pub struct Tree {
    pub nodes: Vec<Node>,
    pub root: u32,
    pub root_path: PathBuf,
    /// biggest first
    pub exts: Vec<ExtStat>,
    /// biggest files, largest first (top 1000)
    pub biggest: Vec<u32>,
    pub errors: u64,
    pub secs: f64,
    /// "MFT" or why the folder walk was used
    pub method: String,
}

#[derive(Default)]
pub struct Progress {
    pub done: AtomicU64,
    /// 0 = unknown
    pub total: AtomicU64,
}

impl Tree {
    pub fn path_of(&self, mut i: u32) -> PathBuf {
        let mut parts = Vec::new();
        while i != self.root && i != NONE && parts.len() < 4096 {
            let n = &self.nodes[i as usize];
            parts.push(&*n.name);
            i = n.parent;
        }
        let mut p = self.root_path.clone();
        for s in parts.iter().rev() {
            p.push(s);
        }
        p
    }

    pub fn is_under(&self, mut i: u32, anc: u32) -> bool {
        for _ in 0..4096 {
            if i == anc {
                return true;
            }
            if i == self.root || i == NONE {
                return false;
            }
            i = self.nodes[i as usize].parent;
        }
        false
    }

    /// Every file in the tree (reachable from root).
    pub fn all_files(&self) -> Vec<u32> {
        let mut out = Vec::new();
        let mut st = vec![self.root];
        while let Some(i) = st.pop() {
            let n = &self.nodes[i as usize];
            if n.is_dir {
                st.extend_from_slice(&n.kids);
            } else {
                out.push(i);
            }
        }
        out
    }

    /// Drop a node (after it was deleted on disk): fix totals up the chain and extension stats.
    pub fn remove(&mut self, id: u32) {
        if id == self.root || id as usize >= self.nodes.len() || self.nodes[id as usize].parent == NONE {
            return;
        }
        let n = &self.nodes[id as usize];
        let (size, alloc, parent) = (n.size, n.alloc, n.parent);
        let (files, folders) = if n.is_dir { (n.files, n.folders + 1) } else { (1, 0) };
        let mut st = vec![id];
        while let Some(i) = st.pop() {
            let n = &self.nodes[i as usize];
            if n.is_dir {
                st.extend_from_slice(&n.kids);
            } else if let Some(e) = self.exts.get_mut(n.ext as usize) {
                e.size = e.size.saturating_sub(n.size);
                e.alloc = e.alloc.saturating_sub(n.alloc);
                e.files = e.files.saturating_sub(1);
            }
        }
        let biggest = std::mem::take(&mut self.biggest);
        self.biggest = biggest.into_iter().filter(|&b| !self.is_under(b, id)).collect();
        let mut p = parent;
        for _ in 0..4096 {
            let pn = &mut self.nodes[p as usize];
            pn.size = pn.size.saturating_sub(size);
            pn.alloc = pn.alloc.saturating_sub(alloc);
            pn.files = pn.files.saturating_sub(files);
            pn.folders = pn.folders.saturating_sub(folders);
            if p == self.root {
                break;
            }
            p = pn.parent;
        }
        self.nodes[parent as usize].kids.retain(|&k| k != id);
        self.nodes[id as usize].parent = NONE;
    }
}

/// Case-insensitive match: `*` and `?` wildcards if present, else substring.
pub fn name_matches(pat: &str, name: &str) -> bool {
    let (p, s) = (pat.as_bytes(), name.as_bytes());
    if !p.iter().any(|&c| c == b'*' || c == b'?') {
        return p.is_empty() || s.windows(p.len()).any(|w| w.eq_ignore_ascii_case(p));
    }
    // classic greedy glob with backtracking on the last '*'
    let (mut pi, mut si, mut star, mut mark) = (0, 0, None, 0);
    while si < s.len() {
        if pi < p.len() && (p[pi] == b'?' || p[pi].eq_ignore_ascii_case(&s[si])) {
            pi += 1;
            si += 1;
        } else if pi < p.len() && p[pi] == b'*' {
            star = Some(pi);
            mark = si;
            pi += 1;
        } else if let Some(st) = star {
            pi = st + 1;
            mark += 1;
            si = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

/// Link children, sum sizes bottom-up, sort, collect extension stats and biggest files.
pub fn finish(mut nodes: Vec<Node>, root: u32, root_path: PathBuf, errors: u64, method: String, t0: Instant) -> Tree {
    for n in nodes.iter_mut() {
        n.kids.clear();
    }
    for i in 0..nodes.len() as u32 {
        let p = nodes[i as usize].parent;
        if i == root || p == NONE || p as usize >= nodes.len() {
            continue;
        }
        let pn = &nodes[p as usize];
        if pn.is_dir && pn.parent != NONE {
            nodes[p as usize].kids.push(i);
        }
    }
    prof("link kids", t0.elapsed());
    // preorder from root; only reachable nodes count (orphans/cycles in a damaged MFT are dropped)
    let mut order = Vec::with_capacity(nodes.len());
    let mut stack = vec![root];
    while let Some(i) = stack.pop() {
        order.push(i);
        stack.extend_from_slice(&nodes[i as usize].kids);
    }
    prof("preorder", t0.elapsed());
    // extensions: hash each file's lowercased extension in parallel (FNV-1a 64), then one cheap
    // sequential pass maps hash -> id and sums the stats
    fn ext_of(name: &str) -> Option<&str> {
        match name.rsplit_once('.') {
            Some((stem, e)) if !stem.is_empty() && !e.is_empty() && e.len() <= 16 && !e.contains(' ') => Some(e),
            _ => None,
        }
    }
    let keys: Vec<u64> = order
        .par_iter()
        .map(|&i| match ext_of(&nodes[i as usize].name) {
            Some(e) => e.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b.to_ascii_lowercase() as u64).wrapping_mul(0x100_0000_01b3)),
            None => 0, // "(no extension)"
        })
        .collect();
    /// keys are already hashes: pass them straight through
    #[derive(Default)]
    struct Pass(u64);
    impl std::hash::Hasher for Pass {
        fn finish(&self) -> u64 {
            self.0
        }
        fn write(&mut self, bytes: &[u8]) {
            for &b in bytes {
                self.0 = self.0.rotate_left(8) ^ b as u64;
            }
        }
        fn write_u64(&mut self, x: u64) {
            self.0 = x;
        }
    }
    let mut ext_ids: HashMap<u64, u32, std::hash::BuildHasherDefault<Pass>> = HashMap::default();
    let mut exts: Vec<ExtStat> = Vec::new();
    for (j, &i) in order.iter().enumerate() {
        let n = &nodes[i as usize];
        if n.is_dir {
            continue;
        }
        let id = *ext_ids.entry(keys[j]).or_insert_with(|| {
            let name = ext_of(&n.name).map_or_else(|| "(no extension)".to_string(), |e| format!(".{}", e.to_ascii_lowercase()));
            exts.push(ExtStat { name, size: 0, alloc: 0, files: 0 });
            exts.len() as u32 - 1
        });
        let (size, alloc) = (n.size, n.alloc);
        let e = &mut exts[id as usize];
        e.size += size;
        e.alloc += alloc;
        e.files += 1;
        nodes[i as usize].ext = id;
    }
    prof("extensions", t0.elapsed());
    // bottom-up totals
    for &i in order.iter().rev() {
        if !nodes[i as usize].is_dir {
            continue;
        }
        let kids = std::mem::take(&mut nodes[i as usize].kids);
        let (mut size, mut alloc, mut files, mut folders, mut mtime) = (0u64, 0u64, 0u32, 0u32, nodes[i as usize].mtime);
        for &k in &kids {
            let c = &nodes[k as usize];
            size += c.size;
            alloc += c.alloc;
            mtime = mtime.max(c.mtime);
            if c.is_dir {
                files += c.files;
                folders += c.folders + 1;
            } else {
                files += 1;
            }
        }
        let mut kids = kids;
        kids.sort_unstable_by(|a, b| nodes[*b as usize].size.cmp(&nodes[*a as usize].size));
        let n = &mut nodes[i as usize];
        (n.size, n.alloc, n.files, n.folders, n.mtime, n.kids) = (size, alloc, files, folders, mtime, kids);
    }
    prof("totals+sort", t0.elapsed());
    // sort extensions biggest first, remap ids
    let mut idx: Vec<u32> = (0..exts.len() as u32).collect();
    idx.sort_unstable_by(|a, b| exts[*b as usize].size.cmp(&exts[*a as usize].size));
    let mut remap = vec![0u32; exts.len()];
    for (new, &old) in idx.iter().enumerate() {
        remap[old as usize] = new as u32;
    }
    let mut old: Vec<Option<ExtStat>> = exts.into_iter().map(Some).collect();
    let exts: Vec<ExtStat> = idx.iter().map(|&o| old[o as usize].take().unwrap()).collect();
    let mut files: Vec<u32> = Vec::new();
    for &i in &order {
        let n = &mut nodes[i as usize];
        if !n.is_dir {
            n.ext = remap[n.ext as usize];
            files.push(i);
        }
    }
    let keep = files.len().min(1000);
    if keep > 0 && keep < files.len() {
        files.select_nth_unstable_by(keep - 1, |a, b| nodes[*b as usize].size.cmp(&nodes[*a as usize].size));
        files.truncate(keep);
    }
    files.sort_unstable_by(|a, b| nodes[*b as usize].size.cmp(&nodes[*a as usize].size));
    prof("biggest", t0.elapsed());
    Tree { nodes, root, root_path, exts, biggest: files, errors, secs: t0.elapsed().as_secs_f64(), method }
}

/// Deep folder nesting + recursion: give rayon workers big stacks. Call once at startup.
pub fn init_pool() {
    rayon::ThreadPoolBuilder::new().stack_size(64 << 20).build_global().unwrap();
}

/// "C:" alone means "current dir on C:", user almost always means the root.
pub fn fix_drive(path: &str) -> PathBuf {
    let mut p = PathBuf::from(path.trim().trim_matches('"'));
    if p.as_os_str().len() == 2 && p.to_string_lossy().ends_with(':') {
        p.push("\\");
    }
    p
}

/// Whole NTFS drive + admin -> MFT read. Anything else -> folder walk.
pub fn scan_path(path: &str, prog: &Progress) -> Result<Tree, String> {
    let p = fix_drive(path);
    if !p.is_dir() {
        return Err(format!("not a directory: {}", p.display()));
    }
    let p = std::path::absolute(&p).map_err(|e| e.to_string())?;
    let t0 = Instant::now();
    let s = p.to_string_lossy().into_owned();
    let b = s.as_bytes();
    let note = if b.len() == 3 && b[1] == b':' && b[2] == b'\\' {
        if sys::is_admin() {
            match mft::scan(b[0] as char, &p, prog, t0) {
                Ok(t) => return Ok(t),
                Err(e) => format!("folder walk (MFT read failed: {e})"),
            }
        } else {
            "folder walk (run as admin for MFT speed)".into()
        }
    } else {
        "folder walk (MFT only for whole drives)".into()
    };
    prog.done.store(0, std::sync::atomic::Ordering::Relaxed);
    prog.total.store(0, std::sync::atomic::Ordering::Relaxed);
    Ok(walk::scan(&p, prog, t0, note))
}

pub fn human(b: u64) -> String {
    const U: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    let mut v = b as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 { format!("{b} B") } else { format!("{v:.1} {}", U[i]) }
}

fn print_tree(out: &mut String, t: &Tree, id: u32, indent: &str, depth: usize, max_depth: usize, k: usize) {
    if depth >= max_depth {
        return;
    }
    let n = &t.nodes[id as usize];
    for &c in n.kids.iter().take(k) {
        let cn = &t.nodes[c as usize];
        let pct = if n.size == 0 { 0.0 } else { cn.size as f64 * 100.0 / n.size as f64 };
        let bar = "#".repeat((pct / 5.0).round() as usize);
        let slash = if cn.is_dir { "\\" } else { "" };
        let _ = writeln!(out, "{indent}{:>10} {pct:5.1}% {bar:<20} {}{slash}", human(cn.size), cn.name);
        if cn.is_dir {
            print_tree(out, t, c, &format!("{indent}  "), depth + 1, max_depth, k);
        }
    }
    if n.kids.len() > k {
        let _ = writeln!(out, "{indent}{:>10} ... {} more", "", n.kids.len() - k);
    }
}

/// Scan + format as text. Shared by CLI and MCP.
pub fn report(path: &str, depth: usize, k: usize, nfiles: usize) -> Result<String, String> {
    let t = scan_path(path, &Progress::default())?;
    let r = &t.nodes[t.root as usize];
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{}  {}  {} files  {} folders  {:.2}s via {}  ({} unreadable)\n",
        t.root_path.display(), human(r.size), r.files, r.folders, t.secs, t.method, t.errors
    );
    print_tree(&mut out, &t, t.root, "", 0, depth, k);
    if nfiles > 0 {
        let _ = writeln!(out, "\nBiggest files:");
        for &i in t.biggest.iter().take(nfiles) {
            let _ = writeln!(out, "{:>10}  {}", human(t.nodes[i as usize].size), t.path_of(i).display());
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn walk_totals_exts_biggest() {
        let dir = std::env::temp_dir().join(format!("wiz-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("a/b")).unwrap();
        fs::create_dir_all(dir.join("empty")).unwrap();
        fs::write(dir.join("root.bin"), vec![0u8; 100]).unwrap();
        fs::write(dir.join("a/x.bin"), vec![0u8; 2000]).unwrap();
        fs::write(dir.join("a/b/y.TXT"), vec![0u8; 30]).unwrap();
        fs::write(dir.join("a/b/noext"), vec![0u8; 0]).unwrap();

        let t = scan_path(dir.to_str().unwrap(), &Progress::default()).unwrap();
        fs::remove_dir_all(&dir).unwrap();

        let r = &t.nodes[t.root as usize];
        assert_eq!((r.size, r.files, r.folders), (2130, 4, 3));
        assert_eq!(t.errors, 0);
        let a = &t.nodes[r.kids[0] as usize];
        assert_eq!((&*a.name, a.size, a.files, a.folders), ("a", 2030, 3, 1));
        assert!(t.path_of(r.kids[0]).ends_with("a"));
        let sizes: Vec<u64> = t.biggest.iter().map(|&i| t.nodes[i as usize].size).collect();
        assert_eq!(sizes, vec![2000, 100, 30, 0]);
        assert_eq!(t.exts[0].name, ".bin");
        assert_eq!((t.exts[0].size, t.exts[0].files), (2100, 2));
        assert!(t.exts.iter().any(|e| e.name == ".txt" && e.size == 30));
        assert!(t.exts.iter().any(|e| e.name == "(no extension)"));
        assert_eq!(human(1536), "1.5 KB");

        // remove "a" (2030 bytes, 3 files, folders a + a/b) and check totals + ext stats follow
        let mut t = t;
        let a_id = t.nodes[t.root as usize].kids[0];
        t.remove(a_id);
        let r = &t.nodes[t.root as usize];
        assert_eq!((r.size, r.files, r.folders), (100, 1, 1));
        assert_eq!(t.all_files().len(), 1);
        assert_eq!(t.exts.iter().find(|e| e.name == ".bin").map(|e| (e.size, e.files)), Some((100, 1)));
        assert_eq!(t.biggest.len(), 1);
    }

    #[test]
    fn glob() {
        assert!(name_matches("*.MP4", "clip.mp4"));
        assert!(name_matches("cl?p*", "clip.mp4"));
        assert!(!name_matches("*.mp4", "clip.mp3"));
        assert!(name_matches("lip", "Clip.mp4"));
        assert!(name_matches("", "x"));
        assert!(name_matches("a*b*c", "aXXbYYc"));
        assert!(!name_matches("a*b*c", "aXXbYY"));
    }
}

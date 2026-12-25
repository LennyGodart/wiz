//! Ganzes Laufwerk über die MFT (das Inhaltsverzeichnis von NTFS) lesen. Braucht Adminrechte.
//!
//! Vollscan: 1. Lage der MFT bestimmen, 2. alle Threads lesen und zerlegen gleichzeitig, jeder mit
//! mehreren Anfragen in der Luft, 3. `Tree::finish`. Nebenher holt ein Thread über das
//! Änderungsjournal, was Windows noch nicht auf die Platte geschrieben hat (`live`).
use crate::disk::{Buf, Device, Event, Lane};
use crate::live::{self, Live};
use crate::names::{Arena, ExtCache, ExtTable, NameWriter, Seen};
use crate::nodes::Nodes;
use crate::ntfs::{self, u32le, u64le, Geometry};
use crate::tree::{flags, Node, Ptr, Tree, DIR, READ, SHORT};
use crate::{prof, Progress};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::Mutex;
use std::time::Instant;

/// Nummer des Wurzelordners in jeder MFT.
pub const ROOT: u32 = 5;
/// $BadClus: Platzhalter für defekte Sektoren, behauptet so groß zu sein wie die ganze Platte.
pub const BAD: u32 = 8;
/// Messknöpfe über Umgebungsvariablen; die Vorgaben sind die gemessenen Bestwerte.
fn knob(name: &str, default: usize) -> usize {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

pub struct Volume {
    pub dev: Device,
    pub geo: Geometry,
    pub way: &'static str,
}

impl Volume {
    /// Möglichst direkt vom physischen Laufwerk (10–15 % schneller), sonst über das Volume.
    /// Bei BitLocker, Speicherplätzen und Spiegelungen passt der Bootsektor nicht: dann Volume.
    pub fn open(letter: char) -> Result<Self, String> {
        if knob("WIZ_WEG", 0) != 1 {
            if let Ok(v) = Self::physical(letter) {
                return Ok(v);
            }
        }
        let dev = Device::direct(&format!(r"\\.\{letter}:"), 0)?;
        let geo = ntfs::geometry(&dev.read(0, 4096)?)?;
        Ok(Volume { dev, geo, way: "Volume" })
    }

    fn physical(letter: char) -> Result<Self, String> {
        let q = Device::query(&format!(r"\\.\{letter}:"))?;
        let ev = Event::new()?;
        let mut o = [0u8; 256];
        // IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS
        q.ioctl(&ev, 0x0056_0000, &[], &mut o).map_err(|e| format!("Lage unbekannt ({e})"))?;
        if u32le(&o, 0) != 1 {
            return Err("Volume liegt auf mehreren Laufwerken".into());
        }
        let dev = Device::direct(&format!(r"\\.\PhysicalDrive{}", u32le(&o, 8)), u64le(&o, 16))?;
        let geo = ntfs::geometry(&dev.read(0, 4096)?)?;
        if Some(geo.serial as u32) != crate::sys::volume_serial(letter) {
            return Err("andere Seriennummer".into());
        }
        Ok(Volume { dev, geo, way: "Laufwerk" })
    }

    /// Eine Kopie der MFT als Datei (zum Testen ohne Adminrechte).
    pub fn image(path: &Path) -> Result<Self, String> {
        let dev = Device::direct(&path.to_string_lossy(), 0)?;
        Ok(Volume { dev, geo: Geometry { cluster: 4096, record: 1024, mft_lcn: 0, serial: 0, sector: 512 }, way: "Datei" })
    }

    /// Datenläufe von der Platte holen, mehrere gleichzeitig.
    pub fn read_runs(&self, runs: &[(u64, u64)], size: usize) -> Result<Vec<u8>, String> {
        const PART: usize = 256 << 10;
        // steht so auf der Platte und kann also auch Unsinn sein
        if size > 1 << 30 {
            return Err("MFT-Eintrag beschädigt".into());
        }
        let mut out = vec![0u8; size];
        let mut jobs = Vec::new(); // (Position, Ziel, Länge)
        let mut at = 0;
        for &(lcn, n) in runs {
            let want = (n.saturating_mul(self.geo.cluster)).min((size - at) as u64) as usize;
            if lcn != u64::MAX {
                jobs.extend((0..want).step_by(PART).map(|p| (lcn * self.geo.cluster + p as u64, at + p, PART.min(want - p))));
            }
            at += want;
        }
        let mut lane = Lane::new(&self.dev, jobs.len().clamp(1, 16), PART)?;
        let mut next = 0;
        loop {
            while lane.has_room() && next < jobs.len() {
                lane.start(jobs[next].0, jobs[next].2.next_multiple_of(4096), next)?;
                next += 1;
            }
            let Some((i, got, buf)) = lane.finish()? else { return Ok(out) };
            let (_, to, len) = jobs[i];
            if got < len {
                return Err("zu wenig gelesen".into());
            }
            out[to..to + len].copy_from_slice(&buf[..len]);
        }
    }
}

pub struct Layout {
    /// (Position auf dem Volume, Bytes), lückenlos in Reihenfolge der Einträge
    segs: Vec<(u64, u64)>,
    pub records: usize,
    /// ein Bit je Eintrag: benutzt?
    bitmap: Vec<u8>,
}

impl Layout {
    /// Wo liegt die MFT? Steht in ihrem eigenen ersten Eintrag; bei stark zerstückelter MFT
    /// zusätzlich in Fortsetzungs-Einträgen, auf die eine $ATTRIBUTE_LIST verweist.
    pub fn read(v: &Volume) -> Result<Self, String> {
        let (cl, rs) = (v.geo.cluster, v.geo.record);
        let load = |off: u64| -> Result<Buf, String> {
            // ungepuffert: Position muss auf 4096 liegen, ein Eintrag kann kleiner sein
            let start = off & !4095;
            let b = v.dev.read(start, (off - start) as usize + rs)?;
            let mut r = Buf::new(rs);
            r.copy_from_slice(&b[(off - start) as usize..]);
            if &r[..4] != b"FILE" || !ntfs::fixup(&mut r) {
                return Err("MFT-Eintrag beschädigt".into());
            }
            Ok(r)
        };
        let first = load(v.geo.mft_lcn * cl)?;
        let mut more: Vec<u64> = Vec::new();
        for (_, o, l) in ntfs::attrs(&first).filter(|a| a.0 == 0x20) {
            let list = if first[o + 8] == 0 {
                ntfs::resident(&first, o, l).ok_or("MFT-Liste beschädigt")?.to_vec()
            } else {
                v.read_runs(&ntfs::attr_runs(&first, o, l).ok_or("MFT-Liste beschädigt")?, u64le(&first, o + 0x30) as usize)?
            };
            for (t, named, r) in ntfs::attr_list(&list) {
                if (t == 0x80 || t == 0xB0) && !named && r != 0 && !more.contains(&r) {
                    more.push(r);
                }
            }
        }
        let (mut data, mut bits, mut bitmap) = (Vec::new(), Vec::new(), Vec::new());
        let (mut size, mut bits_size) = (0u64, 0u64);
        let mut queue = more.into_iter();
        let mut cur = first;
        loop {
            for (ty, o, l) in ntfs::attrs(&cur) {
                if (ty != 0x80 && ty != 0xB0) || cur[o + 9] != 0 {
                    continue;
                }
                if cur[o + 8] == 0 {
                    if ty == 0xB0 {
                        bitmap = ntfs::resident(&cur, o, l).unwrap_or_default().to_vec();
                    }
                    continue;
                }
                let vcn = u64le(&cur, o + 0x10);
                let runs = ntfs::attr_runs(&cur, o, l).ok_or("Datenläufe der MFT beschädigt")?;
                let (list, total) = if ty == 0x80 { (&mut data, &mut size) } else { (&mut bits, &mut bits_size) };
                if vcn == 0 {
                    *total = u64le(&cur, o + 0x30);
                }
                list.push((vcn, runs));
            }
            let Some(r) = queue.next() else { break };
            cur = load(locate(&data, r * rs as u64, cl).ok_or("Fortsetzung der MFT nicht gefunden")?)?;
        }
        data.sort_by_key(|x| x.0);
        let mut left = size;
        let mut segs = Vec::new();
        for &(lcn, n) in data.iter().flat_map(|d| &d.1) {
            let b = n.saturating_mul(cl).min(left);
            if lcn == u64::MAX {
                return Err("MFT mit Lücke".into());
            }
            if b > 0 {
                segs.push((lcn * cl, b));
            }
            left -= b;
        }
        if left > 0 || size == 0 || size / rs as u64 > u32::MAX as u64 {
            return Err("Lage der MFT unvollständig".into());
        }
        if !bits.is_empty() {
            bits.sort_by_key(|x| x.0);
            let runs: Vec<_> = bits.into_iter().flat_map(|b| b.1).collect();
            bitmap = v.read_runs(&runs, bits_size as usize)?;
        }
        Ok(Layout { segs, records: (size / rs as u64) as usize, bitmap })
    }

    /// Leseaufträge: (Position, erster Eintrag, Bytes). Überspringt Bereiche ohne benutzte Einträge.
    fn plan(&self, rs: u64, chunk: u64, grain: u64) -> Vec<(u64, u32, u32)> {
        let (mut out, mut done) = (Vec::new(), 0u64);
        let used = |byte: u64, len: u64| {
            let (a, b) = (byte / rs / 8, (byte + len).div_ceil(rs * 8));
            self.bitmap.get(a as usize..b as usize).is_none_or(|s| s.iter().any(|&x| x != 0))
        };
        for &(off, len) in &self.segs {
            let mut p = 0;
            while p < len {
                let g = grain.min(len - p);
                if used(done + p, g) {
                    let rec = ((done + p) / rs) as u32;
                    match out.last_mut() {
                        Some((o, r, l)) if *o + *l as u64 == off + p && *r as u64 + *l as u64 / rs == rec as u64 && *l as u64 + g <= chunk => *l += g as u32,
                        _ => out.push((off + p, rec, g as u32)),
                    }
                }
                p += g;
            }
            done += len;
        }
        out
    }
}

/// Position im MFT-Datenstrom -> Position auf dem Volume.
fn locate(data: &[(u64, Vec<(u64, u64)>)], pos: u64, cluster: u64) -> Option<u64> {
    for (vcn, runs) in data {
        let mut at = vcn * cluster;
        for &(lcn, n) in runs {
            if lcn != u64::MAX && (at..at + n * cluster).contains(&pos) {
                return Some(lcn * cluster + pos - at);
            }
            at += n * cluster;
        }
    }
    None
}

/// Teil einer Datei, der nicht in ihren Haupteintrag passte.
struct Rest {
    rec: u32,
    base: u32,
    name: Option<(u32, u32, u32)>, // (Eltern, Name, Endung)
    short: bool,
    size: Option<u64>,
    alloc: u64,
}

fn read_all(v: &Volume, lay: &Layout, arena: &Arena, table: &ExtTable, prog: &Progress, t0: Instant) -> Result<(Nodes, Vec<u32>), String> {
    let rs = v.geo.record;
    let chunk = (knob("WIZ_BLOCK_KB", 512) as u64) << 10;
    let threads = knob("WIZ_THREADS", std::thread::available_parallelism().map_or(8, |n| n.get()));
    let depth = knob("WIZ_TIEFE", (48usize).div_ceil(threads).max(2));
    let plan = lay.plan(rs as u64, chunk, (knob("WIZ_KORN_KB", 8) as u64) << 10);
    prog.total.store(plan.iter().map(|p| p.2 as u64).sum::<u64>() / rs as u64, Relaxed);
    prof(&format!("{} Einträge, {} Aufträge, {} MB, {threads} Threads x {depth}, Weg: {}", lay.records, plan.len(), plan.iter().map(|p| p.2 as u64).sum::<u64>() >> 20, v.way), t0.elapsed());

    let mut nodes = Nodes::empty(lay.records);
    let out = Ptr(nodes.as_mut_ptr());
    let (next, twins) = (AtomicUsize::new(0), Seen::default());
    let rests = Mutex::new(Vec::<Rest>::new());
    let known = Mutex::new(Vec::<(u32, Vec<u32>)>::new()); // Ordner je Auftrag
    let fail = Mutex::new(None::<String>);
    let work = || -> Result<(), String> {
        let mut lane = Lane::new(&v.dev, depth, chunk as usize)?;
        let (mut w, mut ec) = (NameWriter::new(arena).sharing(&twins), ExtCache::new(table, arena));
        let (mut rest, mut seen) = (Vec::new(), Vec::new());
        loop {
            while lane.has_room() {
                let i = next.fetch_add(1, Relaxed);
                let Some(&(off, _, len)) = plan.get(i) else { break };
                lane.start(off, (len as usize).next_multiple_of(4096), i)?;
            }
            let Some((i, got, buf)) = lane.finish()? else { break };
            prog.go_on()?;
            let (_, first, len) = plan[i];
            if got < len as usize {
                return Err("zu wenig gelesen".into());
            }
            let mut dirs = Vec::new();
            for (j, rec) in buf[..len as usize].chunks_exact_mut(rs).enumerate() {
                if &rec[..4] != b"FILE" || !ntfs::fixup(rec) {
                    continue;
                }
                let Some(p) = ntfs::parse(rec) else { continue };
                let name = p.name.map(|(parent, s, l)| {
                    let st = w.push_utf16(&rec[s..s + l]);
                    (parent as u32, st.at, if p.is_dir { 0 } else { ec.id(st) })
                });
                let id = first + j as u32;
                if p.base != 0 {
                    rest.push(Rest { rec: id, base: p.base as u32, name, short: p.short, size: p.size, alloc: p.alloc });
                    continue;
                }
                if p.is_dir {
                    dirs.push(id);
                }
                let (parent, name, ext) = name.unwrap_or_default();
                let node = Node {
                    size: if p.is_dir { 0 } else { p.size.unwrap_or(0) },
                    alloc: if id == BAD { 0 } else { p.alloc },
                    parent,
                    name,
                    mtime: p.mtime,
                    tag: flags(p.attrs) | READ | if p.short { SHORT } else { 0 } | if p.is_dir { DIR } else { ext },
                };
                // jeder Auftrag deckt eigene Einträge ab, also schreibt hier nur ein Thread
                unsafe { out.at(id as usize).write(node) };
            }
            seen.push((first, dirs));
            prog.done.fetch_add(len as u64 / rs as u64, Relaxed);
        }
        rests.lock().unwrap().append(&mut rest);
        known.lock().unwrap().append(&mut seen);
        Ok(())
    };
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                if let Err(e) = work() {
                    next.store(usize::MAX / 2, Relaxed); // die anderen hören auch auf
                    *fail.lock().unwrap() = Some(e);
                }
            });
        }
    });
    if let Some(e) = fail.into_inner().unwrap() {
        return Err(e);
    }
    prof("gelesen und zerlegt", t0.elapsed());

    let mut rests = rests.into_inner().unwrap();
    rests.sort_unstable_by_key(|r| r.rec);
    for r in rests {
        let Some(n) = nodes.get_mut(r.base as usize) else { continue };
        if n.tag & READ == 0 {
            continue; // Haupteintrag fehlt: sonst entstünde eine Datei, die es nicht gibt
        }
        n.alloc += r.alloc;
        if let Some(s) = r.size.filter(|_| !n.is_dir()) {
            n.size = s;
        }
        if let Some((parent, name, ext)) = r.name.filter(|_| n.name == 0 || n.tag & SHORT != 0 && !r.short) {
            (n.parent, n.name) = (parent, name);
            n.tag = n.flags() | READ | if r.short { SHORT } else { 0 } | if n.is_dir() { 0 } else { ext };
        }
    }
    let mut known = known.into_inner().unwrap();
    known.sort_unstable_by_key(|k| k.0);
    let known = known.iter().flat_map(|k| &k.1).copied().collect();
    prof("Fortsetzungen", t0.elapsed());
    Ok((nodes, known))
}

pub fn scan(letter: char, root_path: &Path, prog: &Progress, t0: Instant) -> Result<Tree, String> {
    let (arena, table) = (Arena::new(), ExtTable::default());
    let opened = std::sync::OnceLock::<Volume>::new();
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let (nodes, fresh) = std::thread::scope(|s| {
        let fresh = s.spawn(|| {
            let mut live = Live::open(letter)?; // dauert, deshalb gleichzeitig mit dem Laufwerk
            prof("  Journal offen", t0.elapsed());
            rx.into_iter().next();
            let v = opened.get().ok_or("Laufwerk nicht offen")?;
            let ups = live.pull(v, &[], &arena, &table)?;
            prof(&format!("  Journal: {} Einträge aktuell geholt", ups.len()), t0.elapsed());
            Ok::<_, String>((live, ups))
        });
        let nodes = (|| {
            let v = Volume::open(letter)?;
            prof("Laufwerk offen", t0.elapsed());
            let v = opened.get_or_init(|| v);
            drop(tx);
            let lay = Layout::read(v)?;
            read_all(v, &lay, &arena, &table, prog, t0)
        })();
        (nodes, fresh.join().unwrap_or(Err("abgestürzt".into())))
    });
    let (mut nodes, mut known) = nodes?;
    let v = opened.get().ok_or("Laufwerk nicht offen")?;
    let (mut note, mut mark) = ("", None);
    match fresh.and_then(|(mut live, ups)| {
        live::apply(&mut nodes, &mut known, ups);
        let ups = live.pull(v, &nodes, &arena, &table)?; // was sich während des Lesens geändert hat
        Ok((live, ups))
    }) {
        Ok((live, ups)) => {
            mark = Some(live.mark);
            prof(&format!("{} Änderungen während des Scans", ups.len()), t0.elapsed());
            live::apply(&mut nodes, &mut known, ups);
        }
        Err(e) => {
            prof(&format!("ohne Journal: {e}"), t0.elapsed());
            note = ", ohne Journal";
        }
    }
    if !nodes.get(ROOT as usize).is_some_and(Node::is_dir) {
        return Err("kein Wurzelordner in der MFT".into());
    }
    let mut t = Tree::new(nodes, arena, table, ROOT, root_path.to_path_buf());
    t.known = known;
    t.finish();
    t.mark = mark;
    t.method = format!("MFT über {}{note}", v.way);
    t.secs = t0.elapsed().as_secs_f64();
    prof("Baum fertig", t0.elapsed());
    Ok(t)
}

/// Aktuelle Einträge, noch nicht eingetragen.
pub struct News {
    ups: Vec<(u32, Node)>,
    mark: live::Mark,
    /// so viele unterscheiden sich wirklich
    count: usize,
    t0: Instant,
}

/// Nur holen, was sich seit `old` geändert hat. Windows führt darüber lückenlos Buch; die Einträge
/// der betroffenen Dateien werden frisch gelesen.
pub fn look(letter: char, old: &Tree, t0: Instant) -> Result<News, String> {
    let mark = old.mark.as_ref().ok_or("kein Stand im Änderungsjournal")?;
    if old.arena.crowded() {
        return Err("Namensspeicher voll".into());
    }
    let mut live = Live::resume(letter, mark)?;
    let ups = live.pull(&Volume::open(letter)?, &old.nodes, &old.arena, &old.table)?;
    prof(&format!("  Journal: {} Einträge aktuell geholt", ups.len()), t0.elapsed());
    let count = ups.iter().filter(|(i, n)| old.nodes.get(*i as usize).copied().unwrap_or_default().differs(n, &old.arena)).count();
    Ok(News { ups, mark: live.mark, count, t0 })
}

/// Eintragen, Summen neu rechnen.
pub fn apply(t: &mut Tree, News { ups, mark, count, t0 }: News) {
    live::apply(&mut t.nodes, &mut t.known, ups);
    t.finish();
    t.mark = Some(mark);
    t.follows = true;
    t.method = format!("Änderungen seit dem letzten Scan: {count}");
    t.secs = t0.elapsed().as_secs_f64();
    prof("Baum fertig", t0.elapsed());
}

/// Eine MFT-Kopie auswerten (Entwicklung).
pub fn scan_image(path: &Path, prog: &Progress) -> Result<Tree, String> {
    let t0 = Instant::now();
    let v = Volume::image(path)?;
    let size = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    let lay = Layout { segs: vec![(0, size)], records: (size / 1024) as usize, bitmap: Vec::new() };
    let (arena, table) = (Arena::new(), ExtTable::default());
    let (nodes, known) = read_all(&v, &lay, &arena, &table, prog, t0)?;
    let mut t = Tree::new(nodes, arena, table, ROOT, "C:\\".into());
    t.known = known;
    t.finish();
    t.method = "MFT-Kopie".into();
    t.secs = t0.elapsed().as_secs_f64();
    prof("Baum fertig", t0.elapsed());
    Ok(t)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::names::{ExtCache, NameWriter};
    use std::collections::BTreeMap;

    /// Viele Runden Änderungen im selben Baum: Er muss immer so aussehen wie ein ganz neuer.
    #[test]
    fn eintragen_wie_neu_gebaut() {
        type Disk = BTreeMap<u32, (u32, String, bool, u64)>;
        fn node(id: u32, disk: &Disk, w: &mut NameWriter, c: &mut ExtCache) -> Node {
            let Some((parent, name, dir, size)) = disk.get(&id) else { return Node::default() };
            let s = w.push_str(name);
            Node { size: *size, alloc: size * 2, parent: *parent, name: s.at, mtime: id, tag: if *dir { DIR } else { c.id(s) } }
        }
        fn show(t: &Tree) -> Vec<(String, u64, u64, usize)> {
            let mut v: Vec<_> = (0..t.nodes.len() as u32).filter(|&i| t.dir(t.nodes[i as usize].parent).is_some() && t.exists(i)).map(|i| (t.label(i), t.size(i), t.alloc(i), t.kids(i).len())).collect();
            v.sort();
            v
        }
        fn exts(t: &Tree) -> Vec<(String, u64, u64)> {
            let mut v: Vec<_> = t.exts.iter().filter(|e| e.files > 0).map(|e| (e.name.clone(), e.size, e.files)).collect();
            v.sort();
            v
        }
        let fresh = |disk: &Disk| {
            let (arena, table) = (Arena::new(), ExtTable::default());
            let mut nodes = Vec::new();
            {
                let (mut w, mut c) = (NameWriter::new(&arena), ExtCache::new(&table, &arena));
                for id in 0..=*disk.keys().last().unwrap() {
                    nodes.push(node(id, disk, &mut w, &mut c));
                }
            }
            let mut t = Tree::new(nodes, arena, table, ROOT, "C:\\".into());
            t.finish();
            t
        };
        let mut disk: Disk = [(ROOT, (ROOT, "C:".into(), true, 0))].into();
        // eigene Zufallszahlen: jeder Lauf ist derselbe
        let mut seed = 7u32;
        let mut dice = |n: u32| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) % n
        };
        let mut t = fresh(&disk);
        for round in 0..60u32 {
            let mut touched = std::collections::BTreeSet::new();
            for _ in 0..40 {
                let id = 6 + dice(100 + round * 20);
                let dirs: Vec<u32> = disk.iter().filter(|d| d.1 .2).map(|d| *d.0).collect();
                let parent = dirs[dice(dirs.len() as u32) as usize];
                if disk.get(&id).is_some_and(|d| d.2) && dice(12) > 0 {
                    continue;
                }
                touched.insert(id);
                if dice(3) == 0 {
                    disk.remove(&id); // auch ein Ordner samt Inhalt: der hängt dann in der Luft
                } else {
                    let dir = dice(4) == 0;
                    disk.insert(id, (parent, format!("{round}-{id}.{}", ["txt", "mp4", "iso"][dice(3) as usize]), dir, if dir { 0 } else { dice(9000) as u64 }));
                }
            }
            let ups: Vec<(u32, Node)> = {
                let (mut w, mut c) = (NameWriter::new(&t.arena), ExtCache::new(&t.table, &t.arena));
                touched.iter().map(|&id| (id, node(id, &disk, &mut w, &mut c))).collect()
            };
            apply(&mut t, News { count: ups.len(), ups, mark: Default::default(), t0: Instant::now() });
            let want = fresh(&disk);
            assert_eq!(show(&t), show(&want), "Runde {round}");
            assert_eq!(exts(&t), exts(&want), "Runde {round}");
            assert!(t.known.windows(2).all(|w| w[0] < w[1]) && t.mark.is_some());
        }
        assert!(t.dir(ROOT).unwrap().files > 50);

        // Ein Ordner kommt in den Papierkorb: Windows meldet nur ihn, sein Inhalt muss trotzdem wieder da sein
        let dir = t.known.iter().copied().filter(|&i| i != ROOT && t.dir(i).is_some()).max_by_key(|&i| t.dir(i).unwrap().files).unwrap();
        assert!(t.dir(dir).unwrap().files > 1);
        t.remove(dir);
        let bin = disk.iter().find(|(&i, d)| d.2 && i != dir && t.exists(i)).map_or(ROOT, |d| *d.0);
        disk.insert(dir, (bin, "$RWIZ".into(), true, 0));
        let ids = t.mark.as_mut().unwrap().due(&[], 0);
        let ups: Vec<(u32, Node)> = {
            let (mut w, mut c) = (NameWriter::new(&t.arena), ExtCache::new(&t.table, &t.arena));
            ids.iter().filter(|&&i| i != ROOT && disk.contains_key(&i)).map(|&id| (id, node(id, &disk, &mut w, &mut c))).collect()
        };
        apply(&mut t, News { count: ups.len(), ups, mark: Default::default(), t0: Instant::now() });
        let want = fresh(&disk);
        assert_eq!(show(&t), show(&want));
        assert_eq!(exts(&t), exts(&want));
    }

    /// Eine MFT als Bytes. `attrs` je Eintrag: fertige Attribute, nach Typ sortiert.
    fn record(base: u32, dir: bool, attrs: &[Vec<u8>]) -> Vec<u8> {
        let mut r = vec![0u8; 0x38];
        r[..4].copy_from_slice(b"FILE");
        (r[4], r[6], r[0x14]) = (0x30, 3, 0x38);
        r[0x16] = 1 | (dir as u8) << 1;
        r[0x20..0x24].copy_from_slice(&base.to_le_bytes());
        r[0x26] = 1; // Folgenummer, gehört nicht zur Nummer
        attrs.iter().for_each(|a| r.extend(a));
        r.extend([0xFF; 4]);
        assert!(r.len() <= 1022, "passt nicht in einen Eintrag");
        r.resize(1024, 0);
        // die letzten 2 Bytes jedes 512er-Blocks gegen die Prüfzahl tauschen
        (r[0x30], r[0x31]) = (0xAB, 0xCD);
        for i in 1..3 {
            let end = i * 512 - 2;
            (r[0x30 + i * 2], r[0x31 + i * 2]) = (r[end], r[end + 1]);
            (r[end], r[end + 1]) = (0xAB, 0xCD);
        }
        r
    }

    /// Attribut, dessen Inhalt gleich dabeisteht.
    fn inside(ty: u32, named: bool, v: &[u8]) -> Vec<u8> {
        let at = if named { 0x20 } else { 0x18 };
        let mut a = vec![0u8; at];
        a[..4].copy_from_slice(&ty.to_le_bytes());
        a[9] = named as u8 * 4;
        a[0x10..0x14].copy_from_slice(&(v.len() as u32).to_le_bytes());
        a[0x14] = at as u8;
        a.extend(v);
        a.resize(a.len().next_multiple_of(8), 0);
        let len = a.len() as u32;
        a[4..8].copy_from_slice(&len.to_le_bytes());
        a
    }

    /// Attribut, dessen Inhalt woanders auf der Platte liegt: `runs` ab Cluster `vcn` der Datei.
    fn outside(ty: u32, named: bool, vcn: u64, (size, alloc): (u64, u64), packed: Option<u64>, runs: &[(u64, u64)]) -> Vec<u8> {
        let mut a = vec![0u8; if packed.is_some() { 0x48 } else { 0x40 }];
        a[..4].copy_from_slice(&ty.to_le_bytes());
        (a[8], a[9], a[0x20]) = (1, named as u8 * 4, a.len() as u8);
        a[0x10..0x18].copy_from_slice(&vcn.to_le_bytes());
        a[0x28..0x30].copy_from_slice(&alloc.to_le_bytes());
        a[0x30..0x38].copy_from_slice(&size.to_le_bytes());
        if let Some(p) = packed {
            a[0x0C] = 1;
            a[0x40..0x48].copy_from_slice(&p.to_le_bytes());
        }
        let mut last = 0i64;
        for &(lcn, n) in runs {
            a.push(0x44);
            a.extend((n as u32).to_le_bytes());
            a.extend(((lcn as i64 - last) as i32).to_le_bytes());
            last = lcn as i64;
        }
        a.push(0);
        a.resize(a.len().next_multiple_of(8), 0);
        let len = a.len() as u32;
        a[4..8].copy_from_slice(&len.to_le_bytes());
        a
    }

    fn named(parent: u32, kind: u8, name: &str) -> Vec<u8> {
        let mut v = vec![0u8; 0x42];
        v[..4].copy_from_slice(&parent.to_le_bytes());
        v[6] = 3;
        let text: Vec<u16> = name.encode_utf16().collect();
        (v[0x40], v[0x41]) = (text.len() as u8, kind);
        v.extend(text.iter().flat_map(|x| x.to_le_bytes()));
        inside(0x30, false, &v)
    }

    fn basics(mtime: u32, attrs: u32) -> Vec<u8> {
        let mut v = [0u8; 0x30];
        v[8..16].copy_from_slice(&((mtime as u64 + 11_644_473_600) * 10_000_000).to_le_bytes());
        v[0x20..0x24].copy_from_slice(&attrs.to_le_bytes());
        inside(0x10, false, &v)
    }

    fn dice() -> impl FnMut(u32) -> u32 {
        let mut seed = 99u32;
        move |n| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) % n
        }
    }

    /// Eintrag 0 beschreibt die MFT selbst. Hier liegt sie zerstückelt, und ein Teil ihrer Lage
    /// steht in Eintrag 24. Dazu kommt die Karte der benutzten Einträge.
    fn disk(mut recs: Vec<Vec<u8>>, used: &[bool]) -> Vec<u8> {
        const PIECE: usize = 256; // Einträge je Stück
        const CLUSTERS: u64 = PIECE as u64 / 4;
        recs.resize(recs.len().next_multiple_of(PIECE), vec![0; 1024]);
        let pieces = recs.len() / PIECE;
        // das erste Stück liegt vorn, danach abwechselnd von hinten und vorn, mit Lücken dazwischen
        let place = |i: usize| (if i == 0 { 0 } else if i % 2 == 0 { i } else { 2 * pieces - i }) as u64 * 2 * CLUSTERS;
        let runs: Vec<(u64, u64)> = (0..pieces).map(|i| (place(i), CLUSTERS)).collect();
        let bits: Vec<u8> = (0..recs.len().div_ceil(8)).map(|b| (0..8).filter(|k| used.get(b * 8 + k) == Some(&true)).map(|k| 1 << k).sum()).collect();
        let bits_at = 2 * pieces as u64 * 2 * CLUSTERS;
        let size = recs.len() as u64 * 1024;
        let cut = pieces / 2;
        let entry = |ty: u32, rec: u64| {
            let mut e = vec![0u8; 0x20];
            e[..4].copy_from_slice(&ty.to_le_bytes());
            e[4] = 0x20;
            e[0x10..0x18].copy_from_slice(&(rec | 7 << 48).to_le_bytes());
            e
        };
        let list = [entry(0x10, 0), entry(0x80, 0), entry(0x80, 24), entry(0xB0, 0)].concat();
        let map = outside(0xB0, false, 0, (bits.len() as u64, bits.len().next_multiple_of(4096) as u64), None, &[(bits_at, bits.len().div_ceil(4096) as u64)]);
        recs[0] = record(0, false, &[basics(1, 6), inside(0x20, false, &list), named(ROOT, 3, "$MFT"), outside(0x80, false, 0, (size, size), None, &runs[..cut]), map]);
        recs[24] = record(0, false, &[outside(0x80, false, cut as u64 * CLUSTERS, (0, 0), None, &runs[cut..])]);
        let mut out = vec![0x5Au8; (bits_at as usize + bits.len().div_ceil(4096)) * 4096];
        for (i, r) in recs.iter().enumerate() {
            let at = place(i / PIECE) as usize * 4096 + i % PIECE * 1024;
            out[at..at + 1024].copy_from_slice(r);
        }
        out[bits_at as usize * 4096..][..bits.len()].copy_from_slice(&bits);
        out
    }

    fn read(bytes: &[u8], tag: &str) -> Result<Tree, String> {
        let file = std::env::temp_dir().join(format!("wiz-mft-{tag}-{}", std::process::id()));
        std::fs::write(&file, bytes).unwrap();
        let r = (|| {
            let v = Volume::image(&file)?;
            let (arena, table) = (Arena::new(), ExtTable::default());
            let (nodes, known) = read_all(&v, &Layout::read(&v)?, &arena, &table, &Progress::default(), Instant::now())?;
            let mut t = Tree::new(nodes, arena, table, ROOT, "C:\\".into());
            t.known = known;
            t.finish();
            Ok(t)
        })();
        std::fs::remove_file(&file).unwrap();
        r
    }

    /// Eine ganze erfundene Platte durch denselben Weg wie eine echte: Jede Datei muss mit Pfad,
    /// Größe, Platz, Datum und Merkmalen genau so herauskommen.
    #[test]
    fn erfundene_platte() {
        use crate::tree::{CLOUD, LINK};
        let mut dice = dice();
        const N: u32 = 9000;
        let mut recs: Vec<Vec<u8>> = vec![vec![0; 1024]; N as usize];
        let mut used = vec![false; N as usize];
        used[..32].fill(true);
        recs[ROOT as usize] = record(0, true, &[basics(5, 6), named(ROOT, 3, ".")]);
        // $BadClus tut so, als wäre es so groß wie die Platte
        recs[BAD as usize] = record(0, false, &[basics(5, 6), named(ROOT, 3, "$BadClus"), outside(0x80, true, 0, (1 << 40, 1 << 40), None, &[])]);
        type Want = (u64, u64, u32, u32); // Größe, Platz, Datum, Merkmale
        let mut want: BTreeMap<u32, (u32, String, bool, Want)> = [(ROOT, (ROOT, "C:".into(), true, (0, 0, 5, 0)))].into();
        want.insert(BAD, (ROOT, "$BadClus".into(), false, (0, 0, 5, 0)));
        want.insert(0, (ROOT, "$MFT".into(), false, (0, 0, 1, 0)));
        let mut dirs = vec![ROOT];
        let mut id = 32;
        while id + 3 < N {
            if dice(40) == 0 {
                id += 1 + dice(90); // unbenutzt, manchmal steht noch die gelöschte Datei darin
                if id < N && dice(2) == 0 {
                    let mut r = record(0, false, &[basics(9, 0x20), named(ROOT, 1, "gelöscht.txt")]);
                    r[0x16] = 0;
                    recs[id as usize] = r;
                    id += 1;
                }
                continue;
            }
            let parent = dirs[dice(dirs.len() as u32) as usize];
            let dir = dice(4) == 0;
            let name = match dice(6) {
                0 => "index.js".to_owned(),
                1 => format!("Übung {id} 🎄.pdf"),
                2 => "x".repeat(200) + &format!("{id}.tar.gz"),
                3 => format!("ohne Endung {id}"),
                _ => format!("datei-{id}.{}", ["mp4", "ZIP", "txt"][dice(3) as usize]),
            };
            let mtime = 1_600_000_000 + dice(200_000_000);
            let (bits, flags) = [(0x20, 0), (0x420, LINK), (0x40_0020, CLOUD), (0x20, 0)][dice(4) as usize];
            let mut attrs = vec![basics(mtime, bits | if dir { 0x1000_0000 } else { 0 })];
            let mut rest = Vec::new(); // was in den Folgeeintrag kommt
            let short = name.len() > 12 && dice(2) == 0;
            if short {
                attrs.push(named(parent, 2, &format!("KURZ~{}.TXT", id % 9)));
            }
            // der lange Name steht manchmal nur im Folgeeintrag
            if short && dice(2) == 0 { rest.push(named(parent, 1, &name)) } else { attrs.push(named(parent, 1, &name)) }
            let (mut size, mut alloc) = (0u64, 0u64);
            if dir {
                if dice(2) == 0 {
                    alloc = (1 + dice(9) as u64) * 4096;
                    attrs.push(outside(0xA0, true, 0, (alloc, alloc), None, &[(77, alloc / 4096)]));
                }
            } else {
                size = [dice(600) as u64, dice(1 << 24) as u64, (dice(1 << 24) as u64) << 14][dice(3) as usize];
                let data = if size < 100 {
                    inside(0x80, false, &vec![7; size as usize])
                } else {
                    alloc = size.next_multiple_of(4096);
                    let packed = (dice(4) == 0).then_some(alloc / 4096 / 3 * 4096);
                    let data = outside(0x80, false, 0, (size, alloc), packed, &[(99, alloc / 4096)]);
                    alloc = packed.unwrap_or(alloc);
                    data
                };
                if dice(8) == 0 { rest.push(data) } else { attrs.push(data) }
                if dice(6) == 0 {
                    // Nebenstrom: belegt Platz, zählt aber nicht zur Größe
                    let (n, list) = (4096 * (1 + dice(20) as u64), if rest.is_empty() { &mut attrs } else { &mut rest });
                    list.push(outside(0x80, true, 0, (n - 5, n), None, &[(55, n / 4096)]));
                    alloc += n;
                }
            }
            let main = id;
            if !rest.is_empty() {
                // der Folgeeintrag liegt mal davor, mal dahinter
                let (a, b) = if dice(2) == 0 { (id, id + 1) } else { (id + 1, id) };
                recs[b as usize] = record(a, false, &rest);
                used[b as usize] = true;
                id += 1;
                recs[a as usize] = record(0, dir, &attrs);
                used[a as usize] = true;
                want.insert(a, (parent, name, dir, (size, alloc, mtime, flags)));
                if dir {
                    dirs.push(a);
                }
            } else {
                recs[main as usize] = record(0, dir, &attrs);
                used[main as usize] = true;
                want.insert(main, (parent, name, dir, (size, alloc, mtime, flags)));
                if dir {
                    dirs.push(main);
                }
            }
            id += 1;
        }
        // Ordner löschen, ohne den Inhalt anzufassen: Der hängt dann in der Luft und zählt nicht
        for _ in 0..40 {
            let d = dirs.remove(dirs.len() - 1 - dice(dirs.len() as u32 / 2) as usize); // eher tiefe, sonst bleibt nichts übrig
            recs[d as usize][0x16] = 0;
            want.remove(&d);
        }
        let hangs = |mut i: u32| loop {
            if i == ROOT {
                break true;
            }
            let Some(x) = want.get(&i) else { break false };
            i = x.0;
        };
        let bytes = disk(recs, &used);
        let t = read(&bytes, "platte").unwrap();
        let (mut files, mut sum, mut space) = (0, 0, 0);
        for i in 0..t.nodes.len() as u32 {
            let n = &t.nodes[i as usize];
            let there = i == ROOT || t.exists(i) && t.dir(n.parent).is_some();
            assert_eq!(there, want.contains_key(&i) && hangs(i), "Eintrag {i}: {}", t.name(i));
            if !there || i == ROOT || i == 0 {
                continue;
            }
            let (parent, name, dir, (size, alloc, mtime, flags)) = &want[&i];
            assert_eq!((n.parent, t.name(i), n.is_dir(), n.mtime, n.tag & (LINK | CLOUD | SHORT)), (*parent, &**name, *dir, *mtime, *flags), "Eintrag {i}");
            assert_eq!((n.size, n.alloc), (*size, *alloc), "Eintrag {i}: {name}");
            if !dir {
                let ext = &t.exts[n.ext() as usize].name;
                assert_eq!(*ext, if name.contains("ohne") || !name.contains('.') { String::new() } else { name.rsplit('.').next().unwrap().to_lowercase() });
                files += 1;
            }
            sum += size;
            space += alloc;
        }
        let root = t.dir(ROOT).unwrap();
        let mft = &t.nodes[0];
        assert!(files > 1500 && t.known.len() > 500, "{files} Dateien");
        assert_eq!((root.files, root.size, root.alloc), (files + 1, sum + mft.size, space + mft.alloc));
        assert!(t.known.windows(2).all(|w| w[0] < w[1]) && t.known.iter().all(|&d| t.nodes[d as usize].is_dir()));
    }

    /// Kaputte Platten: Ein Fehler ist in Ordnung, ein Absturz nicht.
    #[test]
    fn kaputte_platte() {
        let mut dice = dice();
        let mut recs = vec![vec![0; 1024]; 300];
        recs[ROOT as usize] = record(0, true, &[basics(5, 6), named(ROOT, 3, ".")]);
        for i in 32..300u32 {
            let parent = if i < 60 { ROOT } else { 32 + i % 9 };
            recs[i as usize] = record(if i % 7 == 6 { i - 1 } else { 0 }, i < 60, &[basics(i, 0x20), named(parent, 1, &format!("datei {i}.txt")), outside(0x80, false, 0, (i as u64 * 999, i as u64 * 1024), None, &[(9, 4)])]);
        }
        let good = disk(recs, &[true; 300]);
        assert!(read(&good, "heil").unwrap().dir(ROOT).unwrap().files > 150);
        let mut fine = 0;
        for round in 0..400 {
            let mut bad = good.clone();
            let head = round % 2 == 0; // jede zweite Runde trifft es den Eintrag der MFT selbst
            for _ in 0..if head { 1 + dice(3) } else { 200 } {
                let at = if head { dice(1024) as usize } else { dice(bad.len() as u32 / 1024) as usize * 1024 + dice(400) as usize };
                bad[at] = [0, 1, 0x7F, 0x80, 0xFF, dice(256) as u8][dice(6) as usize];
            }
            if let Ok(t) = read(&bad, "kaputt") {
                fine += 1;
                // alles einmal anfassen, was die Oberfläche anfasst
                for i in 0..t.nodes.len() as u32 {
                    (t.exists(i) && t.dir(t.nodes[i as usize].parent).is_some()).then(|| (t.label(i).len(), t.kids(i).len()));
                }
                crate::report(&t, ROOT, 4, 10, 10);
                crate::search::find(&t, ROOT, &crate::search::Wanted::read("!7", 0), 10);
            }
        }
        assert!(fine > 200, "nur {fine} ließen sich lesen");
    }

    #[test]
    fn plan_ueberspringt_leeres_und_trennt_fragmente() {
        // 2 Fragmente zu 256 KB; Einträge 64..128 (2. Block) und der letzte Block unbenutzt
        let mut bitmap = vec![0xFFu8; 64];
        bitmap[8..16].fill(0);
        bitmap[56..64].fill(0);
        let l = Layout { segs: vec![(1 << 20, 256 << 10), (8 << 20, 256 << 10)], records: 512, bitmap };
        let p = l.plan(1024, 128 << 10, 64 << 10);
        let k = 1u64 << 10;
        assert_eq!(p, vec![
            (1024 * k, 0, 65536),
            (1152 * k, 128, 131072),
            (8192 * k, 256, 131072),
            (8320 * k, 384, 65536),
        ]);

        // Auf der Platte nebeneinander, dazwischen fehlt aber ein leeres Stück von woanders: nicht verbinden
        let mut bitmap = vec![0xFFu8; 24];
        bitmap[8..16].fill(0);
        let l = Layout { segs: vec![(1 << 20, 64 << 10), (8 << 20, 64 << 10), ((1 << 20) + (64 << 10), 64 << 10)], records: 192, bitmap };
        assert_eq!(l.plan(1024, 128 << 10, 64 << 10), [(1024 * k, 0, 65536), (1088 * k, 128, 65536)]);
    }
}

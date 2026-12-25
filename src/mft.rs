//! Ganzes Laufwerk über die MFT (das Inhaltsverzeichnis von NTFS) lesen. Braucht Adminrechte.
//!
//! Vollscan: 1. Lage der MFT bestimmen, 2. alle Threads lesen und zerlegen gleichzeitig, jeder mit
//! mehreren Anfragen in der Luft, 3. `Tree::finish`. Nebenher holt ein Thread über das
//! Änderungsjournal, was Windows noch nicht auf die Platte geschrieben hat (`live`).
use crate::disk::{Buf, Device, Event, Lane};
use crate::live::{self, Live};
use crate::names::{Arena, ExtCache, ExtTable, NameWriter};
use crate::ntfs::{self, u32le, u64le, Geometry};
use crate::tree::{Node, Ptr, Tree, DIR};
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
            let b = (n * cl).min(left);
            if lcn == u64::MAX {
                return Err("MFT mit Lücke".into());
            }
            if b > 0 {
                segs.push((lcn * cl, b));
            }
            left -= b;
        }
        if left > 0 || size == 0 {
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
                        Some((o, _, l)) if *o + *l as u64 == off + p && *l as u64 + g <= chunk => *l += g as u32,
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

/// Genullter Speicher direkt vom System: kostet erst beim Beschreiben etwas, und das tun alle Threads.
pub fn zeroed(n: usize) -> Vec<Node> {
    if n == 0 {
        return Vec::new();
    }
    let l = std::alloc::Layout::array::<Node>(n).unwrap();
    unsafe {
        let p = std::alloc::alloc_zeroed(l);
        if p.is_null() {
            std::alloc::handle_alloc_error(l);
        }
        Vec::from_raw_parts(p.cast(), n, n) // Node besteht nur aus Zahlen, 0 ist gültig
    }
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

fn read_all(v: &Volume, lay: &Layout, arena: &Arena, table: &ExtTable, prog: &Progress, t0: Instant) -> Result<(Vec<Node>, Vec<u32>), String> {
    let rs = v.geo.record;
    let chunk = (knob("WIZ_BLOCK_KB", 512) as u64) << 10;
    let threads = knob("WIZ_THREADS", std::thread::available_parallelism().map_or(8, |n| n.get()));
    let depth = knob("WIZ_TIEFE", (48usize).div_ceil(threads).max(2));
    let plan = lay.plan(rs as u64, chunk, (knob("WIZ_KORN_KB", 8) as u64) << 10);
    prog.total.store(plan.iter().map(|p| p.2 as u64).sum::<u64>() / rs as u64, Relaxed);
    prof(&format!("{} Einträge, {} Aufträge, {} MB, {threads} Threads x {depth}, Weg: {}", lay.records, plan.len(), plan.iter().map(|p| p.2 as u64).sum::<u64>() >> 20, v.way), t0.elapsed());

    let mut nodes = zeroed(lay.records);
    let out = Ptr(nodes.as_mut_ptr());
    let next = AtomicUsize::new(0);
    let rests = Mutex::new(Vec::<Rest>::new());
    let known = Mutex::new(Vec::<(u32, Vec<u32>)>::new()); // Ordner je Auftrag
    let fail = Mutex::new(None::<String>);
    let work = || -> Result<(), String> {
        let mut lane = Lane::new(&v.dev, depth, chunk as usize)?;
        let (mut w, mut ec) = (NameWriter::new(arena), ExtCache::new(table, arena));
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
                    attrs: p.attrs | if p.is_dir { DIR } else { 0 },
                    ext,
                    short: p.short as u32,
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
        if n.mtime == 0 && n.attrs == 0 {
            continue; // Haupteintrag fehlt: sonst entstünde eine Datei, die es nicht gibt
        }
        n.alloc += r.alloc;
        if let Some(s) = r.size.filter(|_| !n.is_dir()) {
            n.size = s;
        }
        if let Some((parent, name, ext)) = r.name.filter(|_| n.name == 0 || n.short == 1 && !r.short) {
            (n.parent, n.name, n.short) = (parent, name, r.short as u32);
            n.ext = if n.is_dir() { 0 } else { ext };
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
            let ups = live.pull(v, &arena, &table)?;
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
        let ups = live.pull(v, &arena, &table)?; // was sich während des Lesens geändert hat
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
    let ups = live.pull(&Volume::open(letter)?, &old.arena, &old.table)?;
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
            Node { size: *size, alloc: size * 2, parent: *parent, name: s.at, mtime: id, attrs: if *dir { DIR } else { 0 }, ext: if *dir { 0 } else { c.id(s) }, short: 0 }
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
    }
}

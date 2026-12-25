//! Gepackt speichern: Windows legt eine Datei kleiner ab und packt sie beim Lesen von selbst wieder aus. Für
//! alle Programme bleibt sie dieselbe, am selben Ort, mit demselben Datum. Das ist dieselbe Technik, mit der
//! Windows sich auf kleinen Laptops selbst verkleinert („CompactOS“). Wird eine gepackte Datei beschrieben,
//! speichert Windows sie wieder normal. Bricht etwas ab, bleibt die angefangene Datei, wie sie war.
use crate::tree::{CLOUD, LINK};
use crate::{sys, Progress, Tree};
use rayon::prelude::*;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// In Stücken dieser Größe packt Windows, jedes für sich.
const CHUNK: usize = 16 << 10;
/// So viele Stücke liest die Schätzung höchstens.
const TASTE: u64 = 600;
/// Kleinere Dateien packt Windows nicht.
const LEAST: u64 = 4096;
/// Die werden ständig beschrieben, gepackt blieben sie nicht lange.
const LIVE: [&str; 19] =
    ["vhd", "vhdx", "avhdx", "vmdk", "vdi", "qcow2", "db", "sqlite", "sqlite3", "mdb", "accdb", "mdf", "ldf", "edb", "ost", "pst", "log", "etl", "wal"];

#[derive(Clone, PartialEq, Debug)]
pub struct Item {
    pub path: String,
    pub size: u64,
    pub alloc: u64,
}

/// Was in einem Ordner liegt, soweit es ums Packen geht.
#[derive(Default)]
pub struct Stock {
    pub plain: Vec<Item>,
    pub packed: Vec<Item>,
    /// Ein Spiel, das am Prozessor vorbei direkt in die Grafikkarte lädt. Gepackt geht das nicht mehr.
    pub direct: bool,
}

#[derive(Default, Debug, PartialEq)]
pub struct Report {
    /// so viel weniger ist jetzt belegt, beim Auspacken so viel mehr
    pub room: u64,
    /// Dateien, die sich geändert haben
    pub files: u64,
    /// waren in Benutzung oder gesperrt
    pub busy: u64,
    /// das Laufwerk war voll
    pub full: bool,
}

/// Geht es hier? Nur auf einem eigenen NTFS-Laufwerk, nie mit dem ganzen Laufwerk oder mit Windows selbst.
pub fn able(t: &Tree, id: u32) -> bool {
    let path = t.label(id);
    let system = std::env::var("SystemRoot").unwrap_or_default().to_lowercase();
    let low = path.to_lowercase();
    !t.is_remote() && t.exists(id) && t.nodes[id as usize].tag & (LINK | CLOUD) == 0 && Path::new(&path).parent().is_some() && (system.is_empty() || !Path::new(&low).starts_with(&system)) && sys::can_pack(&path)
}

impl Stock {
    pub fn new(t: &Tree, id: u32) -> Self {
        let mut s = Stock::default();
        let mut todo = vec![id];
        while let Some(i) = todo.pop() {
            let n = &t.nodes[i as usize];
            if n.tag & (LINK | CLOUD) != 0 {
                continue;
            }
            if n.is_dir() {
                todo.extend(t.kids(i));
                continue;
            }
            s.direct |= t.name(i).eq_ignore_ascii_case("dstorage.dll");
            let live = LIVE.contains(&t.exts[n.ext() as usize].name.as_str());
            if n.size > LEAST && (!live || n.alloc < n.size) {
                let to = if n.alloc < n.size { &mut s.packed } else { &mut s.plain };
                to.push(Item { path: t.label(i), size: n.size, alloc: n.alloc });
            }
        }
        s
    }

    /// So viel sparen die gepackten Dateien schon.
    pub fn saved(&self) -> u64 {
        self.packed.iter().map(|i| i.size - i.alloc).sum()
    }
}

/// Auf einer Festplatte mit Kopf nacheinander, sonst ein paar gleichzeitig: Windows verteilt jede große Datei
/// selbst noch einmal auf mehrere Kerne.
fn pool(items: &[Item]) -> Result<rayon::ThreadPool, String> {
    let slow = items.first().is_some_and(|i| sys::spins(Path::new(&i.path)));
    rayon::ThreadPoolBuilder::new().num_threads(if slow { 1 } else { 4 }).build().map_err(|e| e.to_string())
}

/// Welcher Anteil fällt bei dem Stück an dieser Stelle weg?
fn taste(path: &str, at: u64) -> Option<f64> {
    let mut f = File::open(path).ok()?;
    f.seek(SeekFrom::Start(at / CHUNK as u64 * CHUNK as u64)).ok()?;
    let mut b = Vec::with_capacity(CHUNK);
    f.take(CHUNK as u64).read_to_end(&mut b).ok()?;
    (!b.is_empty()).then(|| 1.0 - sys::squeeze(&b).min(b.len()) as f64 / b.len() as f64)
}

/// Wie viel das Packen ungefähr spart: gleichmäßig verteilte Stücke probehalber packen.
pub fn guess(items: &[Item], prog: &Progress) -> Result<u64, String> {
    let mut ends = Vec::with_capacity(items.len());
    let mut all = 0;
    for i in items {
        all += i.size;
        ends.push(all);
    }
    if all == 0 {
        return Ok(0);
    }
    let n = (all / CHUNK as u64).clamp(1, TASTE);
    let parts: Vec<f64> = pool(items)?.install(|| {
        let one = |k: u64| {
            prog.go_on().ok()?;
            let at = (all as u128 * (2 * k + 1) as u128 / (2 * n) as u128) as u64;
            let i = ends.partition_point(|&e| e <= at);
            taste(&items[i].path, at - if i > 0 { ends[i - 1] } else { 0 })
        };
        (0..n).into_par_iter().filter_map(one).collect()
    });
    prog.go_on()?;
    Ok((all as f64 * parts.iter().sum::<f64>() / parts.len().max(1) as f64) as u64)
}

/// Lohnt es sich bei einer großen Datei? Filme und Archive sind schon klein, die ganz zu lesen wäre verlorene Zeit.
fn worth(i: &Item) -> bool {
    i.size < 4 << 20 || (0..8).filter_map(|k| taste(&i.path, i.size / 16 * (2 * k + 1))).any(|part| part > 0.04)
}

/// Packen, mit `back` wieder normal speichern. `prog` zählt Bytes.
pub fn run(items: &[Item], back: bool, prog: &Progress) -> Result<Report, String> {
    prog.total.store(items.iter().map(|i| i.size).sum::<u64>().max(1), Relaxed);
    let (room, files, busy, full) = (AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0));
    pool(items)?.install(|| {
        items.par_iter().with_max_len(1).for_each(|i| {
            if prog.go_on().is_err() || full.load(Relaxed) > 0 {
                return;
            }
            if back || worth(i) {
                match sys::pack(&i.path, back) {
                    sys::Packed::Done(now) => {
                        room.fetch_add(now.abs_diff(i.alloc), Relaxed);
                        files.fetch_add(1, Relaxed);
                    }
                    sys::Packed::Same => {}
                    sys::Packed::Full => _ = full.fetch_add(1, Relaxed),
                    sys::Packed::Busy => _ = busy.fetch_add(1, Relaxed),
                }
            }
            prog.done.fetch_add(i.size, Relaxed);
        })
    });
    Ok(Report { room: room.into_inner(), files: files.into_inner(), busy: busy.into_inner(), full: full.into_inner() > 0 })
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn packen_und_zurueck() {
        let d = std::env::temp_dir().join(format!("wiz-packen-{}", std::process::id()));
        std::fs::create_dir_all(d.join("innen")).unwrap();
        let text: Vec<u8> = (0..400_000u32).flat_map(|i| format!("Zeile {}\r\n", i % 977).into_bytes()).collect();
        let mut seed = 1u64;
        let noise: Vec<u8> = std::iter::repeat_with(|| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as u8
        })
        .take(5 << 20)
        .collect();
        for n in ["a.txt", "innen/b.dat", "innen/schreibt.txt", "innen/platte.vhdx"] {
            std::fs::write(d.join(n), &text).unwrap();
        }
        std::fs::write(d.join("film.mp4"), &noise).unwrap();
        std::fs::write(d.join("klein.txt"), b"klein").unwrap();
        let look = || crate::scan(&d.to_string_lossy(), &Progress::default()).unwrap();
        let t = look();
        let (before, s) = (t.alloc(t.root), Stock::new(&t, t.root));
        assert!(able(&t, t.root) && s.packed.is_empty() && !s.direct);
        assert_eq!(s.plain.len(), 4, "die virtuelle Platte und die kleine Datei bleiben außen vor");
        let prog = Progress::default();
        let guess = guess(&s.plain, &prog).unwrap();
        // in eine schreibt gerade jemand
        let open = File::options().append(true).open(d.join("innen/schreibt.txt")).unwrap();
        let r = run(&s.plain, false, &prog).unwrap();
        drop(open);
        assert_eq!((r.files, r.busy, r.full), (2, 1, false));
        assert_eq!(prog.share(), Some(1.0));
        let t = look();
        assert_eq!(before - t.alloc(t.root), r.room);
        let size = text.len() as u64;
        assert!(r.room > size && r.room < 2 * size && guess > r.room && guess < 3 * size, "{guess} {r:?}");
        let s = Stock::new(&t, t.root);
        assert_eq!((s.packed.len(), s.plain.len()), (2, 2));
        assert!(std::fs::read(d.join("a.txt")).unwrap() == text && std::fs::read(d.join("film.mp4")).unwrap() == noise);
        // schon gepackt: noch einmal ändert nichts, zurück geht es auch
        let back = run(&s.packed, true, &Progress::default()).unwrap();
        assert_eq!((back.files, back.room), (2, r.room));
        let t = look();
        assert_eq!(t.alloc(t.root), before);
        assert!(std::fs::read(d.join("innen/b.dat")).unwrap() == text);
        // gestoppt, bevor es losging
        let prog = Progress::default();
        prog.stop.store(true, Relaxed);
        assert_eq!(run(&s.plain, false, &prog).unwrap(), Report::default());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn nicht_ueberall() {
        let t = crate::scan(&std::env::var("SystemRoot").map(|s| s + r"\Media").unwrap(), &Progress::default()).unwrap();
        assert!(!able(&t, t.root), "Windows selbst");
        let here = std::env::temp_dir();
        assert!(sys::can_pack(&here.to_string_lossy()));
        assert!(!sys::can_pack(r"\\server\freigabe\x"));
    }
}

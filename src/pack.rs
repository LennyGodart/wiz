//! Gepackt speichern: Windows legt eine Datei kleiner ab und packt sie beim Lesen von selbst wieder aus. Für
//! alle Programme bleibt sie dieselbe, am selben Ort, mit demselben Datum. Das ist dieselbe Technik, mit der
//! Windows sich auf kleinen Laptops selbst verkleinert („CompactOS“). Wird eine gepackte Datei beschrieben,
//! speichert Windows sie wieder normal. Bricht etwas ab, bleibt die angefangene Datei, wie sie war.
use crate::tree::{CLOUD, LINK};
use crate::{sys, Progress, Tree};
use rayon::prelude::*;
use std::collections::HashSet;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;

/// In Stücken dieser Größe packt Windows, jedes für sich.
const CHUNK: usize = 16 << 10;
/// Ordner, in denen jedes Spiel seinen eigenen Ordner hat. Sagt der Name allein zu wenig, dahinter der Ordner darüber.
const SHELVES: [(&str, &str); 9] = [
    ("common", "steamapps"), ("Epic Games", ""), ("XboxGames", ""), ("Riot Games", ""), ("EA Games", ""), ("GOG Games", ""), ("Games", "GOG Galaxy"),
    ("games", "Ubisoft Game Launcher"), ("Roberts Space Industries", ""),
];
/// Liegt neben den Spielen, ist aber keins.
const TOOLS: [&str; 4] = ["Launcher", "DirectXRedist", "Riot Client", "Steamworks Shared"];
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

/// Lohnt es sich, hier überhaupt zu schätzen? Nur, wenn noch kaum etwas gepackt ist.
pub fn loose(t: &Tree, id: u32) -> bool {
    t.alloc(id) >= t.size(id) / 20 * 19 && able(t, id)
}

/// Spiele ab dieser Größe, größte zuerst.
pub fn games(t: &Tree, least: u64) -> Vec<u32> {
    let end = |p: Option<&Path>| p.and_then(|p| p.file_name()?.to_str().map(str::to_owned)).unwrap_or_default();
    let name = |i: u32| if i == t.root { end(Some(&t.root_path)) } else { t.name(i).to_owned() };
    let above = |i: u32| if i == t.root { end(t.root_path.parent()) } else { name(t.nodes[i as usize].parent) };
    let shelf = |i: u32| SHELVES.iter().any(|s| s.0.eq_ignore_ascii_case(&name(i)) && (s.1.is_empty() || s.1.eq_ignore_ascii_case(&above(i))));
    let shelves: Vec<u32> = t.known.par_iter().with_min_len(4096).copied().filter(|&i| t.dir(i).is_some() && shelf(i)).collect();
    let mut v: Vec<u32> = shelves.iter().flat_map(|&i| t.kids(i)).copied().filter(|&i| t.is_dir(i) && !TOOLS.iter().any(|n| n.eq_ignore_ascii_case(t.name(i))) && t.nodes[i as usize].tag & (LINK | CLOUD) == 0 && t.alloc(i) >= least).collect();
    v.sort_by_key(|&i| (std::cmp::Reverse(t.alloc(i)), i));
    v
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

    /// Bei allem, was kleiner ist als seine Größe, Windows fragen, ob es wirklich gepackt ist.
    pub fn check(&mut self, prog: &Progress) {
        let maybe = std::mem::take(&mut self.packed);
        self.packed = maybe.into_par_iter().filter(|i| prog.go_on().is_ok() && sys::is_packed(&i.path)).collect();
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

/// Wie viel das Packen ungefähr spart: höchstens `most` gleichmäßig verteilte Stücke probehalber packen.
pub fn guess(items: &[Item], most: u64, prog: &Progress) -> Result<u64, String> {
    let mut ends = Vec::with_capacity(items.len());
    let mut all = 0;
    for i in items {
        all += i.size;
        ends.push(all);
    }
    if all == 0 {
        return Ok(0);
    }
    let n = (all / CHUNK as u64).clamp(1, most);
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
    // dieselbe Datei unter einem zweiten Namen nicht noch einmal
    let seen = Mutex::new(HashSet::new());
    let again = |path: &str| sys::file_id(path).is_some_and(|id| !seen.lock().unwrap().insert(id));
    pool(items)?.install(|| {
        items.par_iter().with_max_len(1).for_each(|i| {
            if prog.go_on().is_err() || full.load(Relaxed) > 0 {
                return;
            }
            if (back || worth(i)) && !again(&i.path) {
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
        let guess = guess(&s.plain, 600, &prog).unwrap();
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
        let mut s = Stock::new(&t, t.root);
        s.check(&prog);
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

    /// Zwei Namen für dieselbe Datei, und eine, die Windows schon auf die alte Art komprimiert.
    #[test]
    fn sonderfaelle() {
        let d = std::env::temp_dir().join(format!("wiz-sonder-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let text = "immer dasselbe ".repeat(100_000);
        for n in ["eins.txt", "alt.txt"] {
            std::fs::write(d.join(n), &text).unwrap();
        }
        std::fs::hard_link(d.join("eins.txt"), d.join("zwei.txt")).unwrap();
        assert!(std::process::Command::new("compact").args(["/c", "/q"]).arg(d.join("alt.txt")).output().unwrap().status.success());
        let look = || {
            let t = crate::scan(&d.to_string_lossy(), &Progress::default()).unwrap();
            let mut s = Stock::new(&t, t.root);
            s.check(&Progress::default());
            s
        };
        let s = look();
        assert!(s.packed.is_empty() && s.plain.iter().all(|i| !i.path.ends_with("alt.txt")), "{:?}", s.packed);
        let r = run(&s.plain, false, &Progress::default()).unwrap();
        assert_eq!((r.files, r.busy), (1, 0));
        assert!(r.room < text.len() as u64 + 4096, "zählt nur einmal: {r:?}");
        let r = run(&look().packed, true, &Progress::default()).unwrap();
        assert_eq!((r.files, r.busy), (1, 0));
        assert_eq!(std::fs::read(d.join("zwei.txt")).unwrap(), text.as_bytes());
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// Schätzung gegen Wirklichkeit: `WIZ_PACK=<Kopie eines Ordners> cargo test --release -- --ignored schaetzung --nocapture`
    #[test]
    #[ignore]
    fn schaetzung() {
        let dir = std::env::var("WIZ_PACK").unwrap();
        let t = crate::scan(&dir, &Progress::default()).unwrap();
        let (s, at) = (Stock::new(&t, t.root), std::time::Instant::now());
        let g = guess(&s.plain, 600, &Progress::default()).unwrap();
        println!("geschätzt {:.2} GB in {:?}", g as f64 / 1e9, at.elapsed());
        let at = std::time::Instant::now();
        let r = run(&s.plain, false, &Progress::default()).unwrap();
        println!("wirklich  {:.2} GB von {:.2} GB in {:?}, {r:?}", r.room as f64 / 1e9, t.alloc(t.root) as f64 / 1e9, at.elapsed());
        let at = std::time::Instant::now();
        let s = Stock::new(&crate::scan(&dir, &Progress::default()).unwrap(), 0);
        println!("zurück {:?} in {:?}", run(&s.packed, true, &Progress::default()).unwrap(), at.elapsed());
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

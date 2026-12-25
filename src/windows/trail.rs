//! Rescan ohne Adminrechte. Das Änderungsjournal von NTFS nennt jedem Benutzer, in welchen Ordnern
//! sich etwas getan hat, nur ohne Namen. Nur diese Ordner werden neu gelesen, der Rest bleibt.
use crate::names::{Arena, NameWriter};
use crate::ntfs::{u32le, u64le};
use crate::sys;
use crate::nodes::Nodes;
use crate::tree::{Node, Tree, LOCKED, NONE};
use crate::walk::{self, Block, Shared};
use crate::{prof, Progress};
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::ops::Range;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::time::Instant;

const QUERY: u32 = 0x0009_00F4;
/// FSCTL_READ_UNPRIVILEGED_USN_JOURNAL
const READ: u32 = 0x0009_03AB;
/// So weit zurück wird nach Dateien gesucht, die seitdem offen sind.
const OPEN: u64 = 64 << 20;

/// Bis hierhin ist ein Ergebnis vollständig.
#[derive(Clone, Debug, Default)]
pub struct Trail {
    /// `C:\`
    disk: String,
    journal: u64,
    next: u64,
    /// Kennung des gescannten Ordners selbst
    top: u64,
    /// ließen sich zuletzt nicht lesen, obwohl sich darin etwas geändert hat
    again: Vec<u64>,
    /// ließen sich noch nie lesen, meist fehlen die Rechte
    shut: HashSet<u64>,
    /// (Kennung bei NTFS, Knoten) aller gelesenen Ordner, nach Kennung sortiert
    dirs: Vec<(u64, u32)>,
    /// Offene Dateien und ihr Ordner: Weiteres Wachsen meldet Windows erst beim Schließen. None =
    /// noch nicht nachgesehen.
    open: Option<HashMap<u64, u64>>,
    /// frei gewordene Knoten für das nächste Mal
    free: Vec<u32>,
    /// In wiz selbst gelöscht: auch frei, stehen aber vielleicht noch in `dirs`
    gone: Vec<u32>,
}

/// Eine Meldung: Datei, ihr Ordner, Position im Journal, ist die Datei danach geschlossen?
struct Change {
    id: u64,
    parent: u64,
    usn: u64,
    closed: bool,
}

/// Das Laufwerk selbst öffnen dürfte nur ein Admin, sein oberster Ordner genügt aber.
fn open(disk: &str) -> Result<File, String> {
    OpenOptions::new().access_mode(0x80).share_mode(7).custom_flags(0x0200_0000).open(disk).map_err(|e| e.to_string())
}

fn ioctl(f: &File, code: u32, input: &[u64], out: &mut [u64]) -> Result<usize, String> {
    sys::ioctl(f.as_raw_handle() as isize, code, input, out).map_err(|e| format!("Änderungsjournal: {e}"))
}

/// (Nummer des Journals, älteste und nächste Position)
fn query(f: &File) -> Result<[u64; 3], String> {
    let mut o = [0u64; 10];
    ioctl(f, QUERY, &[], &mut o)?;
    Ok([o[0], o[1], o[2]])
}

/// Alle Meldungen ab `from` bis mindestens `end` und die neue Position. Wird ohne Pause geschrieben, käme sonst nie
/// ein Ende. Was danach kam, holt der nächste Rescan.
fn changes(f: &File, journal: u64, from: u64, end: u64, prog: &Progress) -> Result<(Vec<Change>, u64), String> {
    let (mut out, mut pos, mut buf) = (Vec::new(), from, vec![0u64; 128 << 10]);
    loop {
        prog.go_on()?;
        // Position, alle Gründe, nicht warten, Nummer des Journals
        let n = ioctl(f, READ, &[pos, u32::MAX as u64, 0, 0, journal], &mut buf)?;
        if n < 8 {
            return Err("Änderungsjournal: leer zurück".into());
        }
        let b = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), n) };
        let (next, mut o) = (u64le(b, 0), 8);
        while o + 60 <= n {
            let l = u32le(b, o) as usize;
            if l < 60 || o + l > n {
                break;
            }
            if b[o + 4] != 2 {
                return Err("Änderungsjournal: unbekannte Meldungen".into());
            }
            out.push(Change { id: u64le(b, o + 8), parent: u64le(b, o + 16), usn: u64le(b, o + 24), closed: u32le(b, o + 40) & 0x8000_0000 != 0 });
            o += l;
        }
        if n == 8 || next == pos || next >= end {
            return Ok((out, next));
        }
        pos = next;
    }
}

/// Kennungen, unter denen seit `since` etwas geschehen ist, und die Ordner offener Dateien.
fn due(list: &[Change], since: u64, open: &mut HashMap<u64, u64>) -> HashSet<u64> {
    let mut ids = HashSet::new();
    for c in list {
        if c.closed {
            ids.extend(open.remove(&c.id));
        } else {
            open.insert(c.id, c.parent);
        }
        if c.usn >= since {
            ids.extend([c.id, c.parent]); // `id` nur, falls es selbst ein Ordner ist
        }
    }
    ids.extend(open.values());
    ids
}

impl Trail {
    /// Vor dem Lesen aufrufen. None: kein NTFS, kein Journal, oder der Ordner liegt woanders.
    pub fn start(root: &Path) -> Option<Self> {
        let path = root.to_str()?;
        let disk = path.get(..3).filter(|d| d.ends_with(":\\"))?.to_owned();
        sys::drive_info(&disk).filter(|d| d.fs == "NTFS")?;
        let (volume, id) = sys::file_id(path)?;
        if sys::file_id(&disk)?.0 != volume {
            return None; // hinter einer Verknüpfung auf ein anderes Laufwerk
        }
        let [journal, _, next] = query(&open(&disk).ok()?).ok()?;
        Some(Trail { disk, journal, next, top: id, again: vec![], shut: HashSet::new(), dirs: vec![(id, 0)], open: None, free: vec![], gone: vec![] })
    }

    /// Die übrigen gelesenen Ordner: (Kennung, Knoten), und welche davon sich nicht lesen ließen
    pub fn add(&mut self, mut dirs: Vec<(u64, u32)>, shut: Vec<u64>) {
        // vielleicht nur kurz gesperrt, davon stünde nichts im Journal
        self.again = shut.clone();
        self.shut = shut.into_iter().collect();
        dirs.append(&mut self.dirs);
        dirs.par_sort_unstable();
        dirs.shrink_to_fit();
        self.dirs = dirs;
    }

    /// Diese Knoten gibt es nicht mehr.
    pub fn gone(&mut self, ids: &[u32]) {
        self.gone.extend(ids);
    }

    fn node(&self, id: u64) -> Option<u32> {
        self.dirs.binary_search_by_key(&id, |d| d.0).ok().map(|i| self.dirs[i].1)
    }

    /// Was neu zu lesen ist, dazu die neue Position und die offenen Dateien.
    fn pull(&self, prog: &Progress) -> Result<(HashSet<u64>, u64, HashMap<u64, u64>), String> {
        let f = open(&self.disk)?;
        let [journal, first, next] = query(&f)?;
        if journal != self.journal {
            return Err("Änderungsjournal wurde neu angelegt".into());
        }
        if first > self.next || self.next > next {
            return Err("Änderungsjournal reicht nicht weit genug zurück".into());
        }
        // gültig sind nur Grenzen zwischen Meldungen, bei jedem Vielfachen von 4096 ist eine
        let from = if self.open.is_some() { self.next } else { first.max(self.next.saturating_sub(OPEN) & !4095) };
        let (list, next) = changes(&f, journal, from, next, prog)?;
        let mut open = self.open.clone().unwrap_or_default();
        let mut ids = due(&list, self.next, &mut open);
        ids.extend(&self.again);
        Ok((ids, next, open))
    }
}

/// Neu gelesene Ordner, noch nicht eingetragen.
pub struct News {
    /// (Kennung, Knoten, was darin liegt)
    read: Vec<(u64, u32, Block)>,
    items: Nodes,
    names: Arena,
    /// (Kennung, Platz in `items`) der neuen Ordner
    fresh: Vec<(u64, u32)>,
    /// neue Ordner, die sich nicht lesen ließen
    shut: Vec<u64>,
    /// gilt für ein Ergebnis mit diesem Stand
    from: u64,
    next: u64,
    open: HashMap<u64, u64>,
    t0: Instant,
}

/// Lesen, was sich seit `old` getan hat. Fehler heißt: nur ein Vollscan hilft.
pub fn look(old: &Tree, prog: &Progress, t0: Instant) -> Result<News, String> {
    let trail = old.trail.as_ref().ok_or("kein Stand im Änderungsjournal")?;
    if old.arena.crowded() {
        return Err("Namensspeicher voll".into());
    }
    // Umbenannt, gelöscht oder neu angelegt: davon steht im Journal nichts, was wiz zuordnen könnte
    if sys::file_id(&old.root_path.to_string_lossy()).is_none_or(|id| id.1 != trail.top) {
        return Err("der Ordner selbst ist nicht mehr derselbe".into());
    }
    let (ids, next, open) = trail.pull(prog)?;
    let list: Vec<(u64, u32)> = ids.into_iter().filter_map(|id| Some((id, trail.node(id)?))).filter(|d| old.dir(d.1).is_some()).collect();
    prof(&format!("  Journal: {} Ordner neu zu lesen", list.len()), t0.elapsed());

    // Namen erst zur Seite schreiben, die meisten gibt es schon
    let names = Arena::new();
    let all = Shared::new(&old.root_path, prog, &names, &old.table, true);
    let one = |(id, d): (u64, u32)| {
        // Umbenannt, verschoben oder neu angelegt gilt als neuer Ordner: Die Pfade darin stimmen nicht mehr
        let same = |id: u64, name: &str| trail.node(id).is_some_and(|n| n != d && old.nodes[n as usize].parent == d && old.dir(n).is_some() && old.name(n) == name);
        (id, d, walk::folder(&old.path_of(d).to_string_lossy(), d, &all, Some(&same)))
    };
    let read: Vec<(u64, u32, Block)> = crate::pooled(|| list.into_par_iter().map(one).collect());
    walk::clear();
    prog.go_on()?;
    prof("  Ordner gelesen", t0.elapsed());

    let Shared { store, dirs, shut, dates, .. } = all;
    let (fresh, shut) = (dirs.unwrap().into_inner().unwrap(), shut.into_inner().unwrap());
    // Ein Ordner, der noch da ist und sich nicht mehr lesen lässt, bleibt stehen, wie er war. Ist etwas
    // daraus woanders aufgetaucht, stünde es doppelt da
    let moved: Vec<u32> = fresh.iter().filter_map(|f| trail.node(f.0)).collect();
    let there = |id: u64, d: u32| sys::file_id(&old.path_of(d).to_string_lossy()).is_some_and(|f| f.1 == id);
    let stale: HashSet<u32> = if moved.is_empty() { HashSet::new() } else { read.par_iter().filter(|r| !r.2.ok && there(r.0, r.1)).map(|r| r.1).collect() };
    let within = |mut n: u32| loop {
        if n == old.root || old.nodes[n as usize].name == 0 {
            return false;
        }
        n = old.nodes[n as usize].parent;
        if stale.contains(&n) {
            return true;
        }
    };
    if !stale.is_empty() && moved.into_iter().any(within) {
        return Err("etwas wurde aus einem gesperrten Ordner verschoben".into());
    }
    let mut items = store.done();
    dates.into_inner().unwrap().iter().for_each(|d| items[d.0 as usize].mtime = d.1);
    shut.iter().for_each(|s| items[s.1 as usize].tag |= LOCKED);
    let shut = shut.into_iter().map(|s| s.0).collect();
    Ok(News { read, items, names, fresh, shut, from: trail.next, next, open, t0 })
}

/// Eintragen und Summen neu rechnen. Der Baum wird dabei selbst geändert: Eine Kopie bräuchte bei
/// Millionen Dateien kurz das Doppelte an Speicher.
pub fn apply(t: &mut Tree, News { read, items, names: aside, fresh, shut, from, next, open, t0 }: News) {
    let mut trail = t.trail.take().filter(|t| t.next == from).expect("Änderungen zu einem anderen Stand");
    let mut known = std::mem::take(&mut t.known);
    let had = known.len();
    let root = t.root;
    let (nodes, arena, kids) = t.raw();
    let mut count = 0u64;
    let mut free = std::mem::take(&mut trail.free);
    // ein Bit je Knoten: Ordner, die es nicht mehr gibt
    let mut lost = vec![0u64; nodes.len() / 64 + 1];
    // Aus dem Papierkorb geholt bekommt so ein Ordner eine neue Nummer, zu seiner Kennung darf es dann nur die geben
    let mine = std::mem::take(&mut trail.gone);
    mine.iter().for_each(|&i| lost[i as usize / 64] |= 1 << (i % 64));
    let new: HashSet<u32> = fresh.iter().map(|f| f.1).collect();
    // Wohin jeder gelesene Eintrag kommt: noch offen, nirgendwohin, sonst sein Knoten
    const OFF: u32 = NONE - 1;
    let mut place = vec![NONE; items.len()];
    let mut tops: Vec<(u32, Range<usize>)> = Vec::new();
    let mut missed: Vec<(u64, u32)> = Vec::new();
    let mut dates: Vec<(u32, u32)> = Vec::new();
    for (id, d, b) in read {
        let all = b.first as usize..(b.first + b.len) as usize;
        // schon mit dem Ordner darüber verschwunden, oder jetzt unlesbar: dann bleibt es, wie es war
        if nodes[d as usize].name == 0 || !b.ok {
            missed.extend((!b.ok).then_some((id, d)));
            place[all].fill(OFF);
            continue;
        }
        if trail.shut.remove(&id) {
            nodes[d as usize].tag &= !LOCKED;
        }
        let mut gone: Vec<u32> = Vec::new();
        let mut had: HashMap<&str, u32> = HashMap::new();
        for &k in kids(d) {
            // Namen mit ungültigen Zeichen können gleich aussehen, die kommen einfach neu dazu
            gone.extend(had.insert(arena.get(nodes[k as usize].name), k));
        }
        for i in all.clone() {
            let (n, name) = (&items[i], aside.get(items[i].name));
            let Some(&k) = had.get(name).filter(|&&k| nodes[k as usize].is_dir() == n.is_dir() && !new.contains(&(i as u32))) else { continue };
            had.remove(name);
            let was = nodes[k as usize];
            let mut now = Node { name: was.name, ..*n };
            if now.is_dir() {
                now.mtime = now.mtime.max(was.mtime); // hier steht das Datum eines Ordners oft noch nicht
                now.tag |= was.tag & LOCKED;
            }
            count += (now != was) as u64;
            nodes[k as usize] = now;
            place[i] = OFF; // erledigt
        }
        // übrig ist, was es nicht mehr gibt
        gone.extend(had.into_values());
        while let Some(i) = gone.pop() {
            if nodes[i as usize].name == 0 {
                continue; // `i` lag in einem Ordner, der schon an der Reihe war
            }
            if nodes[i as usize].is_dir() {
                lost[i as usize / 64] |= 1 << (i % 64);
            }
            nodes[i as usize] = Node::default();
            free.push(i);
            count += 1;
            gone.extend_from_slice(kids(i));
        }
        tops.push((d, all));
        dates.push((d, b.when));
    }
    // erst jetzt steht fest, welche Ordner es noch gibt
    for (_, all) in tops.extract_if(.., |(d, _)| nodes[*d as usize].name == 0) {
        place[all].fill(OFF);
    }
    for (d, when) in dates {
        let n = &mut nodes[d as usize];
        if n.name != 0 && d != root && when > 0 {
            n.mtime = when;
        }
    }
    // Hunderttausende Ordner durchgehen nur, wenn es sein muss
    if lost.iter().any(|&l| l != 0) {
        trail.dirs.retain(|d| lost[d.1 as usize / 64] >> (d.1 % 64) & 1 == 0);
    }
    free.extend(mine);
    // neu und gleich gesperrt: Vielleicht nur kurz, beim nächsten Mal noch einmal versuchen
    trail.again = shut.clone();
    trail.shut.extend(shut);
    // inzwischen gesperrt: Was von früher bekannt ist, bleibt stehen
    for (id, d) in missed {
        if nodes[d as usize].name != 0 {
            if d != root {
                nodes[d as usize].tag |= LOCKED;
                trail.shut.insert(id);
            }
            trail.again.push(id);
        }
    }
    let mut names = NameWriter::new(arena);
    let mut put = |i: usize, parent: u32| {
        let n = Node { parent, name: names.push_str(aside.get(items[i].name)).at, ..items[i] };
        count += 1;
        let at = free.pop().unwrap_or(nodes.len() as u32);
        if n.is_dir() {
            known.push(at);
        }
        if at as usize == nodes.len() { nodes.push(n) } else { nodes[at as usize] = n }
        at
    };
    for (d, all) in tops {
        for i in all {
            if place[i] == NONE {
                place[i] = put(i, d);
            }
        }
    }
    // der Rest liegt in neuen Ordnern, und die stehen immer vor ihrem Inhalt
    for i in 0..items.len() {
        if place[i] == NONE {
            let up = place[items[i].parent as usize];
            place[i] = if up == OFF { OFF } else { put(i, up) };
        }
    }
    if !fresh.is_empty() {
        trail.dirs.extend(fresh.into_iter().map(|(id, i)| (id, place[i as usize])).filter(|d| d.1 != OFF));
        trail.dirs.sort(); // das meiste liegt schon richtig, das geht schnell
    }
    let mut shut = std::mem::take(&mut trail.shut);
    shut.retain(|&id| trail.node(id).is_some());
    trail.shut = shut;
    if known.len() > had {
        known.sort();
        known.dedup(); // eine frei gewordene Nummer, die wieder ein Ordner ist
    }
    (trail.next, trail.open, trail.free) = (next, Some(open), free);
    drop((names, kids, items, aside));
    prof("  eingearbeitet", t0.elapsed());

    t.known = known;
    t.finish();
    t.errors = trail.shut.len() as u64;
    t.trail = Some(trail);
    t.follows = true;
    t.method = format!("Änderungen seit dem letzten Scan: {count} (ohne Adminrechte)");
    t.secs = t0.elapsed().as_secs_f64();
    prof("Baum fertig", t0.elapsed());
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Write;

    fn rescan(t: &mut Tree, prog: &Progress) {
        let news = look(t, prog, Instant::now()).unwrap();
        apply(t, news);
    }

    /// (Pfad, Ordner?, Größe, belegt, Änderung) von allem, was erreichbar ist
    fn all(t: &Tree) -> Vec<(String, bool, u64, u64, u32)> {
        let mut v: Vec<_> = (0..t.nodes.len() as u32)
            .filter(|&i| t.exists(i) && i != t.root)
            .map(|i| {
                let n = &t.nodes[i as usize];
                (t.label(i), n.is_dir(), n.size, n.alloc, n.mtime)
            })
            .collect();
        v.sort();
        v
    }

    /// Etwas baut ständig neu, und wiz ist die ganze Zeit offen: Die Liste darf davon nicht wachsen.
    #[test]
    fn waechst_nicht_mit_jeder_runde() {
        let top = std::env::temp_dir().join(format!("wiz-runden-{}", std::process::id()));
        let _ = fs::remove_dir_all(&top);
        fs::create_dir_all(&top).unwrap();
        fs::write(top.join("bleibt"), "x").unwrap();
        let prog = Progress::default();
        let mut t = crate::scan(top.to_str().unwrap(), &prog).unwrap();
        for i in 0..20 {
            fs::create_dir_all(top.join("bau/tief")).unwrap();
            (0..50).for_each(|k| fs::write(top.join(format!("bau/tief/{i} {k}.o")), "x").unwrap());
            rescan(&mut t, &prog);
            assert_eq!(t.dir(t.root).unwrap().files, 51);
            fs::remove_dir_all(top.join("bau")).unwrap();
            rescan(&mut t, &prog);
            assert_eq!(t.dir(t.root).unwrap().files, 1);
        }
        assert!(t.nodes.len() < 70, "{} Einträge", t.nodes.len());
        fs::remove_dir_all(&top).unwrap();
    }

    /// Auch was in wiz selbst gelöscht wurde, macht Platz für Neues.
    #[test]
    fn waechst_nicht_beim_loeschen_in_wiz() {
        let top = std::env::temp_dir().join(format!("wiz-weg-{}", std::process::id()));
        let _ = fs::remove_dir_all(&top);
        fs::create_dir_all(&top).unwrap();
        fs::write(top.join("bleibt"), "x").unwrap();
        let prog = Progress::default();
        let mut t = crate::scan(top.to_str().unwrap(), &prog).unwrap();
        for i in 0..20 {
            fs::create_dir_all(top.join("bau/tief")).unwrap();
            (0..50).for_each(|k| fs::write(top.join(format!("bau/tief/{i} {k}.o")), "x").unwrap());
            rescan(&mut t, &prog);
            assert_eq!(t.dir(t.root).unwrap().files, 51);
            // hier schaut wiz schon wieder nach, während noch gelöscht wird
            let news = (i % 2 == 0).then(|| look(&t, &prog, Instant::now()).unwrap());
            fs::remove_dir_all(top.join("bau")).unwrap();
            t.remove(t.find(&top.join("bau").display().to_string()).unwrap());
            if let Some(news) = news {
                apply(&mut t, news);
            }
            assert_eq!((t.dir(t.root).unwrap().files, t.dir(t.root).unwrap().folders), (1, 0));
        }
        rescan(&mut t, &prog);
        assert_eq!(all(&t), all(&crate::scan(top.to_str().unwrap(), &prog).unwrap()));
        assert!(t.nodes.len() < 130, "{} Einträge", t.nodes.len());
        fs::remove_dir_all(&top).unwrap();
    }

    /// Hält jemand den gescannten Ordner selbst kurz fest, holt das nächste F5 die Änderung nach.
    #[test]
    fn oberster_ordner_kurz_gesperrt() {
        let top = std::env::temp_dir().join(format!("wiz-oben-{}", std::process::id()));
        let _ = fs::remove_dir_all(&top);
        fs::create_dir_all(top.join("unter")).unwrap();
        let prog = Progress::default();
        let mut t = crate::scan(top.to_str().unwrap(), &prog).unwrap();
        rescan(&mut t, &prog);
        fs::write(top.join("neu"), "x").unwrap();
        let hold = OpenOptions::new().access_mode(1).share_mode(0).custom_flags(0x0200_0000).open(&top).unwrap();
        rescan(&mut t, &prog);
        drop(hold);
        rescan(&mut t, &prog);
        assert_eq!(t.dir(t.root).unwrap().files, 1);
        fs::remove_dir_all(&top).unwrap();
    }

    #[test]
    fn wie_ein_vollscan() {
        let top = std::env::temp_dir().join(format!("wiz-spur-{}", std::process::id()));
        let _ = fs::remove_dir_all(&top);
        let put = |p: &str, n: usize| {
            let p = top.join(p);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, vec![1u8; n]).unwrap();
        };
        for i in 0..40 {
            put(&format!("a/{}/tief/{i}.dat", i % 5), 1000 * i);
            put(&format!("b/{i}.txt"), 5000);
        }
        put("alt/x/y/z.bin", 70_000);
        put("weg/x/y/z.bin", 70_000);
        let prog = Progress::default();
        let mut t = crate::scan(top.to_str().unwrap(), &prog).unwrap();
        assert!(t.trail.is_some(), "Laufwerk ohne Änderungsjournal?");
        let film = t.nodes.iter().position(|n| t.arena.get(n.name) == "7.txt").unwrap();
        let check = |t: &mut Tree, what: &str| {
            rescan(t, &prog);
            let full = crate::scan(top.to_str().unwrap(), &prog).unwrap();
            assert_eq!(all(t), all(&full), "{what}");
            assert_eq!((t.alloc(t.root), t.dir(t.root).unwrap().files), (full.alloc(full.root), full.dir(full.root).unwrap().files), "{what}");
        };
        check(&mut t, "nichts geändert");
        put("b/3.txt", 90_000);
        put("b/neu/ganz/neu.txt", 1234);
        fs::remove_file(top.join("b/4.txt")).unwrap();
        fs::rename(top.join("b/5.txt"), top.join("a/5 umbenannt.log")).unwrap();
        check(&mut t, "Dateien");
        assert_eq!(t.name(film as u32), "7.txt", "die Nummern bleiben");
        // Ordner umbenannt und danach noch etwas darin
        fs::rename(top.join("alt"), top.join("jung")).unwrap();
        put("jung/x/y/dazu.bin", 10_000);
        fs::remove_dir_all(top.join("weg")).unwrap();
        fs::rename(top.join("a/2"), top.join("b/neu/zwei")).unwrap();
        check(&mut t, "Ordner");
        // gleicher Name, anderer Ordner
        fs::remove_dir_all(top.join("jung/x")).unwrap();
        put("jung/x/ganz anders.txt", 4000);
        fs::remove_dir_all(top.join("b/neu")).unwrap();
        fs::write(top.join("b/neu"), "jetzt eine Datei").unwrap();
        check(&mut t, "ersetzt");
        let mut held = File::create(top.join("a/offen.log")).unwrap();
        held.write_all(&[1; 100]).unwrap();
        fs::hard_link(top.join("b/9.txt"), top.join("a/zweiter Name.txt")).unwrap();
        check(&mut t, "offen");
        held.write_all(&[1; 500_000]).unwrap();
        drop(held);
        check(&mut t, "geschlossen");
        // nach dem Löschen in wiz selbst
        let a = (0..t.nodes.len() as u32).find(|&i| t.exists(i) && t.name(i) == "a").unwrap();
        fs::remove_dir_all(top.join("a")).unwrap();
        t.remove(a);
        put("c/d/e.txt", 1);
        check(&mut t, "nach dem Löschen");
        for i in 0..30 {
            put(&format!("c/{}/{i}.txt", i % 7), i * 300);
            if i % 3 == 0 {
                let _ = fs::rename(top.join(format!("c/{}", i % 7)), top.join(format!("c/d/{i}")));
            }
            check(&mut t, "durcheinander");
        }
        fs::remove_dir_all(&top).unwrap();
    }

    /// Es wird weiter geschrieben, umbenannt und gelöscht, während wiz liest. Ist Ruhe, stimmt nach
    /// einem Rescan wieder alles. `WIZ_FEUER=<Zufallszahl>,<Runden>` prüft länger.
    #[test]
    fn dauerfeuer() {
        use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
        let want = std::env::var("WIZ_FEUER").unwrap_or_default();
        let mut want = want.split(',').map(|n| n.parse::<u64>().ok());
        let (seed, rounds) = (want.next().flatten().unwrap_or(1), want.next().flatten().unwrap_or(5));
        let top = std::env::temp_dir().join(format!("wiz-feuer-{}", std::process::id()));
        let _ = fs::remove_dir_all(&top);
        fs::create_dir_all(&top).unwrap();
        let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let mut roll = move |n: u64| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 11) % n
        };
        // Wenige Namen, damit sich alles in die Quere kommt. Zweite Namen (Hardlinks) fehlen: Deren Größe
        // trägt Windows erst irgendwann im Ordner nach, das sieht auch ein frischer Scan nicht.
        let mut one = |held: &mut Vec<File>| {
            let mut dir = |deep: u64| (0..roll(deep)).fold(top.clone(), |p, _| p.join(["a", "b", "c", "d"][roll(4) as usize]));
            let (from, to) = (dir(5), dir(5));
            let (kind, big, n) = (roll(15), roll(60_000) as usize, roll(6));
            let (file, other) = (from.join(format!("{n}.x")), to.join(format!("{}.x", roll(6))));
            let _ = match kind {
                0..=2 => fs::create_dir_all(&from),
                3..=5 => fs::create_dir_all(&from).and_then(|()| fs::write(&file, vec![1u8; big])),
                6 => File::options().append(true).open(&file).and_then(|mut f| f.write_all(&vec![2u8; big])),
                7 => File::options().write(true).open(&file).and_then(|f| f.set_len(big as u64 / 9)),
                8 | 9 => fs::rename(&file, &other),
                10 if from != top => fs::rename(&from, &to),
                11 => fs::remove_file(&file),
                12 if from != top && n < 3 => fs::remove_dir_all(&from),
                13 => File::options().append(true).create(true).open(&file).map(|mut f| {
                    let _ = f.write_all(&vec![3u8; big]);
                    held.push(f)
                }),
                _ => {
                    held.clear();
                    Ok(())
                }
            };
        };
        let mut held = Vec::new();
        (0..300).for_each(|_| one(&mut held));
        let prog = Progress::default();
        let mut t = crate::scan(top.to_str().unwrap(), &prog).unwrap();
        let mut during = 0;
        for round in 0..rounds {
            let quiet = AtomicBool::new(false);
            std::thread::scope(|s| {
                s.spawn(|| {
                    (0..400).for_each(|_| one(&mut held));
                    held.clear();
                    quiet.store(true, Relaxed);
                });
                while !quiet.load(Relaxed) {
                    match look(&t, &prog, Instant::now()) {
                        Ok(news) => apply(&mut t, news),
                        Err(_) => t = crate::scan(top.to_str().unwrap(), &prog).unwrap(), // so macht es auch das Fenster
                    }
                    during += 1;
                }
            });
            rescan(&mut t, &prog);
            let full = crate::scan(top.to_str().unwrap(), &prog).unwrap();
            let (now, real) = (all(&t), all(&full));
            let wrong: Vec<_> = now.iter().filter(|x| !real.contains(x)).map(|x| ("wiz", x)).chain(real.iter().filter(|x| !now.contains(x)).map(|x| ("echt", x))).collect();
            assert!(wrong.is_empty(), "Zufall {seed}, Runde {round}: {wrong:#?}");
            assert_eq!((t.alloc(t.root), t.dir(t.root).unwrap().files), (full.alloc(full.root), full.dir(full.root).unwrap().files), "Zufall {seed}, Runde {round}");
        }
        eprintln!("Zufall {seed}: {during} Rescans unter Feuer, zuletzt {} Einträge", all(&t).len());
        fs::remove_dir_all(&top).unwrap();
    }

    /// In wiz gelöscht, dann aus dem Papierkorb zurückgeholt: Es sind wieder dieselben Ordner.
    /// Ordner, die gerade niemand lesen darf: Sie zählen genau einmal, und nichts darin steht doppelt da.
    #[test]
    fn gesperrte_ordner() {
        let top = std::env::temp_dir().join(format!("wiz-zu-{}", std::process::id()));
        let _ = fs::remove_dir_all(&top);
        for p in ["a/x/1.dat", "b/2.dat", "zu/3.dat"] {
            fs::create_dir_all(top.join(p).parent().unwrap()).unwrap();
            fs::write(top.join(p), vec![1; 5000]).unwrap();
        }
        let shut = |p: &str| OpenOptions::new().access_mode(1).share_mode(0).custom_flags(0x0200_0000).open(top.join(p)).unwrap();
        let prog = Progress::default();
        let files = |t: &Tree| t.dir(t.root).unwrap().files;
        let locked = |t: &Tree| (0..t.nodes.len() as u32).filter(|&i| t.locked(i)).map(|i| t.name(i).to_owned()).collect::<Vec<_>>();
        let lock = shut("zu");
        let mut t = crate::scan(top.to_str().unwrap(), &prog).unwrap();
        assert_eq!((t.errors, files(&t), locked(&t)), (1, 2, vec!["zu".to_owned()]));
        // der Ordner darüber wird neu gelesen, gesperrt bleibt gesperrt
        fs::write(top.join("neu.txt"), "x").unwrap();
        rescan(&mut t, &prog);
        assert_eq!((t.errors, files(&t), locked(&t)), (1, 3, vec!["zu".to_owned()]));
        fs::remove_file(top.join("neu.txt")).unwrap();
        // unter neuem Namen immer noch gesperrt: ein Ordner, nicht zwei
        drop(lock);
        fs::rename(top.join("zu"), top.join("fest zu")).unwrap();
        let lock = shut("fest zu");
        rescan(&mut t, &prog);
        assert_eq!((t.errors, files(&t), locked(&t)), (1, 2, vec!["fest zu".to_owned()]));
        // wieder frei, sonst hat sich nichts geändert
        drop(lock);
        rescan(&mut t, &prog);
        assert_eq!((t.errors, files(&t), locked(&t)), (0, 3, vec![]));
        // vorher lesbar, jetzt gesperrt: Bekanntes bleibt, und danach zählt auch das Neue
        fs::write(top.join("b/spaet.dat"), "x").unwrap();
        let lock = shut("b");
        rescan(&mut t, &prog);
        assert_eq!((t.errors, files(&t), locked(&t)), (1, 3, vec!["b".to_owned()]));
        drop(lock);
        rescan(&mut t, &prog);
        assert_eq!((t.errors, files(&t), locked(&t)), (0, 4, vec![]));
        fs::remove_file(top.join("b/spaet.dat")).unwrap();
        rescan(&mut t, &prog);
        // aus einem gesperrten Ordner heraus verschoben
        fs::rename(top.join("a/x"), top.join("b/x")).unwrap();
        let lock = shut("a");
        assert!(look(&t, &prog, Instant::now()).is_err());
        drop(lock);
        rescan(&mut t, &prog);
        assert_eq!((t.errors, files(&t)), (0, 3));
        // nur beim ersten Scan kurz gesperrt: Das Journal meldet davon nichts
        let lock = shut("b");
        let mut t = crate::scan(top.to_str().unwrap(), &prog).unwrap();
        assert_eq!((t.errors, files(&t), locked(&t)), (1, 1, vec!["b".to_owned()]));
        rescan(&mut t, &prog);
        assert_eq!((t.errors, files(&t), locked(&t)), (1, 1, vec!["b".to_owned()]));
        drop(lock);
        rescan(&mut t, &prog);
        assert_eq!((t.errors, files(&t), locked(&t)), (0, 3, vec![]));
        fs::remove_dir_all(&top).unwrap();
    }

    #[test]
    fn geloescht_und_zurueckgeholt() {
        let top = std::env::temp_dir().join(format!("wiz-spur-zurueck-{}", std::process::id()));
        let (here, aside) = (top.join("hier"), top.join("woanders"));
        let _ = fs::remove_dir_all(&top);
        fs::create_dir_all(here.join("voll")).unwrap();
        for i in 0..200 {
            fs::write(here.join(format!("voll/{i}")), "1").unwrap();
        }
        let prog = Progress::default();
        let mut t = crate::scan(here.to_str().unwrap(), &prog).unwrap();
        for i in 0..40 {
            fs::create_dir_all(here.join(format!("x/{i}"))).unwrap();
        }
        rescan(&mut t, &prog);
        let x = (0..t.nodes.len() as u32).find(|&i| t.exists(i) && t.name(i) == "x").unwrap();
        fs::rename(here.join("x"), &aside).unwrap();
        t.remove(x);
        // was wegfällt, macht niedrigere Nummern frei, als die Ordner vorher hatten
        fs::remove_dir_all(here.join("voll")).unwrap();
        fs::rename(&aside, here.join("x")).unwrap();
        for round in 0..3 {
            rescan(&mut t, &prog);
            assert_eq!(all(&t), all(&crate::scan(here.to_str().unwrap(), &prog).unwrap()), "Runde {round}");
            for i in 0..40 {
                fs::write(here.join(format!("x/{i}/{round}.txt")), "neu").unwrap();
            }
        }
        fs::remove_dir_all(&top).unwrap();
    }

    /// Gleicher Name, neuer Ordner: Welcher der beiden zuerst an der Reihe ist, ist Zufall.
    #[test]
    fn jede_nummer_nur_einmal() {
        let top = std::env::temp_dir().join(format!("wiz-spur-neu-{}", std::process::id()));
        let _ = fs::remove_dir_all(&top);
        let fill = |round: usize| {
            for i in 0..12 {
                let d = top.join(format!("p/bau/{}{}", if i < 6 { "fest" } else { "wechselnd" }, if i < 6 { i } else { i + round * 100 }));
                fs::create_dir_all(&d).unwrap();
                fs::write(d.join("a.o"), vec![1u8; 5000 + i]).unwrap();
            }
            fs::write(top.join(format!("p/{round}.log")), "x").unwrap();
        };
        fill(0);
        let prog = Progress::default();
        let mut t = crate::scan(top.to_str().unwrap(), &prog).unwrap();
        for round in 1..25 {
            fs::remove_dir_all(top.join("p/bau")).unwrap();
            fill(round);
            rescan(&mut t, &prog);
            assert_eq!(all(&t), all(&crate::scan(top.to_str().unwrap(), &prog).unwrap()), "Runde {round}");
        }
        fs::remove_dir_all(&top).unwrap();
    }

    #[test]
    fn der_ordner_selbst_ist_ein_anderer() {
        let top = std::env::temp_dir().join(format!("wiz-spur-top-{}", std::process::id()));
        let (here, there) = (top.join("a/hier"), top.join("weg"));
        let _ = fs::remove_dir_all(&top);
        fs::create_dir_all(&here).unwrap();
        fs::write(here.join("1.txt"), "1").unwrap();
        let prog = Progress::default();
        let mut t = crate::scan(here.to_str().unwrap(), &prog).unwrap();
        // der Ordner darüber umbenannt: ihn gibt es dort nicht mehr
        fs::rename(top.join("a"), &there).unwrap();
        assert!(look(&t, &prog, Instant::now()).is_err() && crate::news(&t, &prog).is_err());
        // an seiner Stelle steht ein neuer: alles lesen, danach geht es wieder schnell
        fs::create_dir_all(&here).unwrap();
        fs::write(here.join("2.txt"), "22").unwrap();
        assert!(look(&t, &prog, Instant::now()).is_err());
        t.update(crate::news(&t, &prog).unwrap());
        fs::write(here.join("3.txt"), "333").unwrap();
        rescan(&mut t, &prog);
        assert_eq!(all(&t).iter().map(|x| x.2).collect::<Vec<_>>(), [2, 3]);
        fs::remove_dir_all(&top).unwrap();
    }

    #[test]
    fn unlesbare_zeichen_im_namen() {
        use std::os::windows::ffi::OsStringExt;
        let top = std::env::temp_dir().join(format!("wiz-spur-zeichen-{}", std::process::id()));
        let _ = fs::remove_dir_all(&top);
        fs::create_dir_all(&top).unwrap();
        // zwei halbe Zeichen, beide werden als dasselbe Ersatzzeichen angezeigt
        for half in [0xD800u16, 0xD801] {
            fs::write(top.join(std::ffi::OsString::from_wide(&[half])), "1").unwrap();
        }
        let prog = Progress::default();
        let mut t = crate::scan(top.to_str().unwrap(), &prog).unwrap();
        for i in 0..5 {
            fs::write(top.join(format!("{i}.txt")), "1").unwrap();
            rescan(&mut t, &prog);
            assert_eq!(t.dir(t.root).unwrap().files, 3 + i);
        }
        fs::remove_dir_all(&top).unwrap();
    }

    #[test]
    fn offene_dateien_werden_weiter_gelesen() {
        let c = |id, usn, closed| Change { id, parent: id + 1000, usn, closed };
        let set = |ids: &[u64]| ids.iter().copied().collect::<HashSet<u64>>();
        let mut open = HashMap::new();
        // 70 alt und zu, 71 alt und noch offen, 72 neu und zu
        assert_eq!(due(&[c(70, 1, false), c(70, 2, true), c(71, 3, false), c(72, 50, false), c(72, 51, true)], 10, &mut open), set(&[1070, 1071, 72, 1072]));
        assert_eq!(due(&[], 60, &mut open), set(&[1071]));
        assert_eq!(due(&[c(71, 61, true)], 60, &mut open), set(&[71, 1071]));
        assert_eq!(due(&[], 70, &mut open), set(&[]));
    }
}

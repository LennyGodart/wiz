//! Änderungsjournal von NTFS. Windows schreibt Änderungen an der MFT verzögert auf die Platte; wer
//! roh liest, sieht deshalb einen leicht alten Stand. Das Journal verrät, welche Dateien das
//! betrifft, und deren Einträge holen wir aktuell aus dem Speicher von Windows. Läuft neben dem
//! Lesen der MFT her und kostet keine zusätzliche Zeit.
use crate::disk::{Device, Event};
use crate::mft::Volume;
use crate::names::{Arena, ExtCache, ExtTable, NameWriter};
use crate::ntfs::{self, u32le, u64le};
use crate::nodes::Nodes;
use crate::tree::{flags, Node, DIR, SHORT};
use rayon::prelude::*;
use std::collections::HashSet;

const QUERY: u32 = 0x0009_00F4;
const READ: u32 = 0x0009_00BB;
const RECORD: u32 = 0x0009_0068;
/// Die Verwaltungsdateien von NTFS ganz vorne in der MFT stehen nie im Journal.
const META: u32 = 64;

struct State {
    id: u64,
    first: u64,
    next: u64,
}

fn query(d: &Device) -> Result<State, String> {
    let mut o = [0u8; 80];
    d.ioctl(&Event::new()?, QUERY, &[], &mut o).map_err(|e| format!("kein Änderungsjournal (Fehler {e})"))?;
    Ok(State { id: u64le(&o, 0), first: u64le(&o, 8), next: u64le(&o, 16) })
}

/// Eine Meldung: Datei, ihr Ordner, Position im Journal, ist die Datei danach geschlossen?
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Change {
    id: u32,
    parent: u32,
    usn: u64,
    closed: bool,
}

/// Meldungen aus einem Puffer, wie Windows ihn liefert (8 Byte nächste Position, dann Meldungen).
fn decode(buf: &[u8], out: &mut Vec<Change>) {
    let mut o = 8;
    while o + 60 <= buf.len() {
        let l = u32le(buf, o) as usize;
        if l < 60 || o + l > buf.len() {
            break;
        }
        if buf[o + 4] == 2 {
            out.push(Change {
                id: (u64le(buf, o + 8) & ntfs::REF) as u32,
                parent: (u64le(buf, o + 16) & ntfs::REF) as u32,
                usn: u64le(buf, o + 24),
                closed: u32le(buf, o + 40) & 0x8000_0000 != 0,
            });
        }
        o += l;
    }
}

/// Alle Meldungen ab `from` bis mindestens `end` und die neue Position. Wird ohne Pause geschrieben, käme sonst nie
/// ein Ende. Was danach kam, holt der nächste Rescan.
fn changes(d: &Device, id: u64, from: u64, end: u64) -> Result<(Vec<Change>, u64), String> {
    let ev = Event::new()?;
    let (mut out, mut pos, mut buf) = (Vec::new(), from, vec![0u8; 1 << 20]);
    loop {
        let mut q = [0u8; 40];
        q[..8].copy_from_slice(&pos.to_le_bytes());
        q[8..12].copy_from_slice(&u32::MAX.to_le_bytes()); // alle Gründe
        q[32..40].copy_from_slice(&id.to_le_bytes());
        let n = d.ioctl(&ev, READ, &q, &mut buf).map_err(|e| format!("Journal nicht lesbar (Fehler {e})"))?;
        if n < 8 {
            return Err("Journal leer zurück".into());
        }
        let next = u64le(&buf, 0);
        decode(&buf[..n], &mut out);
        if n == 8 || next == pos || next >= end {
            return Ok((out, next));
        }
        pos = next;
    }
}

/// Was neu geholt werden muss, aufsteigend und ohne Doppelte. `open` wird nachgeführt: Solange eine
/// Datei offen ist, meldet Windows weiteres Wachsen nicht noch einmal. Solche Dateien werden
/// deshalb jedes Mal geholt, bis ihre Schließ-Meldung kommt.
fn due(list: &[Change], since: u64, open: &mut HashSet<u32>) -> Vec<u32> {
    let mut ids: Vec<u32> = (0..META).collect();
    for c in list {
        if c.closed {
            if open.remove(&c.id) {
                ids.push(c.id);
            }
        } else {
            open.insert(c.id);
        }
        if c.usn >= since {
            ids.extend([c.id, c.parent]); // der Ordner-Index wächst ohne eigene Meldung
        }
    }
    ids.extend(open.iter());
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// Einen Eintrag aus dem Speicher von Windows holen: immer aktuell, auch wenn die Platte noch
/// hinterherhinkt. None = Eintrag unbenutzt. Ein Lesefehler ist etwas anderes: würde er als
/// „gelöscht“ gelten, fehlte die Datei bis zum nächsten Vollscan.
fn record<'b>(d: &Device, ev: &Event, id: u64, buf: &'b mut [u8]) -> Result<Option<&'b [u8]>, String> {
    let n = match d.ioctl(ev, RECORD, &id.to_le_bytes(), buf) {
        Ok(n) => n,
        Err(87) => return Ok(None), // hinter dem Ende der MFT
        Err(e) => return Err(format!("Eintrag {id} nicht lesbar (Fehler {e})")),
    };
    // Windows liefert sonst den nächstkleineren benutzten Eintrag
    if n < 12 || u64le(buf, 0) & ntfs::REF != id {
        return Ok(None);
    }
    let l = u32le(buf, 8) as usize;
    if l < 512 || 12 + l > n {
        return Err(format!("Eintrag {id} unvollständig"));
    }
    Ok(Some(&buf[12..12 + l]))
}

/// Datei komplett neu zusammensetzen, samt Fortsetzungs-Einträgen. `was`: wo ihr Name bisher steht.
fn fetch(d: &Device, ev: &Event, v: &Volume, (id, was): (u32, u32), w: &mut NameWriter, ec: &mut ExtCache) -> Result<Node, String> {
    let mut buf = vec![0u8; v.geo.record + 64];
    let Some(rec) = record(d, ev, id as u64, &mut buf)? else { return Ok(Node::default()) };
    let Some(p) = ntfs::parse(rec).filter(|p| p.base == 0) else { return Ok(Node::default()) };
    let mut name = p.name.map(|(parent, s, l)| (parent as u32, w.push_utf16(&rec[s..s + l])));
    let (mut size, mut alloc, mut short) = (p.size, p.alloc, p.short);
    let mut more: Vec<u64> = Vec::new();
    for (ty, o, l) in ntfs::attrs(rec).filter(|a| a.0 == 0x20) {
        debug_assert_eq!(ty, 0x20);
        let list = if rec[o + 8] == 0 {
            ntfs::resident(rec, o, l).map(<[u8]>::to_vec)
        } else {
            let runs = ntfs::attr_runs(rec, o, l).ok_or_else(|| format!("Eintrag {id}: Liste unlesbar"))?;
            Some(v.read_runs(&runs, (u64le(rec, o + 0x30) as usize).min(1 << 20))?)
        };
        let list = list.unwrap_or_default();
        // Der Eintrag selbst steht immer mit darin. Sonst ist die Liste noch nicht auf der Platte angekommen
        if ntfs::attr_list(&list).iter().all(|x| x.2 != id as u64) {
            return Err(format!("Eintrag {id}: Liste noch nicht geschrieben"));
        }
        for (_, _, r) in ntfs::attr_list(&list) {
            if r != id as u64 && !more.contains(&r) {
                more.push(r);
            }
        }
    }
    more.sort_unstable();
    for r in more {
        let mut b = vec![0u8; v.geo.record + 64];
        let Some(x) = record(d, ev, r, &mut b)? else { continue };
        let Some(q) = ntfs::parse(x).filter(|q| q.base == id as u64) else { continue };
        size = q.size.or(size);
        alloc += q.alloc;
        if q.name.is_some() && (name.is_none() || short && !q.short) {
            short = q.short;
            name = q.name.map(|(parent, s, l)| (parent as u32, w.push_utf16(&x[s..s + l])));
        }
    }
    let Some((parent, st)) = name else { return Ok(Node::default()) };
    let st = w.keep(st, was);
    Ok(Node {
        size: if p.is_dir { 0 } else { size.unwrap_or(0) },
        alloc: if id == crate::mft::BAD { 0 } else { alloc },
        parent,
        name: st.at,
        mtime: p.mtime,
        tag: flags(p.attrs) | if short { SHORT } else { 0 } | if p.is_dir { DIR } else { ec.id(st) },
    })
}

fn fetch_all(d: &Device, v: &Volume, ids: &[u32], old: &[Node], arena: &Arena, table: &ExtTable) -> Result<Vec<(u32, Node)>, String> {
    let step = ids.len().div_ceil(rayon::current_num_threads()).max(256);
    ids.par_chunks(step)
        .flat_map_iter(|c| {
            let (mut w, mut ec) = (NameWriter::new(arena), ExtCache::new(table, arena));
            let ev = Event::new().expect("Event");
            c.iter().map(|&i| Ok((i, fetch(d, &ev, v, (i, old.get(i as usize).map_or(0, |n| n.name)), &mut w, &mut ec)?))).collect::<Vec<_>>()
        })
        .collect()
}

/// `known`: Liste der Ordner (siehe `Tree::known`), neue kommen dazu.
pub fn apply(nodes: &mut Nodes, known: &mut Vec<u32>, ups: Vec<(u32, Node)>) {
    let had = known.len();
    for (i, n) in ups {
        if n.is_dir() {
            known.push(i);
        }
        let i = i as usize;
        if i >= nodes.len() {
            if n.name == 0 {
                continue;
            }
            nodes.grow(i + 1);
        }
        nodes[i] = n;
    }
    if known.len() > had {
        known.sort(); // zwei schon sortierte Stücke, das geht schnell
        known.dedup();
    }
}

/// Bis hierhin ist ein Ergebnis vollständig. Damit kann der nächste Scan dort weitermachen.
#[derive(Clone, Debug, Default)]
pub struct Mark {
    journal: u64,
    next: u64,
    open: HashSet<u32>,
    /// aus dem Baum gelöscht, siehe `gone`
    gone: Vec<u32>,
}

impl Mark {
    /// Kam ein Ordner in den Papierkorb, meldet Windows nur ihn selbst als verschoben. Was darin liegt, muss
    /// darum beim nächsten Mal auch geholt werden, sonst stünde er dort leer.
    pub fn gone(&mut self, ids: &[u32]) {
        self.gone.extend_from_slice(ids);
    }

    /// Alles, was jetzt geholt werden muss, aufsteigend und ohne Doppelte.
    pub(crate) fn due(&mut self, list: &[Change], since: u64) -> Vec<u32> {
        let mut ids = due(list, since, &mut self.open);
        if !self.gone.is_empty() {
            ids.append(&mut self.gone);
            ids.sort_unstable();
            ids.dedup();
        }
        ids
    }
}

/// Offenes Journal und die Stelle, bis zu der schon nachgetragen wurde.
pub struct Live {
    dev: Device,
    pub mark: Mark,
    /// ältere Meldungen dienen nur dazu, offene Dateien zu finden
    since: u64,
}

impl Live {
    /// So weit zurück wird nachgesehen. Windows hält Änderungen nur Sekunden bis wenige Minuten
    /// zurück; 8 MB Journal sind grob 80.000 Meldungen.
    const BACK: u64 = 8 << 20;
    /// So weit zurück wird nach Dateien gesucht, die seitdem offen sind.
    const OPEN: u64 = 64 << 20;

    /// Für einen Vollscan.
    pub fn open(letter: char) -> Result<Self, String> {
        let dev = Device::control(&format!(r"\\.\{letter}:"))?;
        let s = query(&dev)?;
        // Journal-Positionen sind Byte-Adressen, aber nur an Meldungsgrenzen gültig: auf 4096
        // runden, dort beginnt immer eine Meldung
        let back = |n: u64| s.first.max(s.next.saturating_sub(n) & !4095);
        Ok(Live { dev, since: back(Self::BACK), mark: Mark { journal: s.id, next: back(Self::OPEN), ..Default::default() } })
    }

    /// Dort weitermachen, wo das letzte Ergebnis aufgehört hat. Fehler, wenn das Journal die Zeit
    /// dazwischen nicht mehr lückenlos kennt: dann hilft nur ein Vollscan.
    pub fn resume(letter: char, mark: &Mark) -> Result<Self, String> {
        let dev = Device::control(&format!(r"\\.\{letter}:"))?;
        let s = query(&dev)?;
        if s.id != mark.journal {
            return Err("Änderungsjournal wurde neu angelegt".into());
        }
        if s.first > mark.next || mark.next > s.next {
            return Err("Änderungsjournal reicht nicht weit genug zurück".into());
        }
        Ok(Live { dev, since: 0, mark: mark.clone() })
    }

    /// Alles seit dem letzten Aufruf, frisch aus dem Speicher von Windows. `old`: was schon bekannt ist.
    pub fn pull(&mut self, v: &Volume, old: &[Node], arena: &Arena, table: &ExtTable) -> Result<Vec<(u32, Node)>, String> {
        let end = query(&self.dev)?.next;
        let (list, next) = changes(&self.dev, self.mark.journal, self.mark.next, end)?;
        let ids = self.mark.due(&list, self.since);
        let ups = fetch_all(&self.dev, v, &ids, old, arena, table)?;
        (self.mark.next, self.since) = (next, 0);
        Ok(ups)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offene_dateien_werden_weiter_geholt() {
        let c = |id, usn, closed| Change { id, parent: 100, usn, closed };
        let mut open = HashSet::new();
        // 70 alt und zu, 71 alt und noch offen, 72 neu und zu
        let ids = due(&[c(70, 1, false), c(70, 2, true), c(71, 3, false), c(72, 50, false), c(72, 51, true)], 10, &mut open);
        assert_eq!(ids[META as usize..], [70, 71, 72, 100]);
        // nichts gemeldet: die offene trotzdem
        assert_eq!(due(&[], 0, &mut open)[META as usize..], [71]);
        // geschlossen: ein letztes Mal, dann nicht mehr
        assert_eq!(due(&[c(71, 60, true)], 0, &mut open)[META as usize..], [71, 100]);
        assert_eq!(due(&[], 0, &mut open).len(), META as usize);
    }

    #[test]
    fn inhalt_eines_geloeschten_ordners() {
        let mut m = Mark::default();
        m.gone(&[90, 80, 85]);
        let moved = Change { id: 80, parent: 70, usn: 5, closed: true };
        assert_eq!(m.due(&[moved], 0)[META as usize..], [70, 80, 85, 90]);
        assert_eq!(m.due(&[], 0).len(), META as usize, "einmal genügt");
    }

    #[test]
    fn meldungen_zerlegen() {
        let mut b = vec![0u8; 8 + 64];
        b[8..12].copy_from_slice(&64u32.to_le_bytes());
        b[12] = 2;
        b[16..24].copy_from_slice(&(7u64 | 3 << 48).to_le_bytes());
        b[24..32].copy_from_slice(&(5u64 | 5 << 48).to_le_bytes());
        b[32..40].copy_from_slice(&900u64.to_le_bytes());
        b[48..52].copy_from_slice(&0x8000_0002u32.to_le_bytes());
        let mut out = vec![];
        decode(&b, &mut out);
        assert_eq!(out, [Change { id: 7, parent: 5, usn: 900, closed: true }]);
        decode(&b[..60], &mut out); // abgeschnitten
        assert_eq!(out.len(), 1);
    }
}

//! Änderungsjournal von NTFS. Windows schreibt Änderungen an der MFT verzögert auf die Platte; wer
//! roh liest, sieht deshalb einen leicht alten Stand. Das Journal verrät, welche Dateien das
//! betrifft, und deren Einträge holen wir aktuell aus dem Speicher von Windows. Läuft neben dem
//! Lesen der MFT her und kostet keine zusätzliche Zeit.
use crate::disk::{Device, Event};
use crate::mft::Volume;
use crate::names::{Arena, ExtCache, ExtTable, NameWriter};
use crate::ntfs::{self, u32le, u64le};
use crate::tree::{Node, DIR};
use rayon::prelude::*;

const QUERY: u32 = 0x0009_00F4;
const READ: u32 = 0x0009_00BB;
const RECORD: u32 = 0x0009_0068;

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

/// Alle Dateien mit Änderungen ab `from` und die neue Position.
fn changes(d: &Device, id: u64, from: u64) -> Result<(Vec<u32>, u64), String> {
    let ev = Event::new()?;
    let (mut ids, mut pos, mut buf) = (Vec::new(), from, vec![0u8; 1 << 20]);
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
        let mut o = 8;
        while o + 60 <= n {
            let l = u32le(&buf, o) as usize;
            if l < 60 || o + l > n {
                break;
            }
            if buf[o + 4] == 2 {
                ids.push((u64le(&buf, o + 8) & ntfs::REF) as u32);
            }
            o += l;
        }
        if n == 8 || next == pos {
            ids.sort_unstable();
            ids.dedup();
            return Ok((ids, next));
        }
        pos = next;
    }
}

/// Einen Eintrag aus dem Speicher von Windows holen: immer aktuell, auch wenn die Platte noch
/// hinterherhinkt. None = Eintrag unbenutzt.
fn record<'b>(d: &Device, ev: &Event, id: u64, buf: &'b mut [u8]) -> Option<&'b [u8]> {
    let n = d.ioctl(ev, RECORD, &id.to_le_bytes(), buf).ok()?;
    // Windows liefert sonst den nächstkleineren benutzten Eintrag
    if n < 12 || u64le(buf, 0) & ntfs::REF != id {
        return None;
    }
    let l = u32le(buf, 8) as usize;
    (l >= 512 && 12 + l <= n).then(|| &buf[12..12 + l])
}

/// Datei komplett neu zusammensetzen, samt Fortsetzungs-Einträgen.
fn fetch(d: &Device, ev: &Event, v: &Volume, id: u32, w: &mut NameWriter, ec: &mut ExtCache) -> Node {
    let mut buf = vec![0u8; v.geo.record + 64];
    let Some(rec) = record(d, ev, id as u64, &mut buf) else { return Node::default() };
    let Some(p) = ntfs::parse(rec).filter(|p| p.base == 0) else { return Node::default() };
    let mut name = p.name.map(|(parent, s, l)| (parent as u32, w.push_utf16(&rec[s..s + l])));
    let (mut size, mut alloc, mut short) = (p.size, p.alloc, p.short);
    let mut more: Vec<u64> = Vec::new();
    for (ty, o, l) in ntfs::attrs(rec).filter(|a| a.0 == 0x20) {
        debug_assert_eq!(ty, 0x20);
        let list = if rec[o + 8] == 0 {
            ntfs::resident(rec, o, l).map(<[u8]>::to_vec)
        } else {
            ntfs::attr_runs(rec, o, l).and_then(|r| v.read_runs(&r, (u64le(rec, o + 0x30) as usize).min(1 << 20)).ok())
        };
        for (_, _, r) in ntfs::attr_list(&list.unwrap_or_default()) {
            if r != id as u64 && !more.contains(&r) {
                more.push(r);
            }
        }
    }
    more.sort_unstable();
    for r in more {
        let mut b = vec![0u8; v.geo.record + 64];
        let Some(x) = record(d, ev, r, &mut b) else { continue };
        let Some(q) = ntfs::parse(x).filter(|q| q.base == id as u64) else { continue };
        size = q.size.or(size);
        alloc += q.alloc;
        if q.name.is_some() && (name.is_none() || short && !q.short) {
            short = q.short;
            name = q.name.map(|(parent, s, l)| (parent as u32, w.push_utf16(&x[s..s + l])));
        }
    }
    let Some((parent, st)) = name else { return Node::default() };
    Node {
        size: if p.is_dir { 0 } else { size.unwrap_or(0) },
        alloc: if id == crate::mft::BAD { 0 } else { alloc },
        parent,
        name: st.at,
        mtime: p.mtime,
        attrs: p.attrs | if p.is_dir { DIR } else { 0 },
        ext: if p.is_dir { 0 } else { ec.id(st) },
        short: short as u32,
    }
}

fn fetch_all(d: &Device, v: &Volume, ids: &[u32], arena: &Arena, table: &ExtTable) -> Vec<(u32, Node)> {
    let step = ids.len().div_ceil(rayon::current_num_threads()).max(64);
    ids.par_chunks(step)
        .flat_map_iter(|c| {
            let (mut w, mut ec) = (NameWriter::new(arena), ExtCache::new(table, arena));
            let ev = Event::new().expect("Event");
            c.iter().map(|&i| (i, fetch(d, &ev, v, i, &mut w, &mut ec))).collect::<Vec<_>>()
        })
        .collect()
}

pub fn apply(nodes: &mut Vec<Node>, ups: Vec<(u32, Node)>) {
    for (i, n) in ups {
        let i = i as usize;
        if i >= nodes.len() {
            if n.name == 0 {
                continue;
            }
            nodes.resize(i + 1, Node::default());
        }
        nodes[i] = n;
    }
}

/// Offenes Journal und die Stelle, bis zu der schon nachgetragen wurde.
pub struct Live {
    dev: Device,
    id: u64,
    next: u64,
}

impl Live {
    /// So weit zurück wird nachgesehen. Windows hält Änderungen nur Sekunden bis wenige Minuten
    /// zurück; 8 MB Journal sind grob 80.000 Meldungen.
    const BACK: u64 = 8 << 20;

    pub fn open(letter: char) -> Result<Self, String> {
        let dev = Device::control(&format!(r"\\.\{letter}:"))?;
        let s = query(&dev)?;
        // Journal-Positionen sind Byte-Adressen, aber nur an Meldungsgrenzen gültig: auf 4096
        // runden, dort beginnt immer eine Meldung
        let from = s.first.max(s.next.saturating_sub(Self::BACK) & !4095);
        Ok(Live { dev, id: s.id, next: from })
    }

    /// Alles seit dem letzten Aufruf, frisch aus dem Speicher von Windows.
    pub fn pull(&mut self, v: &Volume, arena: &Arena, table: &ExtTable) -> Result<Vec<(u32, Node)>, String> {
        let (ids, next) = changes(&self.dev, self.id, self.next)?;
        self.next = next;
        Ok(fetch_all(&self.dev, v, &ids, arena, table))
    }
}

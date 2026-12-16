//! Suchen im fertigen Baum. Beim Namen ist Groß und Klein egal, auch bei Umlauten.
use crate::{Node, Tree};
use rayon::prelude::*;
use std::collections::HashSet;

/// Was gesucht wird. Zeiten in Unix-Sekunden; `since` 0 und `until` `u32::MAX` heißen egal.
pub struct Wanted {
    pub name: Pattern,
    pub dirs: bool,
    /// mindestens so viel belegter Platz
    pub min: u64,
    pub since: u32,
    pub until: u32,
}

#[derive(Default)]
pub struct Found {
    /// die größten zuerst, höchstens so viele wie verlangt
    pub ids: Vec<u32>,
    /// alle Treffer
    pub count: usize,
    pub sum: u64,
}

/// Alles unterhalb von `from`. Bei Ordnern zählt nur der oberste Treffer, sonst wäre sein Platz doppelt drin.
pub fn find(t: &Tree, from: u32, want: &Wanted, most: usize) -> Found {
    let dated = want.since > 0 || want.until < u32::MAX;
    let fits = |i: u32, n: &Node| {
        let when = t.mtime(i);
        n.name != 0
            && n.is_dir() == want.dirs
            && i != from
            && t.weight(i) >= want.min
            && !(dated && (when == 0 || when < want.since || when > want.until))
            && !(t.is_remote() && !n.is_dir() && n.mtime == 0) // „(12 kleinere Dateien)“
            && want.name.matches(t.arena.get(n.name))
            && t.dir(n.parent).is_some()
            && t.is_under(i, from)
    };
    let mut hits: Vec<u32> = t.nodes.par_iter().enumerate().filter(|(i, n)| fits(*i as u32, n)).map(|(i, _)| i as u32).collect();
    if want.dirs {
        let all: HashSet<u32> = hits.iter().copied().collect();
        hits.retain(|&i| {
            let mut up = t.nodes[i as usize].parent;
            while up != from && up != t.root && !all.contains(&up) {
                up = t.nodes[up as usize].parent;
            }
            !all.contains(&up)
        });
    }
    let (count, sum) = (hits.len(), hits.iter().map(|&i| t.weight(i)).sum());
    hits.par_sort_unstable_by(|&a, &b| t.weight(b).cmp(&t.weight(a)).then(a.cmp(&b)));
    hits.truncate(most);
    Found { ids: hits, count, sum }
}

/// Platz je Dateiendung unterhalb von `from`: (Endung, belegt, Dateien), größte zuerst.
pub fn types(t: &Tree, from: u32) -> Vec<(&str, u64, u64)> {
    let none = || vec![(0u64, 0u64); t.exts.len()];
    let all = t
        .all_files()
        .into_par_iter()
        .filter(|&i| t.is_under(i, from))
        .fold(none, |mut sums, i| {
            if let Some(s) = sums.get_mut(t.nodes[i as usize].ext as usize) {
                *s = (s.0 + t.weight(i), s.1 + 1);
            }
            sums
        })
        .reduce(none, |mut a, b| {
            a.iter_mut().zip(b).for_each(|(a, b)| *a = (a.0 + b.0, a.1 + b.1));
            a
        });
    let mut list: Vec<_> = t.exts.iter().zip(all).filter(|(_, s)| s.1 > 0).map(|(e, s)| (e.name.as_str(), s.0, s.1)).collect();
    list.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    list
}

/// Einmal vorbereitet, dann auf Millionen Namen angewendet. Ohne `*` und `?` reicht es, wenn der
/// Text irgendwo vorkommt; mit ihnen muss der ganze Name passen.
pub struct Pattern {
    /// Stücke zwischen den Sternen, klein geschrieben. Das erste gehört an den Anfang, das letzte ans Ende.
    parts: Vec<Vec<u8>>,
}

/// So viele Bytes hat das Zeichen, das mit diesem Byte beginnt.
fn width(b: u8) -> usize {
    match b {
        0..=0xBF => 1,
        0xC0..=0xDF => 2,
        0xE0..=0xEF => 3,
        _ => 4,
    }
}

/// Passt das Stück auf den Anfang des Textes? Liefert, wie viel es davon verbraucht.
fn fits(part: &[u8], text: &[u8]) -> Option<usize> {
    let mut at = 0;
    for &p in part {
        let b = *text.get(at)?;
        at += match p {
            b'?' => width(b),
            _ if p == b.to_ascii_lowercase() => 1,
            _ => return None,
        };
    }
    Some(at)
}

/// Alle Stellen, an denen ein Zeichen beginnt.
fn starts(text: &[u8]) -> impl Iterator<Item = usize> + '_ {
    (0..=text.len()).filter(|&i| text.get(i).is_none_or(|b| b & 0xC0 != 0x80))
}

impl Pattern {
    pub fn new(text: &str) -> Self {
        let low = text.to_lowercase();
        let low = if low.contains(['*', '?']) { low } else { format!("*{low}*") };
        Pattern { parts: low.split('*').map(|p| p.as_bytes().to_vec()).collect() }
    }

    pub fn matches(&self, name: &str) -> bool {
        // Kleinschreiben kostet Speicher; nötig ist es nur bei Umlauten und Ähnlichem
        if name.is_ascii() { self.check(name.as_bytes()) } else { self.check(name.to_lowercase().as_bytes()) }
    }

    fn check(&self, mut text: &[u8]) -> bool {
        let (first, rest) = self.parts.split_first().unwrap();
        let Some(used) = fits(first, text) else { return false };
        text = &text[used..];
        let Some((last, middle)) = rest.split_last() else { return text.is_empty() };
        for part in middle.iter().filter(|p| !p.is_empty()) {
            let Some(end) = starts(text).find_map(|i| Some(i + fits(part, &text[i..])?)) else { return false };
            text = &text[end..];
        }
        last.is_empty() || starts(text).any(|i| text.len() - i >= last.len() && fits(last, &text[i..]) == Some(text.len() - i))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finden() {
        let top = std::env::temp_dir().join(format!("wiz-finden-{}", std::process::id()));
        for d in ["a/cache/cache", "b/Cache"] {
            std::fs::create_dir_all(top.join(d)).unwrap();
        }
        for (f, n) in [("a/film.mkv", 90_000), ("a/cache/x.tmp", 50_000), ("a/cache/cache/y.tmp", 20_000), ("b/Cache/z.TMP", 30_000)] {
            std::fs::write(top.join(f), vec![1u8; n]).unwrap();
        }
        let mut t = crate::scan(top.to_str().unwrap(), &crate::Progress::default()).unwrap();
        std::fs::remove_dir_all(&top).unwrap();
        t.metric = crate::Metric::Size;
        t.finish();
        let want = |name: &str, dirs| Wanted { name: Pattern::new(name), dirs, min: 0, since: 0, until: u32::MAX };
        let look = |from, w: &Wanted, most| {
            let f = find(&t, from, w, most);
            (f.ids.iter().map(|&i| t.name(i)).collect::<Vec<_>>(), f.count, f.sum)
        };
        assert_eq!(look(t.root, &want("*.tmp", false), 2), (vec!["x.tmp", "z.TMP"], 3, 100_000));
        // der innere cache-Ordner steckt schon im äußeren
        assert_eq!(look(t.root, &want("cache", true), 9), (vec!["cache", "Cache"], 2, 100_000));
        let a = t.kids(t.root)[0];
        assert_eq!(look(a, &want("*.tmp", false), 9).1, 2);
        assert_eq!(look(t.root, &Wanted { min: 40_000, ..want("", false) }, 9).0, ["film.mkv", "x.tmp"]);
        assert_eq!(look(t.root, &Wanted { until: 1000, ..want("", false) }, 9).1, 0);
        assert_eq!(look(t.root, &Wanted { since: 1000, ..want("", false) }, 9).1, 4);
        assert_eq!(types(&t, a), [("mkv", 90_000, 1), ("tmp", 70_000, 2)]);
    }

    #[test]
    fn muster() {
        let yes = [
            ("", "irgendwas"), ("film", "Mein FILM.mkv"), ("*.mkv", "Film.MKV"), ("f?lm*", "Film.mkv"), ("*", ""), ("a*c*e", "abcde"), ("*ab", "aab"),
            ("zo?", "Zoë"), ("*?.txt", "ë.txt"), ("ÜBUNG", "übung.pdf"), ("üb*", "ÜBUNG.pdf"), ("*ë*s", "Noëls"), ("a**b", "ab"), ("?*", "x"),
        ];
        for (p, n) in yes {
            assert!(Pattern::new(p).matches(n), "{p} muss auf {n} passen");
        }
        for (p, n) in [("*.mkv", "film.mp4"), ("film?", "film"), ("a*c*e", "abcd"), ("zo??", "Zoë"), ("ab*ba", "aba"), ("?", "")] {
            assert!(!Pattern::new(p).matches(n), "{p} darf nicht auf {n} passen");
        }
    }
}

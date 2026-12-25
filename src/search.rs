//! Suchen im fertigen Baum. Beim Namen ist Groß und Klein egal, auch bei Umlauten.
use crate::{Node, Tree};
use rayon::prelude::*;
use std::collections::HashSet;
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
use std::sync::OnceLock;

/// Was gesucht wird. Zeiten in Unix-Sekunden; `since` 0 und `until` `u32::MAX` heißen egal.
pub struct Wanted {
    pub name: Names,
    /// was nicht dabei sein soll, auch nichts in Ordnern, die so heißen
    pub not: Vec<Names>,
    /// die Stücke des gescannten Ordners selbst, sobald ein Pfad gesucht wird
    top: OnceLock<Vec<String>>,
    /// je Ordner: noch nicht nachgesehen, erwünscht oder unerwünscht
    seen: OnceLock<Vec<AtomicU8>>,
    pub dirs: bool,
    /// belegter Platz
    pub min: u64,
    pub max: u64,
    pub since: u32,
    pub until: u32,
}

/// Alle Dateien.
impl Default for Wanted {
    fn default() -> Self {
        Wanted { name: Names::new(""), not: vec![], top: OnceLock::new(), seen: OnceLock::new(), dirs: false, min: 0, max: u64::MAX, since: 0, until: u32::MAX }
    }
}

impl Wanted {
    /// Was im Suchfeld steht: `*.mp4 >1 GB`, `<10 MB`, `>1 Jahr` (älter), `<7 Tage` (neuer). Ohne
    /// Einheit sind es MB. `*.mp4 | *.mkv` meint das eine oder das andere, `!steamapps` lässt etwas aus,
    /// `Downloads\*.mp4` sucht nur in solchen Ordnern. Der Rest ist der Name; ohne ihn geht es nur um Dateien, sonst auch um Ordner.
    pub fn read(text: &str, now: u32) -> Self {
        let mut w = Wanted::default();
        let cut = |s: &str, inside: fn(char) -> bool| s.find(|c| !inside(c)).unwrap_or(s.len());
        let first = text.find(['<', '>']).unwrap_or(text.len());
        let mut name = text[..first].trim().to_string();
        let mut rest = &text[first..];
        while let Some(sign) = rest.chars().next() {
            let end = rest[1..].find(['<', '>']).map_or(rest.len(), |i| i + 1);
            // `>=1 GB` meint dasselbe
            let part = rest[1..end].trim_start();
            let part = part.strip_prefix('=').unwrap_or(part).trim_start();
            rest = &rest[end..];
            let (number, tail) = part.split_at(cut(part, |c| c.is_ascii_digit() || c == '.' || c == ','));
            let word = tail.trim_start();
            let (unit, after) = word.split_at(cut(word, char::is_alphabetic));
            // `>1 GB*.mp4` geht ohne Leerzeichen, `>100 film.mp4` meint aber den Namen
            let whole = after.is_empty() || after.starts_with(|c: char| c.is_whitespace() || "*?|!".contains(c));
            let unit = unit.to_lowercase();
            // GiB schreibt, wer es genau nimmt. Gemeint ist dasselbe
            let unit = if let ["k" | "m" | "g" | "t", "b"] = unit.split('i').collect::<Vec<_>>()[..] { unit.replace('i', "") } else { unit };
            const DAY: f64 = 86_400.0;
            const UNITS: [(&str, f64, bool); 13] = [
                ("bytes", 1.0, false), ("kb", 1024.0, false), ("mb", 1048576.0, false), ("gb", 1073741824.0, false), ("tb", 1099511627776.0, false),
                ("tagen", DAY, true), ("wochen", 7.0 * DAY, true), ("monaten", 30.44 * DAY, true), ("jahren", 365.25 * DAY, true),
                ("days", DAY, true), ("weeks", 7.0 * DAY, true), ("months", 30.44 * DAY, true), ("years", 365.25 * DAY, true),
            ];
            // auch halb getippt: „g“, „jahr“
            let known = UNITS.iter().find(|u| whole && !unit.is_empty() && u.0.starts_with(&unit));
            let after = if known.is_some() { after } else { tail };
            if !after.trim().is_empty() {
                name = format!("{name} {}", after.trim()).trim().into();
            }
            let Some(n) = amount(number) else { continue };
            let (_, one, age) = *known.unwrap_or(&UNITS[2]);
            match (sign, age) {
                ('>', false) => w.min = (n * one) as u64,
                (_, false) => w.max = (n * one) as u64,
                ('>', true) => w.until = now.saturating_sub((n * one) as u32),
                _ => w.since = now.saturating_sub((n * one) as u32),
            }
        }
        w.name(&name);
        w
    }

    /// Den Namen und alles nach einem `!` lesen. Mit Leerzeichen: `!"Program Files"`.
    pub fn name(&mut self, text: &str) {
        let mut name = text.trim().to_owned();
        while let Some(at) = name.match_indices('!').map(|m| m.0).find(|&i| i == 0 || name[..i].ends_with(|c: char| c.is_whitespace() || c == '|')) {
            let tail = &name[at + 1..];
            let (word, rest) = match tail.strip_prefix('"') {
                Some(quoted) => quoted.split_once('"').unwrap_or((quoted, "")),
                None => tail.split_at(tail.find(char::is_whitespace).into_iter().chain(tail.find("|!")).min().unwrap_or(tail.len())),
            };
            if !word.trim().is_empty() {
                self.not.push(Names::new(word.trim()));
            }
            name = format!("{} {}", name[..at].trim_end(), rest.trim_start()).trim().to_owned();
        }
        // bei `!a | !b` bleibt nur der Strich übrig
        // `Downloads\` meint die Dateien darin
        self.dirs = name.split('|').any(|n| !n.trim().is_empty() && !n.trim().trim_end_matches('"').ends_with(CUT));
        self.name = Names::new(&name);
    }

    fn named(&self, names: &Names, t: &Tree, i: u32) -> bool {
        let name = t.arena.get(t.nodes[i as usize].name);
        let top = || &self.top.get_or_init(|| t.label(t.root).split(CUT).filter(|p| !p.is_empty()).map(Into::into).collect())[..];
        names.0.iter().any(|w| w.name.matches(name) && (w.above.is_empty() && !w.whole || w.leads(t, i, top())))
    }

    /// Heißt es selbst oder ein Ordner darüber so, wie es nicht heißen soll? Gilt nur für einen Baum.
    pub fn unwanted(&self, t: &Tree, i: u32) -> bool {
        const FINE: u8 = 1;
        const BAD: u8 = 2;
        // Was in der Luft hängt, führt vielleicht nie zur Wurzel
        if self.not.is_empty() || t.dir(t.nodes[i as usize].parent).is_none() {
            return false;
        }
        let seen = self.seen.get_or_init(|| t.nodes.iter().map(|_| AtomicU8::new(0)).collect());
        let mut at = i;
        let answer = loop {
            let known = seen[at as usize].load(Relaxed);
            if known != 0 {
                break known;
            }
            if at == t.root {
                break FINE;
            }
            let n = &t.nodes[at as usize];
            if self.not.iter().any(|p| self.named(p, t, at)) {
                break BAD;
            }
            at = n.parent;
        };
        // für alle auf dem Weg merken
        let mut up = i;
        while up != at {
            seen[up as usize].store(answer, Relaxed);
            up = t.nodes[up as usize].parent;
        }
        seen[at as usize].store(answer, Relaxed);
        answer == BAD
    }

    /// Passen Größe, Alter und Name? Das Billige zuerst.
    pub fn fits(&self, t: &Tree, i: u32) -> bool {
        let (room, when) = (t.weight(i), t.mtime(i));
        let dated = self.since > 0 || self.until < u32::MAX;
        i != t.root // der gescannte Ordner selbst ist kein Fund
            && room >= self.min
            && room <= self.max
            && !(dated && (when == 0 || when < self.since || when > self.until))
            // was sich nicht lesen ließ, kann neuer sein
            && !(self.until < u32::MAX && (t.partly(i) || t.locked(i)))
            && self.named(&self.name, t, i)
            && !self.unwanted(t, i)
    }
}

/// Zahlen, wie man sie hier schreibt: `1,5`, `1.500`, `1.500,5`. `1.5` geht auch.
fn amount(s: &str) -> Option<f64> {
    let (whole, part) = s.split_once(',').unwrap_or((s, ""));
    let groups: Vec<&str> = whole.split('.').collect();
    let thousands = groups.len() > 1 && groups[1..].iter().all(|g| g.len() == 3) && !matches!(groups[0], "" | "0");
    let whole = if thousands { groups.concat() } else { whole.to_owned() };
    if part.is_empty() { whole.parse().ok() } else { format!("{whole}.{part}").parse().ok() }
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
    let fits = |i: u32, n: &Node| {
        n.name != 0
            && n.is_dir() == want.dirs
            && i != from
            && !(t.is_remote() && !n.is_dir() && n.mtime == 0) // „(12 kleinere Dateien)“
            && want.fits(t, i)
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

/// Platz und Zahl der Dateien unterhalb von `from`, für jede Endung in `t.exts`.
pub fn sums(t: &Tree, from: u32) -> Vec<(u64, u64)> {
    let none = || vec![(0u64, 0u64); t.exts.len()];
    t.nodes
        .par_iter()
        .enumerate()
        .filter(|&(i, n)| n.name != 0 && !n.is_dir() && t.dir(n.parent).is_some() && t.is_under(i as u32, from))
        .fold(none, |mut sums, (i, n)| {
            if let Some(s) = sums.get_mut(n.ext() as usize) {
                *s = (s.0 + t.weight(i as u32), s.1 + 1);
            }
            sums
        })
        .reduce(none, |mut a, b| {
            a.iter_mut().zip(b).for_each(|(a, b)| *a = (a.0 + b.0, a.1 + b.1));
            a
        })
}

/// Dasselbe mit Namen: (Endung, belegt, Dateien), größte zuerst.
pub fn types(t: &Tree, from: u32) -> Vec<(&str, u64, u64)> {
    let all = sums(t, from);
    let mut list: Vec<_> = t.exts.iter().zip(all).filter(|(_, s)| s.1 > 0).map(|(e, s)| (e.name.as_str(), s.0, s.1)).collect();
    list.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    list
}

/// Einmal vorbereitet, dann auf Millionen Namen angewendet. Ohne `*` und `?` reicht es, wenn der
/// Text irgendwo vorkommt; mit ihnen muss der ganze Name passen. `|` trennt mehrere, von denen einer reicht.
pub struct Pattern {
    /// Je Muster die Stücke zwischen den Sternen, klein geschrieben. Das erste gehört an den Anfang, das letzte ans Ende.
    any: Vec<Vec<Vec<u8>>>,
}

/// Trennt die Ordner in einem Pfad, auch in dem eines Servers.
const CUT: [char; 2] = ['\\', '/'];

/// Namen, und wo sie liegen sollen. `|` trennt mehrere.
pub struct Names(Vec<Way>);

/// `Downloads\*.mp4` meint alles in Ordnern, die so heißen, egal wie tief. `a\b` ohne Stern meint nur, was
/// direkt in a liegt. Ein ganzer Pfad wie `C:\Users\ich` gilt genau, nur am Ende darf noch etwas fehlen.
struct Way {
    above: Vec<Pattern>,
    name: Pattern,
    whole: bool,
    /// auch in den Ordnern darunter
    deep: bool,
    /// beginnt ohne Laufwerk oder Server
    bare: bool,
}

impl Names {
    fn new(text: &str) -> Self {
        if !text.contains(CUT) {
            return Names(vec![Way { above: vec![], name: Pattern::new(text), whole: false, deep: false, bare: false }]);
        }
        Names(text.split('|').filter(|p| !p.trim().is_empty()).map(Way::new).collect())
    }

    /// Passt der Name, egal wo?
    #[cfg(test)]
    fn matches(&self, name: &str) -> bool {
        self.0.iter().any(|w| w.name.matches(name))
    }
}

impl Way {
    fn new(text: &str) -> Self {
        // Windows kopiert Pfade mit Anführungszeichen
        let text = text.trim().trim_matches('"').trim();
        let mut parts: Vec<&str> = text.split(CUT).collect();
        let bare = parts[0].is_empty();
        let whole = bare || parts[0].ends_with(':');
        let last = parts.pop().unwrap_or_default();
        let open = last.is_empty() || last.contains(['*', '?']);
        let above = parts.into_iter().filter(|p| !p.is_empty()).map(|p| if whole { Pattern::whole(p) } else { Pattern::new(p) }).collect();
        Way { above, name: if whole && !open { Pattern::whole(&format!("{last}*")) } else { Pattern::new(last) }, whole, deep: open, bare }
    }

    /// Liegt der Eintrag in den verlangten Ordnern? `top` ist der Pfad des gescannten Ordners.
    fn leads(&self, t: &Tree, i: u32, top: &[String]) -> bool {
        let up = |i: u32| Some(t.nodes[i as usize].parent).filter(|&p| p != t.root);
        let name = |i: u32| t.arena.get(t.nodes[i as usize].name);
        let inside = std::iter::successors(up(i), |&p| up(p));
        if !self.whole {
            let mut way = inside.map(name).chain(top.iter().rev().map(|s| &s[..]));
            loop {
                let mut on = way.clone();
                if self.above.iter().rev().all(|p| on.next().is_some_and(|n| p.matches(n))) {
                    return true;
                }
                if !self.deep || way.next().is_none() {
                    return false;
                }
            }
        }
        let top = if self.bare && top.first().is_some_and(|d| d.ends_with(':')) { &top[1..] } else { top };
        let (want, depth) = (self.above.len(), inside.clone().count());
        let all = top.len() + depth;
        want <= all
            && (self.deep || want == all)
            && self.above.iter().zip(top).all(|(p, n)| p.matches(n))
            && inside.enumerate().all(|(k, i)| self.above.get(all - 1 - k).is_none_or(|p| p.matches(name(i))))
    }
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
        // `*.mp4 |` ist nur halb getippt und heißt noch nicht „alles“
        let some = low.split('|').any(|p| !p.trim().is_empty());
        let one = |p: &str| if p.contains(['*', '?']) { p.to_owned() } else { format!("*{p}*") };
        let all = low.split('|').map(|p| if low.contains('|') { p.trim() } else { p }).filter(|p| !some || !p.is_empty());
        Pattern { any: all.map(|p| one(p).split('*').map(|p| p.as_bytes().to_vec()).collect()).collect() }
    }

    /// Hier gilt der ganze Name, auch ohne Sterne.
    fn whole(text: &str) -> Self {
        Pattern { any: vec![text.to_lowercase().split('*').map(|p| p.as_bytes().to_vec()).collect()] }
    }

    pub fn matches(&self, name: &str) -> bool {
        // Kleinschreiben kostet Speicher; nötig ist es nur bei Umlauten und Ähnlichem
        let check = |text: &[u8]| self.any.iter().any(|parts| check(parts, text));
        if name.is_ascii() { check(name.as_bytes()) } else { check(name.to_lowercase().as_bytes()) }
    }
}

fn check(parts: &[Vec<u8>], mut text: &[u8]) -> bool {
    let (first, rest) = parts.split_first().unwrap();
    let Some(used) = fits(first, text) else { return false };
    text = &text[used..];
    let Some((last, middle)) = rest.split_last() else { return text.is_empty() };
    for part in middle.iter().filter(|p| !p.is_empty()) {
        let Some(end) = starts(text).find_map(|i| Some(i + fits(part, &text[i..])?)) else { return false };
        text = &text[end..];
    }
    last.is_empty() || starts(text).any(|i| text.len() - i >= last.len() && fits(last, &text[i..]) == Some(text.len() - i))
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
        let want = |name: &str, dirs| Wanted { name: Names::new(name), dirs, ..Default::default() };
        let look = |from, w: &Wanted, most| {
            let f = find(&t, from, w, most);
            (f.ids.iter().map(|&i| t.name(i)).collect::<Vec<_>>(), f.count, f.sum)
        };
        assert_eq!(look(t.root, &want("*.tmp", false), 2), (vec!["x.tmp", "z.TMP"], 3, 100_000));
        // der innere cache-Ordner steckt schon im äußeren
        assert_eq!(look(t.root, &want("cache", true), 9), (vec!["cache", "Cache"], 2, 100_000));
        let all = want("wiz-finden*", true);
        assert!(!all.fits(&t, t.root));
        let a = t.kids(t.root)[0];
        assert_eq!(look(a, &want("*.tmp", false), 9).1, 2);
        assert_eq!(look(t.root, &Wanted { min: 40_000, ..want("", false) }, 9).0, ["film.mkv", "x.tmp"]);
        assert_eq!(look(t.root, &Wanted { until: 1000, ..want("", false) }, 9).1, 0);
        assert_eq!(look(t.root, &Wanted { since: 1000, ..want("", false) }, 9).1, 4);
        // etwas auslassen: am eigenen Namen oder an einem Ordner darüber
        let but = |text: &str| look(t.root, &Wanted { dirs: false, ..Wanted::read(text, 0) }, 9);
        assert_eq!(but("*.tmp !y"), (vec!["x.tmp", "z.TMP"], 2, 80_000));
        assert_eq!(but("!cache"), (vec!["film.mkv"], 1, 90_000));
        assert_eq!(but("!*.mkv !b").0, ["x.tmp", "y.tmp"]);
        assert_eq!(but("!wiz-finden*").1, 4, "der gescannte Ordner selbst zählt nicht");
        assert_eq!(types(&t, a), [("mkv", 90_000, 1), ("tmp", 70_000, 2)]);
        // nur in bestimmten Ordnern, egal wie tief und in welcher Richtung die Striche stehen
        let files = |text: &str| {
            let mut v = look(t.root, &Wanted { dirs: false, ..Wanted::read(text, 0) }, 9).0;
            v.sort_unstable();
            v
        };
        assert_eq!(files("cache\\*.tmp"), ["x.tmp", "y.tmp", "z.TMP"]);
        assert_eq!(files("a/cache/"), ["x.tmp", "y.tmp"], "direkt ineinander");
        assert_eq!(files("cache\\cache\\"), ["y.tmp"]);
        assert_eq!(files("a\\*.mkv | b\\"), ["film.mkv", "z.TMP"]);
        assert_eq!(files("*.tmp !a\\cache"), ["z.TMP"]);
        assert_eq!(files("wiz-finden*\\*film*"), ["film.mkv"], "der gescannte Ordner zählt hier mit");
        assert!(files("wiz-finden*\\film").is_empty() && files("a\\film") == ["film.mkv"]);
        assert!(files("film.mkv\\").is_empty() && files("cache\\film").is_empty() && files("b\\cache\\cache\\").is_empty());
        assert!(!Wanted::read("cache\\", 0).dirs && Wanted::read("a\\cache", 0).dirs);
        for i in (0..t.nodes.len() as u32).filter(|&i| i != t.root && t.exists(i)) {
            assert!(Wanted::read(&t.label(i), 0).fits(&t, i), "{} findet sich selbst", t.label(i));
        }
        // ein ganzer Pfad, wie ihn der Explorer kopiert
        let p = |below: &str| top.join(below).display().to_string();
        let hits = |text: &str| look(t.root, &Wanted::read(text, 0), 9).0;
        assert_eq!(hits(&p("a")), ["a"]);
        assert_eq!(hits(&format!("\"{}\"", p("a/cache").to_uppercase())), ["cache"], "nicht auch der darin");
        assert_eq!(files(&p("a/cache/x.t")), ["x.tmp"], "halb getippt");
        assert_eq!(files(&p("a/*.tmp")), ["x.tmp", "y.tmp"]);
        assert_eq!(files(&format!("{}\\", p("a\\cache"))), ["x.tmp", "y.tmp"]);
        assert!(files(&p("cache/x.tmp")).is_empty() && files(&p("c/film.mkv")).is_empty());
    }

    #[test]
    fn zahlen() {
        for (s, n) in [("1.5", 1.5), ("1,5", 1.5), ("1.500", 1500.0), ("1.500,5", 1500.5), ("1.234.567", 1_234_567.0), ("0.125", 0.125), ("7,", 7.0), (".5", 0.5)] {
            assert_eq!(amount(s), Some(n), "{s}");
        }
        for s in ["", ".", "1.2.3", "1,2,3"] {
            assert_eq!(amount(s), None, "{s}");
        }
    }

    #[test]
    fn suchfeld() {
        const NOW: u32 = 2_000_000_000;
        let (mb, day) = (1u64 << 20, 86_400);
        let read = |s: &str| {
            let w = Wanted::read(s, NOW);
            (w.dirs, w.min, w.max, w.since, w.until)
        };
        let all = (false, 0, u64::MAX, 0, u32::MAX);
        assert_eq!(read(""), all);
        for s in ["*.mp4", "film", "a b"] {
            assert_eq!(read(s), (true, all.1, all.2, all.3, all.4));
        }
        for s in [">1gb", "> 1 GB", ">1g", ">1024", ">1024 mb", "  >1,0 Gb ", ">=1 GB", ">= 1gb"] {
            assert_eq!(read(s), (false, 1024 * mb, u64::MAX, 0, u32::MAX), "{s}");
        }
        assert_eq!(read(">1,5 mb <2gb"), (false, 3 * mb / 2, 2048 * mb, 0, u32::MAX));
        for s in [">7 tage", ">1 Woche", ">7ta", ">1w"] {
            assert_eq!(read(s), (false, 0, u64::MAX, 0, NOW - 7 * day), "{s}");
        }
        assert_eq!(read("<2 Tage"), (false, 0, u64::MAX, NOW - 2 * day, u32::MAX));
        assert_eq!(read(">99999 Jahre").4, 0);
        // halb getippt stört nicht, der Name darf vorn und hinten stehen
        for s in [">", "<", "> <", ">x"] {
            assert_eq!(read(s).1, 0, "{s}");
        }
        for s in ["*.mp4 >1 gb", ">1 gb *.mp4", ">1gb   *.mp4  "] {
            let w = Wanted::read(s, NOW);
            assert!(w.dirs && w.min == 1024 * mb && w.name.matches("x.mp4") && !w.name.matches("x.mp3"), "{s}");
        }
        let w = Wanted::read("*.mp4 | *.mkv >5 mb", NOW);
        assert!(w.min == 5 * mb && w.name.matches("a.mkv") && w.name.matches("a.mp4") && !w.name.matches("a.txt"));
        for s in ["*.mp4 !alt !\"Program Files\" >5 mb", "!alt *.mp4 >5 mb !\"program files\"", ">5mb !alt !\"Program Files *.mp4", "!alt !\"program files\"*.mp4 >5 mb"] {
            let w = Wanted::read(s, NOW);
            assert!(w.min == 5 * mb && w.not.len() == 2 && w.not[0].matches("Altes"), "{s}");
            assert_eq!(w.name.matches("x.mp3"), s.ends_with(".mp4"), "{s}");
        }
        // halb getippt, und ein Ausrufezeichen im Namen
        assert!(Wanted::read("film !", NOW).not.is_empty() && Wanted::read("film !", NOW).name.matches("Film.mkv"));
        assert!(Wanted::read("Mamma Mia!", NOW).not.is_empty() && !Wanted::read("!alt", NOW).dirs);
        assert!(!Wanted::read("!alt | !neu", NOW).dirs && Wanted::read("!alt | neu", NOW).dirs);
        for s in ["*.mp4|!alt", "*.mp4 | !alt", "!alt|*.mp4 !neu".split_once('|').unwrap().1] {
            let w = Wanted::read(s, NOW);
            assert!(w.not.len() == 1 && w.name.matches("a.mp4") && !w.name.matches("!alt"), "{s}");
        }
        assert_eq!(Wanted::read("!alt|!neu", NOW).not.len(), 2);
        // andere Schreibweisen der Einheiten; was keine ist, gehört zum Namen
        for (s, min, until, name) in [
            (">1 GiB", 1 << 30, u32::MAX, "egal"), (">1gb*.mp4", 1 << 30, u32::MAX, "x.mp4"), (">2 KiB", 2048, u32::MAX, "egal"),
            (">7 days", 0, NOW - 7 * 86_400, "egal"), (">30 d", 0, NOW - 30 * 86_400, "egal"), (">2w", 0, NOW - 14 * 86_400, "egal"),
            (">100 film.mp4", 100 << 20, u32::MAX, "Film.mp4"), (">100 m.mp4", 100 << 20, u32::MAX, "m.mp4"), (">5 gibson", 5 << 20, u32::MAX, "Gibson"),
        ] {
            let w = Wanted::read(s, NOW);
            assert_eq!((w.min, w.until), (min, until), "{s}");
            assert!(w.name.matches(name), "{s}");
        }
        assert!(!Wanted::read(">1gb*.mp4", NOW).name.matches("gb.txt") && !Wanted::read(">5 gibson", NOW).name.matches("x"));
        let w = Wanted::read("mein >5 film", NOW);
        assert!(w.min == 5 * mb && w.name.matches("Mein Film.mkv"));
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
        for (p, n) in [("*.mp4 | *.MKV", "Film.mkv"), ("*.mp4|film", "Mein Film.avi"), ("*.mp4 |", "a.mp4"), ("|", "x"), ("| *.iso", "a.iso"), ("a b", "xa bx")] {
            assert!(Pattern::new(p).matches(n), "{p} muss auf {n} passen");
        }
        // zufällige Muster gegen die einfachste Art, dasselbe auszurechnen
        fn slow(p: &[char], s: &[char]) -> bool {
            match p.split_first() {
                None => s.is_empty(),
                Some(('*', rest)) => (0..=s.len()).any(|i| slow(rest, &s[i..])),
                Some((c, rest)) => s.split_first().is_some_and(|(x, s)| (*c == '?' || c == x) && slow(rest, s)),
            }
        }
        let mut seed = 1u32;
        let mut any = |n: usize| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as usize % n
        };
        for _ in 0..40_000 {
            let name: String = (0..any(7)).map(|_| ['a', 'b', 'Ü', 'ß', '日', '.'][any(6)]).collect();
            let p: String = (0..1 + any(6)).map(|_| ['a', 'b', 'ü', 'ß', '日', '*', '?', '*'][any(8)]).collect();
            let whole = if p.contains(['*', '?']) { p.clone() } else { format!("*{p}*") };
            let chars = |s: &str| s.to_lowercase().chars().collect::<Vec<_>>();
            assert_eq!(Pattern::new(&p).matches(&name), slow(&chars(&whole), &chars(&name)), "{p} auf {name}");
            // im Suchfeld darf stehen, was will
            let text: String = (0..any(12)).map(|_| ["<", ">", "!", "\"", " ", "1", ",", ".", "gb", "Jahr", "ß", "日", "|", "*", "99999999999999999999"][any(15)]).collect();
            Wanted::read(&text, 5).name.matches(&name);
        }
        for (p, n) in [("*.mp4 | *.mkv", "film.avi"), ("*.mp4 |", "a.mkv"), ("a b|c", "ab"), ("*.mkv", "film.mp4"), ("film?", "film"), ("a*c*e", "abcd"), ("zo??", "Zoë"), ("ab*ba", "aba"), ("?", "")] {
            assert!(!Pattern::new(p).matches(n), "{p} darf nicht auf {n} passen");
        }
    }
}

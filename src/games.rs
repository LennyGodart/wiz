//! Installierte Spiele. Wie sie heißen und wann sie zuletzt liefen, schreibt Steam selbst neben den
//! Ordner mit den Spielen, in `steamapps\appmanifest_<Nummer>.acf`.
use crate::tree::{Tree, CLOUD, LINK};
use crate::{entries, human, sys};
use rayon::prelude::*;
use std::collections::HashMap;
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// Ordner, in denen jedes Spiel seinen eigenen Ordner hat. Sagt der Name allein zu wenig, dahinter der Ordner darüber.
const SHELVES: [(&str, &str); 12] = [
    ("common", "steamapps"), ("Epic Games", ""), ("XboxGames", ""), ("Riot Games", ""), ("EA Games", ""), ("GOG Games", ""), ("Games", "GOG Galaxy"),
    ("games", "Ubisoft Game Launcher"), ("Roberts Space Industries", ""), ("Rockstar Games", ""), ("Origin Games", ""),
    ("Library", "Amazon Games"),
];
/// Hier heißen Ordner genauso, darin liegen aber Spielstände, Mitschnitte und Einstellungen.
const DATA: [&str; 6] = ["Documents", "Dokumente", "Local", "LocalLow", "Roaming", "ProgramData"];
/// Liegt neben den Spielen, ist aber keins.
const TOOLS: [&str; 5] = ["Launcher", "DirectXRedist", "Riot Client", "Social Club", "Steamworks Shared"];
/// Kleiner lohnt sich keine eigene Zeile.
pub const LEAST: u64 = 1 << 30;
pub const HINT: &str = "Am längsten nicht gespielt zuerst";

/// Was Steam über ein Spiel weiß.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Steam {
    /// Nummer bei Steam
    pub app: u32,
    pub name: String,
    /// Ordner unter `steamapps\common`
    pub dir: String,
    /// zuletzt gespielt. 0 heißt nur: seit dem Installieren auf dieser Platte nicht
    pub played: u32,
    /// seit wann es hier liegt, 0 = unbekannt
    pub since: u32,
}

impl Steam {
    /// Seit wann es niemand gestartet hat, 0 = unbekannt.
    pub fn idle(&self) -> u32 {
        if self.played > 0 { self.played } else { self.since }
    }

    pub fn last(&self) -> String {
        let day = |t: u32| sys::fmt_time(t).get(..10).unwrap_or("").to_owned();
        match (self.played, self.since) {
            (0, 0) => String::new(),
            (0, t) => format!("Seit {} nicht gestartet", day(t)),
            (t, _) => format!("Zuletzt gespielt {}", day(t)),
        }
    }
}

/// Zum Sortieren: was am längsten liegt, zuerst, Unbekanntes am Ende.
pub fn order(s: Option<&Steam>) -> u32 {
    s.map(Steam::idle).filter(|&t| t > 0).unwrap_or(u32::MAX)
}

/// Liegt in einem Ordner mit diesem Namen jedes Spiel für sich? `above`: der Ordner darüber.
fn shelf(name: &str, above: impl Fn() -> String) -> bool {
    let data = || DATA.iter().any(|d| d.eq_ignore_ascii_case(&above()));
    SHELVES.iter().any(|s| s.0.eq_ignore_ascii_case(name) && if s.1.is_empty() { !data() } else { s.1.eq_ignore_ascii_case(&above()) })
}

fn tool(name: &str) -> bool {
    TOOLS.iter().any(|n| n.eq_ignore_ascii_case(name))
}

/// Führt dieser Weg in ein Spiel? Dann, an welcher Stelle darin der Ordner des Spiels steht.
pub fn on(way: &[&str]) -> Option<usize> {
    (1..way.len()).find(|&k| shelf(way[k - 1], || way[..k - 1].last().unwrap_or(&"").to_string()) && !tool(way[k]))
}

/// Spiele ab dieser Größe, größte zuerst.
pub fn folders(t: &Tree, least: u64) -> Vec<u32> {
    let end = |p: Option<&Path>| p.and_then(|p| p.file_name()?.to_str().map(str::to_owned)).unwrap_or_default();
    let name = |i: u32| if i == t.root { end(Some(&t.root_path)) } else { t.name(i).to_owned() };
    let above = |i: u32| if i == t.root { end(t.root_path.parent()) } else { name(t.nodes[i as usize].parent) };
    let shelves: Vec<u32> = t.known.par_iter().with_min_len(4096).copied().filter(|&i| t.dir(i).is_some() && shelf(&name(i), || above(i))).collect();
    let mut v: Vec<u32> = shelves.iter().flat_map(|&i| t.kids(i)).copied().filter(|&i| t.is_dir(i) && !tool(t.name(i)) && t.nodes[i as usize].tag & (LINK | CLOUD) == 0 && t.alloc(i) >= least).collect();
    v.sort_by_key(|&i| (std::cmp::Reverse(t.alloc(i)), i));
    v
}

/// Die Bibliotheken von Steam, jede wird nur einmal gelesen.
#[derive(Default)]
pub struct Libraries(HashMap<PathBuf, Vec<Steam>>);

impl Libraries {
    /// Was Steam über das Spiel in diesem Ordner weiß. Von einem alten Eintrag kann noch etwas daliegen, dann
    /// zählt der neuere.
    pub fn find(&mut self, folder: &str) -> Option<Steam> {
        let p = Path::new(folder);
        let name = p.file_name()?;
        let lib = p.parent().filter(|c| c.file_name().is_some_and(|n| n.eq_ignore_ascii_case("common")))?.parent()?;
        self.0.entry(lib.into()).or_insert_with(|| noted(lib)).iter().filter(|g| name.eq_ignore_ascii_case(&g.dir)).max_by_key(|g| (g.played.max(g.since), g.played)).cloned()
    }
}

/// Als Text für Terminal und KI, leer ohne Spiele. `below`: nur, was darunter liegt.
pub fn list(t: &Tree, below: u32, least: u64, most: usize) -> String {
    let mut libs = Libraries::default();
    let mut all: Vec<_> = folders(t, least).into_iter().filter(|&i| t.is_under(i, below)).map(|i| (i, libs.find(&t.label(i)))).collect();
    all.sort_by_key(|g| order(g.1.as_ref()));
    let mut out = String::new();
    if !all.is_empty() {
        let _ = writeln!(out, "Spiele, {} in {}\n  {HINT}. Nicht von Hand löschen, sondern dort deinstallieren, wo sie herkommen", human(all.iter().map(|g| t.alloc(g.0)).sum()), entries(all.len()));
    }
    for (i, s) in all.iter().take(most) {
        let last = s.as_ref().map(Steam::last).filter(|l| !l.is_empty()).map_or(String::new(), |l| format!("  ({l})"));
        let _ = writeln!(out, "{:>12}  {}{last}", human(t.alloc(*i)), t.label(*i));
    }
    if all.len() > most {
        let _ = writeln!(out, "              … {} weitere", all.len() - most);
    }
    out
}

/// Der Reihe nach alles, was in Anführungszeichen steht.
fn quoted(line: &str) -> impl Iterator<Item = String> + '_ {
    let mut rest = line.chars();
    std::iter::from_fn(move || {
        rest.find(|&c| c == '"')?;
        let mut s = String::new();
        loop {
            match rest.next()? {
                '"' => return Some(s),
                '\\' => s.push(rest.next()?),
                c => s.push(c),
            }
        }
    })
}

fn parse(text: &str) -> Option<Steam> {
    let mut g = Steam::default();
    let mut deep = 0;
    for line in text.lines() {
        match line.trim() {
            "{" => deep += 1,
            "}" => deep -= 1,
            // tiefer stehen Einstellungen, die genauso heißen können
            l if deep == 1 => {
                let mut q = quoted(l);
                let (Some(key), Some(v)) = (q.next(), q.next()) else { continue };
                match key.to_ascii_lowercase().as_str() {
                    "appid" => g.app = v.parse().ok()?,
                    "name" => g.name = v,
                    "installdir" => g.dir = v,
                    "lastplayed" => g.played = v.parse().unwrap_or(0),
                    _ => {}
                }
            }
            _ => {}
        }
    }
    (g.app != 0 && !g.dir.is_empty()).then_some(g)
}

/// Alle Spiele, die in diesem `steamapps` vermerkt sind.
fn noted(steamapps: &Path) -> Vec<Steam> {
    let files = std::fs::read_dir(steamapps).into_iter().flatten().flatten();
    let mine = files.filter(|f| f.file_name().to_str().is_some_and(|n| n.starts_with("appmanifest_") && n.ends_with(".acf")));
    mine.filter_map(|f| {
        let mut g = parse(&std::fs::read_to_string(f.path()).ok()?)?;
        let made = f.metadata().and_then(|m| m.created()).ok();
        g.since = made.and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as u32);
        Some(g)
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `Dokumente\Rockstar Games\GTA V` heißt wie ein Spiel, enthält aber die eigenen Clips.
    #[test]
    fn eigene_daten_sind_kein_spiel() {
        let top = std::env::temp_dir().join(format!("wiz-regal-{}", std::process::id()));
        for p in ["Programme/Rockstar Games/GTA V", "Documents/Rockstar Games/GTA V", "Local/Rockstar Games/GTA V", "Programme/Rockstar Games/Launcher"] {
            std::fs::create_dir_all(top.join(p)).unwrap();
            std::fs::write(top.join(p).join("daten"), vec![1; 9000]).unwrap();
        }
        let t = crate::scan(top.to_str().unwrap(), &crate::Progress::default()).unwrap();
        let found: Vec<_> = folders(&t, 5000).into_iter().map(|i| t.label(i)).collect();
        std::fs::remove_dir_all(&top).unwrap();
        assert!(found.len() == 1 && found[0].contains("Programme") && found[0].ends_with("GTA V"), "{found:?}");
    }

    #[test]
    fn lesen() {
        let top = std::env::temp_dir().join(format!("wiz-steam-{}", std::process::id()));
        let d = top.join("steamapps");
        for p in ["Gross", "Alt", "Fremd", "Steamworks Shared"] {
            std::fs::create_dir_all(d.join("common").join(p)).unwrap();
            std::fs::write(d.join("common").join(p).join("daten"), vec![1; 9000]).unwrap();
        }
        let text = |id: &str, more: &str| format!("\"AppState\"\n{{\n\t\"appid\"\t\t\"{id}\"\n{more}\t\"UserConfig\"\n\t{{\n\t\t\"name\"\t\t\"falsch\"\n\t}}\n}}\n");
        let put = |n: &str, s: String| std::fs::write(d.join(n), s).unwrap();
        put("appmanifest_70.acf", text("70", "\t\"name\"\t\t\"Das \\\"große\\\" Spiel\"\n\t\"installdir\"\t\t\"Gross\"\n\t\"LastPlayed\"\t\t\"1700000000\"\n"));
        put("appmanifest_71.acf", text("71", "\t\"installdir\"\t\t\"Alt\"\n"));
        put("appmanifest_72.acf", text("72", ""));
        put("appmanifest_69.acf", text("69", "\t\"installdir\"\t\t\"gross\"\n\t\"LastPlayed\"\t\t\"1600000000\"\n"));
        put("appmanifest_73.acf", "\"AppState\"\n{\n\t\"appid\"\t\"7".into());
        put("libraryfolders.vdf", text("74", "\t\"installdir\"\t\t\"Nein\"\n"));
        // zwei Einträge für denselben Ordner: der alte zählt nicht
        assert_eq!(Libraries::default().find(d.join("common/Gross").to_str().unwrap()).unwrap().app, 70);
        // in welcher Reihenfolge das Laufwerk sie nennt, ist egal. Neu installiert und noch nie gespielt ist
        // neuer als vor Jahren gespielt, am selben Tag installiert zählt das gespielte
        let one = |app, played, since| Steam { app, played, since, dir: "Gross".into(), ..Default::default() };
        for (a, b) in [(one(70, 5, 9), one(69, 3, 9)), (one(75, 0, 9), one(70, 5, 6)), (one(70, 5, 9), one(75, 0, 9))] {
            for v in [vec![a.clone(), b.clone()], vec![b, a.clone()]] {
                assert_eq!(Libraries(HashMap::from([(d.clone(), v)])).find(d.join("common/Gross").to_str().unwrap()), Some(a.clone()));
            }
        }
        std::fs::remove_file(d.join("appmanifest_69.acf")).unwrap();
        let mut all = noted(&d);
        all.sort_by_key(|g| g.app);
        let t = crate::scan(top.to_str().unwrap(), &crate::Progress::default()).unwrap();
        let text = list(&t, t.root, 5000, 2);
        assert!(text.contains("in 3 Einträgen") && text.contains("1 weitere"), "{text}");
        assert!(text.contains("Gross  (Zuletzt gespielt 14.11.2023)") || text.contains("Gross  (Zuletzt gespielt 15.11.2023)"), "{text}");
        assert!(list(&t, t.root, 1 << 20, 2).is_empty());
        std::fs::remove_dir_all(&top).unwrap();
        assert_eq!(all.len(), 2, "{all:?}");
        assert_eq!((all[0].name.as_str(), all[0].dir.as_str(), all[0].played), ("Das \"große\" Spiel", "Gross", 1_700_000_000));
        assert_eq!((all[1].name.as_str(), all[1].dir.as_str(), all[1].played), ("", "Alt", 0));
        assert!(cfg!(not(windows)) || all[0].since > 1_700_000_000);
        assert!(noted(&d).is_empty());
    }
}

//! Spiele von Steam: wie sie heißen und wann sie zuletzt liefen. Beides schreibt Steam selbst neben
//! den Ordner mit den Spielen, in `steamapps\appmanifest_<Nummer>.acf`.
use std::path::Path;
use std::time::UNIX_EPOCH;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Game {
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

fn parse(text: &str) -> Option<Game> {
    let mut g = Game::default();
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
pub fn games(steamapps: &Path) -> Vec<Game> {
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

    #[test]
    fn lesen() {
        let d = std::env::temp_dir().join(format!("wiz-steam-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let text = |id: &str, more: &str| format!("\"AppState\"\n{{\n\t\"appid\"\t\t\"{id}\"\n{more}\t\"UserConfig\"\n\t{{\n\t\t\"name\"\t\t\"falsch\"\n\t}}\n}}\n");
        let put = |n: &str, s: String| std::fs::write(d.join(n), s).unwrap();
        put("appmanifest_70.acf", text("70", "\t\"name\"\t\t\"Das \\\"große\\\" Spiel\"\n\t\"installdir\"\t\t\"Gross\"\n\t\"LastPlayed\"\t\t\"1700000000\"\n"));
        put("appmanifest_71.acf", text("71", "\t\"installdir\"\t\t\"Alt\"\n"));
        put("appmanifest_72.acf", text("72", ""));
        put("appmanifest_73.acf", "\"AppState\"\n{\n\t\"appid\"\t\"7".into());
        put("libraryfolders.vdf", text("74", "\t\"installdir\"\t\t\"Nein\"\n"));
        let mut all = games(&d);
        all.sort_by_key(|g| g.app);
        std::fs::remove_dir_all(&d).unwrap();
        assert_eq!(all.len(), 2, "{all:?}");
        assert_eq!((all[0].name.as_str(), all[0].dir.as_str(), all[0].played), ("Das \"große\" Spiel", "Gross", 1_700_000_000));
        assert_eq!((all[1].name.as_str(), all[1].dir.as_str(), all[1].played), ("", "Alt", 0));
        assert!(cfg!(not(windows)) || all[0].since > 1_700_000_000);
        assert!(games(&d).is_empty());
    }
}

//! Was ist das? Kurze Erklärungen zu Dateien und Ordnern, die groß sind und nach nichts aussehen.
use crate::Tree;
use std::path::Component;

const PAGING: (&str, bool, &str) = ("/pagefile.sys", false, "Auslagerungsdatei von Windows. Einstellbar unter „Virtueller Arbeitsspeicher“");
const RESTORE: (&str, bool, &str) = ("/System Volume Information", true, "Wiederherstellungspunkte von Windows. Einstellbar unter „Computerschutz“");

/// Mit `/` vorn ab der Wurzel des Laufwerks, sonst überall. `*` steht für jeden Namen, `|` trennt
/// mehrere. `true` = gilt auch für alles, was darin liegt.
const KNOWN: &[(&str, bool, &str)] = &[
    PAGING,
    ("/swapfile.sys", false, "Auslagerungsdatei für Apps aus dem Store"),
    ("/hiberfil.sys", false, "Für Ruhezustand und Schnellstart. Weg geht sie nur mit „powercfg /h off“ als Admin"),
    ("/$MFT|$MFTMirr|$LogFile|$Bitmap|$Boot|$Secure|$UpCase|$AttrDef|$Volume|$BadClus|$Extend", true, "Gehört zum Dateisystem selbst"),
    RESTORE,
    ("/Windows/WinSxS", true, "Vorrat für Updates und Reparaturen. Nie von Hand löschen"),
    ("/Windows/Installer", true, "Gebraucht, um Programme zu reparieren und zu entfernen. Nie von Hand löschen"),
    ("/Windows/System32/DriverStore", true, "Vorrat an Treibern. Nie von Hand löschen"),
    ("/Windows/System32/drivers", true, "Treiber, die Windows gerade benutzt. Nie von Hand löschen"),
    ("/Windows/System32/config", true, "Einstellungen von Windows und den Benutzerkonten (Registrierung). Nie von Hand löschen"),
    ("/Windows/servicing", true, "Gebraucht für Updates von Windows. Nie von Hand löschen"),
    ("/ProgramData/Package Cache", true, "Gebraucht, um Programme zu reparieren und zu entfernen. Nie von Hand löschen"),
    ("/ProgramData", false, "Gemeinsame Daten von Programmen"),
    ("/Recovery", false, "Gebraucht, um Windows wiederherzustellen"),
    ("/Users/*/AppData", false, "Daten und Einstellungen von Programmen"),
    ("/Users/*/AppData/Local/Packages", false, "Daten von Apps aus dem Store"),
    ("/Users/*/AppData/Local/Temp", false, "Temporäre Dateien von Programmen. Was alt ist, zeigt „Aufräumen“"),
    ("MobileSync/Backup", true, "Sicherungen von iPhone und iPad"),
    ("ext4.vhdx", false, "Festplatte eines Linux in Windows (WSL). Sie wächst mit, wird aber nicht von selbst kleiner"),
    ("docker_data.vhdx", false, "Festplatte von Docker. Sie wächst mit, wird aber nicht von selbst kleiner"),
    ("/swapfile|swap.img", false, "Auslagerungsdatei von Linux"),
    ("/var/log/journal", true, "Protokolle des Systems. Kleiner mit „journalctl --vacuum-size=200M“"),
    ("docker|@docker/overlay2", true, "Images und Container von Docker. Nie von Hand löschen, das macht „docker system prune“"),
    ("docker|@docker/volumes", true, "Daten der Container von Docker. Nicht löschen"),
];

/// Ein Satz dazu, was dieser Eintrag ist, oder der bekannte Ordner, in dem er liegt.
pub fn about(t: &Tree, i: u32) -> Option<String> {
    let (inside, text) = look(t, i)?;
    Some(inside.map_or_else(|| text.to_string(), |name| format!("{name}: {text}")))
}

/// Nur, wenn der Eintrag selbst bekannt ist, nicht bloß der Ordner, in dem er liegt.
pub fn itself(t: &Tree, i: u32) -> Option<&'static str> {
    look(t, i).filter(|x| x.0.is_none()).map(|x| x.1)
}

/// Wo sich in Windows einstellen lässt, wie groß das wird: Beschriftung und was zu öffnen ist.
pub fn settings(t: &Tree, i: u32) -> Option<(&'static str, String)> {
    let windows = std::env::var("SystemRoot").ok().filter(|_| cfg!(windows) && !t.is_remote())?;
    let (text, exe) = match itself(t, i)? {
        x if x == PAGING.2 => ("Größe einstellen …", "Performance"),
        x if x == RESTORE.2 => ("Computerschutz öffnen …", "Protection"),
        _ => return None,
    };
    Some((text, format!(r"{windows}\System32\SystemProperties{exe}.exe")))
}

fn look(t: &Tree, mut i: u32) -> Option<(Option<String>, &'static str)> {
    let mut way: Vec<&str> = Vec::new();
    while i != t.root && way.len() < 4096 {
        way.push(t.name(i));
        i = t.nodes[i as usize].parent;
    }
    // auf Servern steht vorn der Name des Servers, danach kommt der Pfad
    let top = t.root_path.to_str()?;
    let top = if t.is_remote() { top.split_once(':')?.1 } else { top };
    way.extend(std::path::Path::new(top).components().rev().filter_map(|c| if let Component::Normal(n) = c { n.to_str() } else { None }));
    way.reverse();
    (1..=way.len()).rev().find_map(|end| {
        let itself = end == way.len();
        let (_, _, text) = KNOWN.iter().find(|(place, deep, _)| (*deep || itself) && at(place, &way[..end]))?;
        Some(((!itself).then(|| way[end - 1].to_string()), *text))
    })
}

fn at(place: &str, way: &[&str]) -> bool {
    let (place, whole) = place.strip_prefix('/').map_or((place, false), |p| (p, true));
    let steps = place.split('/').count();
    let fits = |want: &str, name: &str| want == "*" || want.split('|').any(|w| w.eq_ignore_ascii_case(name));
    way.len() >= steps && (!whole || way.len() == steps) && place.split('/').zip(&way[way.len() - steps..]).all(|(want, name)| fits(want, name))
}

#[cfg(test)]
mod tests {
    use super::at;

    #[test]
    fn orte() {
        assert!(at("/pagefile.sys", &["PageFile.sys"]) && !at("/pagefile.sys", &["alt", "pagefile.sys"]) && !at("/pagefile.sys", &[]));
        assert!(at("ext4.vhdx", &["a", "b", "ext4.vhdx"]) && at("ext4.vhdx", &["ext4.vhdx"]));
        assert!(at("docker|@docker/overlay2", &["volume1", "@docker", "overlay2"]) && !at("docker|@docker/overlay2", &["overlay2"]));
        assert!(at("/Users/*/AppData", &["Users", "ich", "AppData"]) && !at("/Users/*/AppData", &["Users", "AppData"]));
    }
}

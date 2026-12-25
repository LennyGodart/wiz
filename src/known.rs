//! Was ist das? Kurze Erklärungen zu Dateien und Ordnern, die groß sind und nach nichts aussehen.
use crate::Tree;
use std::path::Component;

const PAGING: (&str, bool, &str) = ("/pagefile.sys", false, "Auslagerungsdatei von Windows. Einstellbar in den erweiterten Systemeinstellungen unter „Virtueller Arbeitsspeicher“");
const RESTORE: (&str, bool, &str) = ("/System Volume Information", true, "Wiederherstellungspunkte von Windows. Einstellbar unter „Computerschutz“");

/// Mit `/` vorn ab der Wurzel des Laufwerks, sonst überall. `*` steht für jeden Namen, `|` trennt
/// mehrere. `true` = gilt auch für alles, was darin liegt.
const KNOWN: &[(&str, bool, &str)] = &[
    PAGING,
    ("/swapfile.sys", false, "Auslagerungsdatei für Apps aus dem Store"),
    ("/hiberfil.sys", false, "Für Ruhezustand und Schnellstart. Weg geht sie nur im Terminal als Admin, mit „powercfg /h off“"),
    ("/$MFT|$MFTMirr|$LogFile|$Bitmap|$Boot|$Secure|$UpCase|$AttrDef|$Volume|$BadClus|$Extend", true, "Gehört zum Dateisystem selbst"),
    RESTORE,
    ("/Windows/WinSxS", true, "Vorrat für Updates und Reparaturen. Nie von Hand löschen"),
    ("/Windows/Installer", true, "Gebraucht, um Programme zu reparieren und zu entfernen. Nie von Hand löschen"),
    ("/Windows/System32/DriverStore", true, "Vorrat an Treibern. Nie von Hand löschen"),
    ("/Windows/System32/drivers", true, "Treiber, die Windows gerade benutzt. Nie von Hand löschen"),
    ("/Windows/System32/config", true, "Einstellungen von Windows und den Benutzerkonten (Registrierung). Nie von Hand löschen"),
    ("/Windows/servicing", true, "Gebraucht für Updates von Windows. Nie von Hand löschen"),
    ("/ProgramData/Package Cache", true, "Gebraucht, um Programme zu reparieren und zu entfernen. Nie von Hand löschen"),
    ("/ProgramData/Microsoft/Search", true, "Verzeichnis der Windows-Suche. Kleiner wird es mit weniger Ordnern in den „Indizierungsoptionen“"),
    ("/ProgramData", false, "Gemeinsame Daten von Programmen"),
    ("/Program Files/WindowsApps", false, "Apps aus dem Store. Entfernen geht in den Windows-Einstellungen unter „Apps“"),
    ("/Recovery", false, "Gebraucht, um Windows wiederherzustellen"),
    ("/Users/*/AppData", false, "Daten und Einstellungen von Programmen"),
    ("/Users/*/AppData/Local/Packages", false, "Daten von Apps aus dem Store"),
    ("/Users/*/AppData/Local/Temp", false, "Temporäre Dateien von Programmen. Was alt ist, zeigt „Aufräumen“"),
    ("AppData/Local/Microsoft/Outlook", true, "Postfächer von Outlook. Nicht von Hand löschen"),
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
#[cfg(windows)]
pub fn settings(t: &Tree, i: u32) -> Option<(&'static str, String)> {
    let (text, exe) = match itself(t, i).filter(|_| !t.is_remote())? {
        x if x == PAGING.2 => ("Größe einstellen …", "Performance"),
        x if x == RESTORE.2 => ("Computerschutz öffnen …", "Protection"),
        _ => return None,
    };
    Some((text, crate::sys::system_dir().join(format!("SystemProperties{exe}.exe")).display().to_string()))
}

#[cfg(not(windows))]
pub fn settings(_: &Tree, _: u32) -> Option<(&'static str, String)> {
    None
}

/// Gehört das zu einem Spiel, einem Programm oder zum System? Ein Satz dazu, was beim Löschen passiert.
pub fn owner(t: &Tree, i: u32) -> Option<String> {
    part(&way(t, i)?, t.is_dir(i))
}

fn part(way: &[&str], dir: bool) -> Option<String> {
    let is = |k: usize, name: &str| way.get(k).is_some_and(|w| w.eq_ignore_ascii_case(name));
    let last = way.len() - 1;
    // eine einzelne Datei neben den Spielen oder Programmen gehört zu keinem davon
    if let Some(k) = crate::games::on(way).filter(|&k| k < last || dir) {
        let by = if way[..k].iter().any(|w| w.eq_ignore_ascii_case("steamapps")) { "in Steam " } else { "" };
        return Some(if k == last { format!("Ein ganzes Spiel. Besser {by}deinstallieren") } else { format!("Gehört zum Spiel {}. Danach startet es vielleicht nicht mehr. Besser das ganze Spiel {by}deinstallieren", way[k]) });
    }
    if !cfg!(windows) {
        return (is(0, "usr") && !is(1, "local")).then(|| "Gehört zum System oder zu einem Programm. Besser über die Paketverwaltung entfernen".into());
    }
    let program = if is(0, "Program Files") || is(0, "Program Files (x86)") { 1 } else { 5 };
    if program == 1 || is(0, "Users") && is(2, "AppData") && is(3, "Local") && is(4, "Programs") {
        let name = way.get(program).filter(|_| program < last || dir)?;
        let many = ["Common Files", "WindowsApps", "WindowsPowerShell"].iter().any(|n| n.eq_ignore_ascii_case(name));
        return Some(format!("Gehört zu {}. Besser in den Windows-Einstellungen unter „Apps“ deinstallieren", if many { "einem installierten Programm" } else { name }));
    }
    let loose = ["Temp", "Logs", "Minidump", "MEMORY.DMP", "LiveKernelReports", "SoftwareDistribution", "Prefetch"];
    (is(0, "Windows") && !loose.iter().any(|n| is(1, n))).then(|| "Gehört zu Windows. Danach geht vielleicht etwas nicht mehr".into())
}

/// Alle Namen auf dem Weg dorthin, ohne das Laufwerk.
fn way(t: &Tree, mut i: u32) -> Option<Vec<&str>> {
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
    Some(way).filter(|w| !w.is_empty())
}

fn look(t: &Tree, i: u32) -> Option<(Option<String>, &'static str)> {
    let way = way(t, i)?;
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
    use super::{at, part};

    #[test]
    fn wozu_es_gehoert() {
        let of = |path: &str, dir: bool| part(&path.split('/').collect::<Vec<_>>(), dir).unwrap_or_default();
        let game = "Program Files (x86)/Steam/steamapps/common/Phasmophobia";
        assert!(of(&format!("{game}/daten/a.resS"), false).starts_with("Gehört zum Spiel Phasmophobia. "));
        assert!(of(game, true).starts_with("Ein ganzes Spiel"));
        assert_eq!(of("Spiele/steamapps/common/liste.txt", false) + &of("Users/ich/Documents/Rockstar Games/GTA V/a", false) + &of("Users/ich/a", false), "");
        if cfg!(windows) {
            assert!(of("Program Files/7-Zip/7z.dll", false).starts_with("Gehört zu 7-Zip. "));
            assert!(of("Program Files/Common Files/x", true).starts_with("Gehört zu einem installierten Programm. "));
            assert!(of("Users/ich/AppData/Local/Programs/Wiz/a", false).starts_with("Gehört zu Wiz. "));
            assert_eq!(of("Program Files/lose.txt", false) + &of("Users/ich/AppData/Local/Programs", true) + &of("Windows/Temp/x", false), "");
            assert!(of("Windows/Fonts/a.ttf", false).starts_with("Gehört zu Windows"));
        } else {
            assert!(!of("usr/lib/x.so", false).is_empty() && of("usr/local/x", false).is_empty());
        }
    }

    #[test]
    fn orte() {
        assert!(at("/pagefile.sys", &["PageFile.sys"]) && !at("/pagefile.sys", &["alt", "pagefile.sys"]) && !at("/pagefile.sys", &[]));
        assert!(at("ext4.vhdx", &["a", "b", "ext4.vhdx"]) && at("ext4.vhdx", &["ext4.vhdx"]));
        assert!(at("docker|@docker/overlay2", &["volume1", "@docker", "overlay2"]) && !at("docker|@docker/overlay2", &["overlay2"]));
        assert!(at("/Users/*/AppData", &["Users", "ich", "AppData"]) && !at("/Users/*/AppData", &["Users", "AppData"]));
    }
}

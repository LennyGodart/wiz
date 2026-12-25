//! Bekannte Platzfresser: was sich von selbst wieder anlegt oder niemand mehr braucht. Gelesen wird
//! nur der fertige Baum, gelöscht wird hier nichts.
use crate::{sys, Tree};
use rayon::prelude::*;
use std::borrow::Cow;
use std::collections::HashSet;
use std::path::Component;

/// Wie sich eine Gruppe entfernen lässt.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum How {
    /// wie jede andere Datei
    Delete,
    /// nur den Inhalt, der Ordner selbst bleibt samt seinen Rechten
    Empty,
    /// geschützt, das kann nur die Speicherbereinigung von Windows
    Windows,
    /// wie jede andere Datei, aber nur einzeln: Darunter ist auch Eigenes
    Pick,
}

pub struct Group {
    pub name: &'static str,
    /// was es ist und was nach dem Löschen passiert
    pub hint: &'static str,
    pub how: How,
    /// größte zuerst
    pub ids: Vec<u32>,
    pub sum: u64,
    /// steht hier nur, weil sich so viele Tage nichts daran geändert hat, 0: egal
    pub age: u32,
    /// daneben liegt noch so viel, das jünger ist
    pub young: u64,
}

impl Group {
    /// Was darunter steht. Bei viel Jüngerem auch das, sonst sieht es aus, als hätte wiz etwas übersehen.
    pub fn text(&self, size: impl Fn(u64) -> String) -> String {
        if self.young < 1 << 30 { self.hint.into() } else { format!("Reste, seit einer Woche nicht verändert. {} daneben sind jünger", size(self.young)) }
    }
}

/// Sehr große Auslagerungsdatei: Name, Erklärung. Windows lässt sie bis zum Dreifachen des Arbeitsspeichers wachsen.
const PAGING: (&str, &str) = ("Sehr große Auslagerungsdatei", "Kleiner einstellbar unter „Erweitert“, „Virtueller Arbeitsspeicher“");

/// Kleineres lohnt keine eigene Zeile.
const LEAST: u64 = 1 << 20;
/// Hier zählt auch Kleines: Davon liegen oft Tausende da und bremsen jeden Scan. In Windows/Temp fehlen meist die Rechte.
const CRUMBS: &str = if cfg!(windows) { "Users/*/AppData/Local/Temp/*" } else { "" };
const TEMP: &str = "Temporäre Dateien";
const DAY: u32 = 86_400;

/// Feste Orte ab der Wurzel des Laufwerks. `*` steht für jeden Namen, `*-ende` für jeden mit diesem
/// Ende, `|` trennt mehrere.
struct Places {
    name: &'static str,
    hint: &'static str,
    how: How,
    /// so viele Tage nicht verändert
    age: u32,
    /// nur mit diesen Endungen
    ext: &'static [&'static str],
    at: &'static [&'static str],
}

const CACHE: (&str, &str) = ("Zwischenspeicher von Programmen", "Browser und Programme legen ihn neu an. Vorher schließen, sonst in Benutzung");
const PACKAGES: (&str, &str) = ("Paketspeicher für Entwickler", "npm, pip, Cargo und andere laden beim nächsten Bau wieder aus dem Internet");
const MODELS: (&str, &str) = ("KI-Modelle im Zwischenspeicher", "Hugging Face, PyTorch und Whisper laden sie beim nächsten Gebrauch wieder herunter");
const DUMPS: (&str, &str) = ("Absturzberichte", "Hilft nur, solange jemand den Absturz untersucht");
const BIN: (&str, &str) = ("Papierkorb", "Gelöschtes, das noch Platz belegt. Von hier ist es endgültig weg");

#[cfg(windows)]
const PLACES: &[Places] = &[
    Places { name: BIN.0, hint: BIN.1, how: How::Delete, age: 0, ext: &[], at: &["$Recycle.Bin/*/*"] },
    Places {
        name: TEMP,
        hint: "Reste von Programmen, seit mindestens einer Woche nicht verändert",
        how: How::Delete,
        age: 7,
        ext: &[],
        // WinGet sammelt darin die Installer aller Programme, einer davon ist fast immer frisch
        at: &["Users/*/AppData/Local/Temp/*", "Users/*/AppData/Local/Temp/WinGet/*", "Windows/Temp/*"],
    },
    Places {
        name: CACHE.0,
        hint: CACHE.1,
        how: How::Empty,
        age: 0,
        ext: &[],
        at: &[
            "Users/*/AppData/Local/Mozilla/Firefox/Profiles/*/cache2",
            // nur das Gehörte, die Downloads liegen in Storage
            "Users/*/AppData/Local/Spotify/Data",
            "Users/*/AppData/Local/Packages/SpotifyAB.SpotifyMusic_zpdnekdrzrea0/LocalCache/Spotify/Data",
            // nicht caches: Daran hängen die alten Stände der Local History
            "Users/*/AppData/Local/JetBrains/*/index",
            "Users/*/AppData/Roaming/Adobe/Common/Media Cache|Media Cache Files|Peak Files",
            // nicht alles darin: Unter Content.Outlook liegen geöffnete Anhänge
            "Users/*/AppData/Local/Microsoft/Windows/INetCache/IE|Low",
            "Users/*/AppData/Roaming/*/CachedData|CachedExtensionVSIXs",
        ],
    },
    Places {
        name: "Daten von FiveM-Servern",
        hint: "Alte Clips vom Rockstar Editor gehen danach nicht mehr. Sonst kommt alles wieder",
        how: How::Empty,
        age: 0,
        ext: &[],
        // nui-storage nicht: Dort merken sich die Server Einstellungen
        at: &["Users/*/AppData/Local/FiveM/FiveM.app/data/server-cache-priv", "Users/*/AppData/Local/RedM/RedM.app/data/server-cache-priv"],
    },
    Places {
        name: "Zwischenspeicher der Grafikkarte",
        hint: "Entsteht beim Spielen neu. Der nächste Start eines Spiels dauert einmal länger",
        how: How::Empty,
        age: 0,
        ext: &[],
        at: &[
            "Users/*/AppData/Local/D3DSCache",
            "Users/*/AppData/Local/NVIDIA/DXCache|GLCache",
            "Users/*/AppData/LocalLow/NVIDIA/DXCache",
            "Users/*/AppData/LocalLow/NVIDIA/PerDriverVersion/DXCache",
            "Users/*/AppData/Local/AMD/DxCache|DxcCache|Dx9Cache|VkCache|GLCache",
            "ProgramData/NVIDIA Corporation/NV_Cache",
            // Tasten und Einstellungen liegen im Spielordner, GraphicsSettings daneben bleibt
            "Users/*/AppData/Local/star citizen/*/shaders|vulkanshadercache",
        ],
    },
    Places {
        name: PACKAGES.0,
        hint: PACKAGES.1,
        how: How::Empty,
        age: 0,
        ext: &[],
        at: &[
            "Users/*/AppData/Local/npm-cache|pnpm-cache|go-build",
            "Users/*/AppData/Local/pip|Yarn|uv|electron|electron-builder|node-gyp/Cache",
            "Users/*/AppData/Local/vcpkg/archives",
            "Users/*/AppData/Local/zig",
            "Users/*/.bun/install/cache",
            "Users/*/go/pkg/mod",
            "Users/*/AppData/Local/NuGet/v3-cache|plugins-cache",
            "Users/*/AppData/Local/Composer",
            "Users/*/AppData/Local/UnrealEngine/Common/DerivedDataCache",
            "Users/*/.nuget/packages",
            "Users/*/.gradle/caches",
            "Users/*/.cargo/registry/cache|src",
        ],
    },
    Places {
        name: MODELS.0,
        hint: MODELS.1,
        how: How::Empty,
        age: 0,
        ext: &[],
        at: &["Users/*/.cache/huggingface/hub|xet|datasets", "Users/*/.cache/torch/hub", "Users/*/.cache/whisper"],
    },
    Places {
        name: DUMPS.0,
        hint: DUMPS.1,
        how: How::Empty,
        age: 0,
        ext: &[],
        at: &[
            "Users/*/AppData/Local/CrashDumps",
            "Users/*/AppData/Local/Microsoft/Windows/WER/*",
            "ProgramData/Microsoft/Windows/WER/*",
            "Users/*/AppData/Local/FiveM/FiveM.app/crashes",
            "Windows/MEMORY.DMP|Minidump|LiveKernelReports",
        ],
    },
    Places {
        name: "Alte Installationsdateien",
        hint: "Kurz durchsehen, auch Programme ohne Installation liegen hier. Älter als einen Monat",
        how: How::Delete,
        age: 30,
        ext: &["exe", "msi", "msix", "msixbundle", "appx"],
        at: &["Users/*/Downloads/*", "Downloads/*"],
    },
    Places {
        name: "Ausgepackte Grafiktreiber",
        hint: "Älter als einen Monat, NVIDIA bietet sie weiter an",
        how: How::Delete,
        age: 30,
        ext: &[],
        at: &[
            "NVIDIA/DisplayDriver/*",
            // was die NVIDIA App herunterlädt und auspackt
            "ProgramData/NVIDIA Corporation/NVIDIA App/UpdateFramework/ota-artifacts/*/*",
            "ProgramData/NVIDIA Corporation/NVIDIA App/UpdateFramework/ota-artifacts/*/post-processing/*",
        ],
    },
    Places {
        name: "Liegen gebliebene Updates",
        hint: "Schon installiert. Das nächste Update lädt etwas mehr herunter",
        how: How::Delete,
        age: 14,
        ext: &[],
        // nicht pending daneben: Das wartet vielleicht noch auf den nächsten Start
        at: &["Users/*/AppData/Local/*-updater/installer.exe"],
    },
    Places {
        name: "Reste von Windows-Updates",
        hint: "Entfernt nur die Speicherbereinigung von Windows",
        how: How::Windows,
        age: 0,
        ext: &[],
        at: &[
            "Windows.old|$WINDOWS.~BT|$Windows.~WS",
            "Windows/SoftwareDistribution/Download|DeliveryOptimization",
            "Windows/ServiceProfiles/NetworkService/AppData/Local/Microsoft/Windows/DeliveryOptimization/Cache",
        ],
    },
];

#[cfg(not(windows))]
const PLACES: &[Places] = &[
    Places { name: BIN.0, hint: BIN.1, how: How::Empty, age: 0, ext: &[], at: &["home/*/.local/share/Trash", "root/.local/share/Trash"] },
    Places {
        name: PACKAGES.0,
        hint: PACKAGES.1,
        how: How::Empty,
        age: 0,
        ext: &[],
        at: &["home/*/.cache/pip|go-build|yarn|uv|pnpm", "home/*/.npm/_cacache", "home/*/.nuget/packages", "home/*/.gradle/caches", "home/*/.cargo/registry/cache|src", "var/cache/apt|dnf|libdnf5|pacman|zypp"],
    },
    Places { name: MODELS.0, hint: MODELS.1, how: How::Empty, age: 0, ext: &[], at: &["home/*/.cache/huggingface/hub|xet|datasets", "root/.cache/huggingface/hub|xet|datasets"] },
    Places { name: CACHE.0, hint: CACHE.1, how: How::Empty, age: 0, ext: &[], at: &["home/*/.cache/*", "root/.cache/*"] },
    Places { name: DUMPS.0, hint: DUMPS.1, how: How::Delete, age: 0, ext: &[], at: &["var/crash/*", "var/lib/systemd/coredump/*"] },
];

/// Stehen unter Linux in `~/.cache`, entstehen aber nicht alle von selbst neu: die Anmeldung bei Hugging Face, was
/// rclone noch nicht hochgeladen hat, der lokale Verlauf von JetBrains und Android Studio, Unterhaltungen mit
/// LM Studio, Umgebungen von Poetry und die Browser von Playwright.
const NOT_JUST_CACHE: [&str; 7] = ["huggingface", "rclone", "JetBrains", "Google", "lm-studio", "pypoetry", "ms-playwright"];

fn same(a: &str, b: &str) -> bool {
    if cfg!(windows) { a.eq_ignore_ascii_case(b) } else { a == b }
}

/// Knoten an einem festen Ort, auch wenn nur ein Teil des Laufwerks gescannt wurde.
fn locate(t: &Tree, place: &str) -> Vec<u32> {
    let above: Vec<_> = t.root_path.components().filter_map(|c| if let Component::Normal(n) = c { n.to_str() } else { None }).collect();
    let fits = |want: &str, name: &str| want.split('|').any(|w| match w.strip_prefix('*') {
        Some(end) => name.len().checked_sub(end.len()).and_then(|at| name.get(at..)).is_some_and(|tail| same(tail, end)),
        None => same(w, name),
    });
    let mut steps = place.split('/');
    if !above.iter().all(|name| steps.next().is_some_and(|s| fits(s, name))) {
        return vec![];
    }
    let mut now = vec![t.root];
    for step in steps {
        now = now.into_iter().flat_map(|d| t.kids(d)).copied().filter(|&k| fits(step, t.name(k))).collect();
    }
    now.retain(|&i| i != t.root);
    now
}

/// Gibt es in diesem Ordner etwas, dessen Name passt?
fn has(t: &Tree, dir: u32, test: impl Fn(&str) -> bool) -> bool {
    t.kids(dir).iter().any(|&k| test(t.name(k)))
}

/// Hier liegen Programme und Spiele, keine eigenen Dateien.
const FOREIGN: [&str; 22] = [
    "AppData", "Program Files", "Program Files (x86)", "ProgramData", "Windows", "Windows.old", "WindowsApps", "$Recycle.Bin", "System Volume Information", "Recovery",
    "steamapps", "XboxGames", "Epic Games", "Riot Games", "EA Games", "Origin Games", "GOG Games", "GOG Galaxy", "Rockstar Games", "Amazon Games",
    "Ubisoft Game Launcher", "Roberts Space Industries",
];

/// Gehört das zu einem Programm oder zu Windows? Auch alles in versteckten Ordnern wie `.vscode` und
/// in den Ordnern `also`.
pub fn foreign(t: &Tree, mut i: u32, also: &HashSet<u32>) -> bool {
    let program = |n: &str| FOREIGN.iter().any(|f| same(f, n)) || cfg!(not(windows)) && matches!(n, "usr" | "opt" | "snap");
    // auch wenn jemand gleich dort scannt
    if t.root_path.components().any(|c| matches!(c, Component::Normal(n) if n.to_str().is_some_and(|n| program(n) || n.starts_with('.')))) {
        return true;
    }
    while i != t.root {
        if program(t.name(i)) {
            return true;
        }
        i = t.nodes[i as usize].parent;
        if i != t.root && t.name(i).starts_with('.') || also.contains(&i) {
            return true;
        }
    }
    false
}

/// Zwischenspeicher von Chrome und allem, was darauf aufbaut, also auch WhatsApp, Teams oder Steam.
/// Am Namen und am Inhalt erkannt, „Cache“ allein könnte alles Mögliche sein.
fn browser(t: &Tree, i: u32) -> bool {
    let inside = match t.name(i) {
        "Cache" => "Cache_Data",
        "Code Cache" => "js",
        "GPUCache" | "DawnCache" | "DawnGraphiteCache" | "DawnWebGPUCache" | "GrShaderCache" | "GraphiteDawnCache" | "ShaderCache" => "data_0",
        _ => return false,
    };
    // wo Programme ihre Daten haben. Was unter Temp liegt, zeigt schon die Gruppe dafür
    let home = if cfg!(windows) { "AppData" } else { ".config" };
    let mut way: Vec<&str> = t.root_path.components().filter_map(|c| c.as_os_str().to_str()).collect();
    let mut up = i;
    while up != t.root {
        up = t.nodes[up as usize].parent;
        way.push(t.name(up));
    }
    has(t, i, |n| n == inside) && way.contains(&home) && !way.iter().any(|n| same(n, "Temp"))
}

/// Ordner in Programmierprojekten, am Namen und an den Nachbarn erkannt. 0 = Bibliotheken, 1 = Bauergebnis, 2 = Spiele
fn project(t: &Tree, i: u32) -> Option<usize> {
    let name = t.name(i);
    let up = t.nodes[i as usize].parent;
    let beside = |list: &[&str]| has(t, up, |n| list.contains(&n));
    let ends = |list: &[&str]| has(t, up, |n| list.iter().any(|e| n.ends_with(e)));
    let kind = match name {
        "shadercache" if t.name(up) == "steamapps" => return Some(2),
        // nur mit Sperrdatei kommt wirklich dasselbe zurück; fertige Programme haben keine
        "node_modules" if beside(&["package.json"]) && beside(&["package-lock.json", "npm-shrinkwrap.json", "yarn.lock", "pnpm-lock.yaml", "bun.lock", "bun.lockb"]) => 0,
        "target" if beside(&["Cargo.toml"]) && has(t, i, |n| n == "CACHEDIR.TAG") => 1,
        "obj" if ends(&[".csproj", ".vbproj", ".fsproj"]) => 1,
        "build" | ".gradle" if beside(&["build.gradle", "build.gradle.kts", "settings.gradle", "settings.gradle.kts"]) => 1,
        ".next" | ".nuxt" | ".svelte-kit" | ".turbo" | ".parcel-cache" | ".angular" if beside(&["package.json"]) => 1,
        "Library" if beside(&["ProjectSettings"]) && beside(&["Assets"]) => 1,
        _ => return None,
    };
    (!foreign(t, i, &HashSet::new())).then_some(kind)
}

const PROJECTS: [(&str, &str); 3] = [
    ("Bibliotheken in Projekten", "Ordner node_modules. Im Projekt holt npm install sie zurück"),
    ("Bauergebnisse in Projekten", "Entstehen beim nächsten Bauen neu. Fertige Programme vorher sichern"),
    ("Zwischenspeicher von Steam", "Steam lädt ihn von selbst wieder herunter"),
];

/// Kommt zuletzt: Was schon in einer anderen Gruppe steht, fehlt hier.
const OLD: Places = Places {
    name: "Alte Downloads",
    hint: "Seit einem Monat nicht verändert. Einzeln durchsehen, hier liegt auch Eigenes",
    how: How::Pick,
    age: 30,
    ext: &[],
    at: if cfg!(windows) { &["Users/*/Downloads/*", "Downloads/*"] } else { &["home/*/Downloads/*", "root/Downloads/*"] },
};

/// Liegt darin etwas mit einem Datum in der Zukunft oder ein gesperrter Ordner? Wie alt es wirklich ist, weiß dann niemand.
fn ahead(t: &Tree, i: u32, now: u32) -> bool {
    let mut open = vec![i];
    while let Some(i) = open.pop() {
        if t.locked(i) || t.nodes[i as usize].mtime > now.saturating_add(DAY) {
            return true;
        }
        open.extend(t.kids(i));
    }
    false
}

/// Hat sich auch auf der Platte seit `days` Tagen nichts daran geändert? Der Scan kann Stunden her sein. Was
/// inzwischen weg ist, zählt nicht. Was sich nicht prüfen lässt, gilt als geändert. Unter Windows muss es auch so lange
/// schon dort liegen: Beim Kopieren und Auspacken behalten Dateien ihr altes Datum.
pub fn rested(path: &str, days: u32) -> bool {
    let long = std::time::Duration::from_secs(days as u64 * DAY as u64);
    let Some(limit) = std::time::SystemTime::now().checked_sub(long) else { return false };
    let mut open = vec![std::path::PathBuf::from(sys::exact(path))];
    while let Some(p) = open.pop() {
        match look(&p, limit, &mut open) {
            Ok(false) => return false,
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return false,
            _ => {}
        }
    }
    true
}

/// Ist hier seit `limit` nichts neuer geworden? Ordner darin kommen auf die Liste.
fn look(p: &std::path::Path, limit: std::time::SystemTime, open: &mut Vec<std::path::PathBuf>) -> std::io::Result<bool> {
    let fresh = |m: &std::fs::Metadata| Ok::<_, std::io::Error>(m.modified()? > limit || cfg!(windows) && m.created()? > limit);
    let m = std::fs::symlink_metadata(p)?;
    if fresh(&m)? {
        return Ok(false);
    }
    // eine Verknüpfung ist kein Ordner: Sie wird nur selbst gelöscht, ihr Ziel ist egal
    for e in m.is_dir().then(|| std::fs::read_dir(p)).transpose()?.into_iter().flatten() {
        let e = e?;
        if e.file_type()?.is_dir() {
            open.push(e.path());
        } else if fresh(&e.metadata()?)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Alles Gefundene, größte Gruppe zuerst. `now` in Unix-Sekunden. Auf Servern immer leer.
pub fn find(t: &Tree, now: u32) -> Vec<Group> {
    if t.is_remote() {
        return vec![];
    }
    let mut groups: Vec<Group> = Vec::new();
    let mut taken: HashSet<u32> = HashSet::new();
    // in einem Ordner, der nicht ganz gelesen ist, kann auch etwas von heute liegen
    let old = |p: &Places, i: u32| p.age == 0 || !t.partly(i) && t.mtime(i) > 0 && t.mtime(i) < now.saturating_sub(p.age * DAY) && !ahead(t, i, now);
    for p in PLACES {
        // Nur der eigene Papierkorb. Unter Windows sind `$I…` darin bloß die Notizen zu `$R…`
        let bin = p.name == BIN.0;
        let own = |i: &u32| std::env::var_os("HOME").is_some_and(|h| std::path::Path::new(&t.label(*i)).starts_with(h));
        let own_things = |i: &u32| cfg!(not(windows)) && p.name == CACHE.0 && NOT_JUST_CACHE.contains(&t.name(*i));
        let mine = |i: &u32| !bin || if cfg!(windows) { t.name(t.nodes[*i as usize].parent) == sys::sid() && t.name(*i).starts_with("$R") } else { own(i) };
        let kind = |i: &u32| p.ext.is_empty() || !t.is_dir(*i) && p.ext.iter().any(|e| t.exts.get(t.nodes[*i as usize].ext() as usize).is_some_and(|x| x.name == *e));
        let ids = p.at.iter().flat_map(|at| locate(t, at)).filter(|i| old(p, *i) && kind(i) && mine(i) && !own_things(i) && taken.insert(*i)).collect();
        groups.push(Group { name: p.name, hint: p.hint, how: p.how, ids, sum: 0, age: p.age, young: 0 });
    }
    const BROWSER: usize = PROJECTS.len();
    let kind = |i| if browser(t, i) { Some(BROWSER) } else { project(t, i) };
    let mut found: Vec<(u32, usize)> = t.known.par_iter().with_min_len(4096).filter(|&&i| i != t.root && t.dir(i).is_some()).filter_map(|&i| Some((i, kind(i)?))).collect();
    found.retain(|f| taken.insert(f.0));
    if let Some(g) = groups.iter_mut().find(|g| g.name == CACHE.0) {
        g.ids.extend(found.iter().filter(|f| f.1 == BROWSER).map(|f| f.0));
    }
    for (k, (name, hint)) in PROJECTS.into_iter().enumerate() {
        groups.push(Group { name, hint, how: How::Delete, ids: found.iter().filter(|f| f.1 == k).map(|f| f.0).collect(), sum: 0, age: 0, young: 0 });
    }
    let crumbs: HashSet<u32> = locate(t, CRUMBS).into_iter().collect();
    for g in &mut groups {
        g.ids.retain(|&i| {
            // steckt schon in einem anderen Fund?
            let mut up = i;
            while up != t.root {
                up = t.nodes[up as usize].parent;
                if taken.contains(&up) {
                    return false;
                }
            }
            t.alloc(i) >= LEAST || g.name == BIN.0 || crumbs.contains(&i)
        });
        g.ids.sort_by_key(|&i| (std::cmp::Reverse(t.alloc(i)), i));
        g.sum = g.ids.iter().map(|&i| t.alloc(i)).sum();
        if g.name == TEMP {
            g.young = crumbs.iter().map(|&i| t.alloc(i)).sum::<u64>().saturating_sub(g.sum);
        }
    }
    let mut ids: Vec<u32> = OLD.at.iter().flat_map(|at| locate(t, at)).filter(|&i| t.alloc(i) >= LEAST && old(&OLD, i) && !taken.contains(&i)).collect();
    ids.sort_by_key(|&i| (std::cmp::Reverse(t.alloc(i)), i));
    groups.push(Group { name: OLD.name, hint: OLD.hint, how: OLD.how, sum: ids.iter().map(|&i| t.alloc(i)).sum(), ids, age: OLD.age, young: 0 });
    let ids: Vec<u32> = locate(t, "pagefile.sys").into_iter().filter(|&i| cfg!(windows) && oversized(t.alloc(i), sys::memory())).collect();
    groups.push(Group { name: PAGING.0, hint: PAGING.1, how: How::Windows, sum: ids.iter().map(|&i| t.alloc(i)).sum(), ids, age: 0, young: 0 });
    groups.retain(|g| g.sum >= LEAST);
    groups.sort_by_key(|g| (g.how == How::Pick, std::cmp::Reverse(g.sum)));
    groups
}

/// Mehr als das Doppelte des Arbeitsspeichers. `memory` 0 = unbekannt.
fn oversized(file: u64, memory: u64) -> bool {
    memory > 0 && file > 2 * memory && file > 8 << 30
}

/// Was zusammen meistens weg kann.
pub fn total<'a>(groups: impl IntoIterator<Item = &'a Group>) -> u64 {
    groups.into_iter().filter(|g| !matches!(g.how, How::Windows | How::Pick)).map(|g| g.sum).sum()
}

/// Die kleine Datei, in der Windows zu einem Stück im Papierkorb den alten Ort vermerkt.
pub fn note(t: &Tree, i: u32) -> Option<String> {
    let user = t.nodes[i as usize].parent;
    let inside = cfg!(windows) && !t.is_remote() && i != t.root && user != t.root && t.name(t.nodes[user as usize].parent) == "$Recycle.Bin";
    let name = t.name(i).strip_prefix("$R").filter(|_| inside)?;
    Some(format!("{}\\$I{name}", t.label(user)))
}

/// Wo etwas aus dem Papierkorb vorher lag und wann es gelöscht wurde. Gilt auch für alles, was in
/// einem gelöschten Ordner steckt.
pub fn origin(t: &Tree, i: u32) -> Option<(String, u32)> {
    let (mut top, mut below) = (i, Vec::new());
    let note = loop {
        if top == t.root {
            return None;
        }
        if let Some(n) = note(t, top) {
            break n;
        }
        below.push(t.name(top));
        top = t.nodes[top as usize].parent;
    };
    let (mut path, when) = noted(note.as_ref())?;
    for name in below.iter().rev() {
        path = path + "\\" + name;
    }
    Some((path, when))
}

/// Was in so einer Notiz steht.
pub fn noted(note: &std::path::Path) -> Option<(String, u32)> {
    parse(&std::fs::read(note).ok()?)
}

/// Der Name, wie ihn Menschen kennen: Im Papierkorb heißt alles `$R…`, gemeint ist der alte Name.
pub fn title(t: &Tree, i: u32, origin: impl FnOnce(&Tree, u32) -> Option<(String, u32)>) -> Cow<'_, str> {
    let name = t.name(i);
    let was = if name.starts_with("$R") { origin(t, i) } else { None };
    was.and_then(|(path, _)| Some(path.rsplit('\\').find(|p| !p.is_empty())?.to_owned().into())).unwrap_or(name.into())
}

/// Fassung 1 hat ein festes Feld für den Pfad, Fassung 2 (seit Windows 10) davor die Länge.
fn parse(b: &[u8]) -> Option<(String, u32)> {
    let long = |at: usize| Some(u64::from_le_bytes(b.get(at..at + 8)?.try_into().ok()?));
    let from = match long(0)? {
        1 => 24,
        2 => 28,
        _ => return None,
    };
    let path: Vec<u16> = b.get(from..)?.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|&c| c != 0).collect();
    let path = String::from_utf16_lossy(&path);
    // lange Pfade merkt sich Windows in dieser Schreibweise
    let path = match path.strip_prefix(r"\\?\") {
        Some(p) => p.strip_prefix(r"UNC\").map_or_else(|| p.to_owned(), |p| format!(r"\\{p}")),
        None => path,
    };
    (!path.is_empty()).then_some((path, (long(16)? / 10_000_000).saturating_sub(11_644_473_600) as u32))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn projekte_ja_programme_nein() {
        // nicht unter %TEMP%, das liegt in AppData und zählt damit als Programm
        let top = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("target/probe-{}", std::process::id()));
        let put = |p: &str, n: usize| {
            let p = top.join(p);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, vec![1u8; n]).unwrap();
        };
        const MB: usize = 2 << 20;
        for (p, n) in [
            ("web/package.json", 1), ("web/package-lock.json", 1), ("web/node_modules/a/node_modules/b.js", MB), ("web/.next/x", MB),
            // fertiges Programm ohne Sperrdatei, und eine Erweiterung in einem versteckten Ordner
            ("app/package.json", 1), ("app/node_modules/a.js", MB),
            (".vscode/x/package.json", 1), (".vscode/x/yarn.lock", 1), (".vscode/x/node_modules/a.js", MB),
            ("rust/Cargo.toml", 1), ("rust/target/CACHEDIR.TAG", 1), ("rust/target/x.rlib", 3 * MB),
            // heißt nur so
            ("ziel/target/x", MB), ("ziel/build/x", MB), ("klein/Cargo.toml", 1), ("klein/target/CACHEDIR.TAG", 1),
        ] {
            put(p, n);
        }
        let t = crate::scan(top.to_str().unwrap(), &crate::Progress::default()).unwrap();
        // wer gleich in einem Programmordner scannt, bekommt dessen Teile auch nicht angeboten
        let inner = crate::scan(top.join(".vscode").to_str().unwrap(), &crate::Progress::default()).unwrap();
        assert!(inner.dir(inner.root).unwrap().files == 3 && find(&inner, u32::MAX).is_empty());
        fs::remove_dir_all(&top).unwrap();
        let got: Vec<(&str, Vec<String>)> = find(&t, u32::MAX).iter().map(|g| (g.name, g.ids.iter().map(|&i| t.label(i)[t.label(t.root).len() + 1..].replace('\\', "/")).collect())).collect();
        assert_eq!(got, [("Bauergebnisse in Projekten", vec!["rust/target".into(), "web/.next".into()]), ("Bibliotheken in Projekten", vec!["web/node_modules".into()])]);
    }

    #[test]
    fn notiz_im_papierkorb() {
        let path: Vec<u8> = "C:\\Fotos\\Käse.jpg\0".encode_utf16().flat_map(u16::to_le_bytes).collect();
        let head = |v: u64| [v, 5000, 133_485_408_000_000_000].iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>();
        let want = Some(("C:\\Fotos\\Käse.jpg".to_owned(), 1_704_067_200));
        assert_eq!(parse(&[head(1), path.clone(), vec![0; 100]].concat()), want);
        assert_eq!(parse(&[head(2), vec![18, 0, 0, 0], path].concat()), want);
        for (was, want) in [(r"\\?\C:\lang\x", r"C:\lang\x"), (r"\\?\UNC\nas\d\x", r"\\nas\d\x")] {
            let path: Vec<u8> = was.encode_utf16().flat_map(u16::to_le_bytes).collect();
            assert_eq!(parse(&[head(2), vec![9, 0, 0, 0], path].concat()).unwrap().0, want);
        }
        for bad in [vec![], vec![2; 7], head(2), head(3), [head(2), vec![0; 9]].concat()] {
            assert_eq!(parse(&bad), None);
        }
    }

    #[cfg(windows)]
    #[test]
    fn feste_orte_auch_im_unterordner() {
        use crate::names::{Arena, ExtCache, ExtTable, NameWriter};
        use crate::tree::{Node, DIR};
        let build = |root: &str, list: &[(u32, u32, &str, u64, u32)]| {
            let (arena, table) = (Arena::new(), ExtTable::default());
            let mut nodes = vec![Node::default(); 64];
            {
                let (mut w, mut c) = (NameWriter::new(&arena), ExtCache::new(&table, &arena));
                for &(id, parent, name, size, mtime) in list {
                    let s = w.push_str(name);
                    nodes[id as usize] = Node { size, alloc: size, parent, name: s.at, mtime, tag: if size == 0 { DIR } else { c.id(s) } };
                }
            }
            let mut t = Tree::new(nodes, arena, table, 1, root.into());
            t.finish();
            t
        };
        const NOW: u32 = 1_700_000_000; // was in der Zukunft liegt, zählt für Ordner nicht
        let (fresh, stale) = (NOW - DAY, NOW - 40 * DAY);
        let home = [
            (2, 1, "AppData", 0, 0), (3, 2, "Local", 0, 0), (4, 3, "temp", 0, 0), (5, 4, "alt.tmp", 9 << 20, stale), (6, 4, "neu.tmp", 9 << 20, fresh),
            // im Ordner hat sich gerade erst etwas getan
            (7, 4, "lebt", 0, stale), (8, 7, "a", 9 << 20, stale), (9, 7, "b", 1, fresh),
            (10, 1, "Downloads", 0, 0), (11, 10, "Setup.EXE", 5 << 20, stale), (12, 10, "Foto.jpg", 5 << 20, stale), (13, 10, "neu.msi", 5 << 20, fresh),
        ];
        let names = |t: &Tree| find(t, NOW).iter().map(|g| (g.name, g.ids.iter().map(|&i| t.name(i).to_owned()).collect::<Vec<_>>())).collect::<Vec<_>>();
        let want = [("Temporäre Dateien", vec!["alt.tmp".to_owned()]), ("Alte Installationsdateien", vec!["Setup.EXE".to_owned()]), (OLD.name, vec!["Foto.jpg".to_owned()])];
        let mut list = vec![(1, 1, "x", 0, 0)];
        list.extend(home);
        assert_eq!(names(&build(r"C:\Users\ich", &list)), want);
        assert_eq!(names(&build(r"C:\Daten\ich", &list)), []);
        let mut much = list.clone();
        much.push((40, 4, "frisch", 5 << 30, fresh));
        let texts = |list| find(&build(r"C:\Users\ich", list), NOW)[0].text(crate::human);
        assert!(texts(&much).ends_with("5.0 GB daneben sind jünger") && texts(&list).starts_with("Reste von Programmen"), "{}", texts(&much));
        // auch Kleines im eigenen Temp-Ordner, aber nicht in dem von Windows
        let mut tiny = list.clone();
        tiny.extend([(40, 4, "krümel", 0, stale), (41, 40, "x", 7, stale), (42, 4, "krümel.neu", 7, fresh)]);
        assert_eq!(names(&build(r"C:\Users\ich", &tiny))[0].1, ["alt.tmp", "krümel"]);
        let own = |list: &[(u32, u32, &str, u64, u32)], root| find(&build(root, list), NOW).first().map(|g| g.ids.clone());
        let temp = [(1, 1, "x", 0, 0), (2, 1, "a", 5 << 20, stale), (3, 1, "b", 7, stale)];
        assert_eq!(own(&temp, r"C:\Users\ich\AppData\Local\Temp"), Some(vec![2, 3]));
        assert_eq!(own(&temp, r"C:\Windows\Temp"), Some(vec![2]));
        // jeder Name mit diesem Ende, aber nichts, was noch wartet oder anders heißt
        let mut left = list.clone();
        left.extend([
            (40, 3, "Größe-Updater", 0, 0), (41, 40, "installer.exe", 7 << 20, stale), (42, 40, "pending", 0, 0), (43, 42, "neu.exe", 7 << 20, stale),
            (44, 3, "ü", 0, 0), (45, 44, "installer.exe", 7 << 20, stale), (46, 3, "neu-updater", 0, 0), (47, 46, "installer.exe", 7 << 20, fresh),
        ]);
        let left = build(r"C:\Users\ich", &left);
        let mut inside = list.clone();
        inside.extend([(40, 4, "WinGet", 0, 0), (41, 40, "Alt.1.0", 0, stale), (42, 41, "a.exe", 7 << 20, stale), (43, 40, "Neu.2.0", 0, 0), (44, 43, "b.exe", 7 << 20, fresh)]);
        assert_eq!(names(&build(r"C:\Users\ich", &inside))[0], ("Temporäre Dateien", vec!["alt.tmp".to_owned(), "Alt.1.0".to_owned()]));
        let group = find(&left, NOW).into_iter().find(|g| g.name == "Liegen gebliebene Updates").unwrap();
        assert_eq!(group.ids, [41]);
        // Nur zum Teil gelesen: Was in dem Ordner noch fehlt, ist vielleicht von heute
        let mut half = list.clone();
        half.extend([(14, 4, "halb", 0, stale), (15, 14, "c", 5 << 20, stale)]);
        let mut half = build(r"C:\Users\ich", &half);
        assert_eq!(names(&half)[0].1, ["alt.tmp", "halb"]);
        half.nodes[14].tag |= crate::tree::PART;
        assert_eq!(names(&half), want);
        // ebenso ein gesperrter Ordner darin
        half.nodes[14].tag ^= crate::tree::PART | crate::tree::LOCKED;
        assert_eq!(names(&half), want);
        // eine Datei aus der Zukunft: das Alter ist unklar
        let mut odd = list.clone();
        odd.extend([(14, 4, "uhr", 0, stale), (15, 14, "c", 5 << 20, stale), (16, 14, "d", 1, u32::MAX)]);
        assert_eq!(names(&build(r"C:\Users\ich", &odd)), want);
        // Browser-Speicher in irgendeinem Programm: nur mit dem richtigen Inhalt, und nicht unter Temp
        let mut web = list.clone();
        web.extend([
            (20, 3, "Irgendwas", 0, 0), (21, 20, "Cache", 0, 0), (22, 21, "Cache_Data", 0, 0), (23, 22, "f", 3 << 20, fresh),
            (24, 20, "Code Cache", 0, 0), (25, 24, "js", 0, 0), (26, 25, "f", 2 << 20, fresh),
            (27, 3, "Anderes", 0, 0), (28, 27, "Cache", 0, 0), (29, 28, "wichtig", 9 << 20, fresh),
            (30, 4, "Probe", 0, 0), (31, 30, "Cache", 0, 0), (32, 31, "Cache_Data", 0, 0), (33, 32, "f", 9 << 20, fresh),
            // dasselbe außerhalb von AppData
            (34, 10, "Cache", 0, 0), (35, 34, "Cache_Data", 0, 0), (36, 35, "f", 9 << 20, fresh),
        ]);
        let web = names(&build(r"C:\Users\ich", &web));
        assert_eq!(web.iter().find(|g| g.0 == CACHE.0).unwrap().1, ["Cache", "Code Cache"]);
        assert_eq!(web.len(), 4);
        // Alte Downloads: zuletzt, auch wenn sie die größten sind, und was darin noch in anderen Gruppen steht, bleibt dort
        let mut big = list.clone();
        big.extend([(14, 10, "Video", 0, 0), (15, 14, "a.mp4", 90 << 20, stale), (16, 10, "Projekt", 0, 0), (17, 16, "package.json", 1, stale), (18, 16, "yarn.lock", 1, stale), (19, 16, "node_modules", 0, 0), (20, 19, "x", 4 << 20, stale), (21, 10, "frisch", 0, 0), (22, 21, "y", 5 << 20, fresh)]);
        let big = build(r"C:\Users\ich", &big);
        let got = names(&big);
        assert_eq!(got.last().unwrap(), &(OLD.name, vec!["Video".to_owned(), "Foto.jpg".to_owned(), "Projekt".to_owned()]));
        assert!(got.contains(&("Bibliotheken in Projekten", vec!["node_modules".to_owned()])));
        assert_eq!(total(&find(&big, NOW)), (9 + 5 + 4) << 20);
        for (file, memory, want) in [(72 << 30, 32 << 30, true), (60 << 30, 32 << 30, false), (8 << 30, 2 << 30, false), (72 << 30, 0, false)] {
            assert_eq!(oversized(file, memory), want, "{file} {memory}");
        }
        // Auslagerungsdatei: gehört nicht zu dem, was weg kann, und nur ganz oben auf dem Laufwerk ist sie es
        let huge = 2 * sys::memory() + (9 << 30);
        let paging = build(r"C:\", &[(1, 1, "C:", 0, 0), (2, 1, "pagefile.sys", huge, NOW), (3, 1, "x", 0, 0), (4, 3, "pagefile.sys", huge, NOW)]);
        let found = find(&paging, NOW);
        assert_eq!((found.len(), found[0].name, &found[0].ids[..], total(&found)), (1, PAGING.0, &[2][..], 0));
        assert!(crate::known::settings(&paging, 2).unwrap().1.ends_with("SystemPropertiesPerformance.exe") && crate::known::settings(&paging, 4).is_none());
        // ganzes Laufwerk: derselbe Fund, eine Ebene über den Benutzern
        let mut all = vec![(1, 1, "C:", 0, 0), (40, 1, "Users", 0, 0), (41, 40, "ich", 0, 0)];
        all.extend(home.map(|(i, p, n, s, m)| (i, if p == 1 { 41 } else { p }, n, s, m)));
        assert_eq!(names(&build(r"C:\", &all)), want);
    }
}

#![windows_subsystem = "windows"] // kein Konsolenfenster hinter der Oberfläche
//! Das Fenster. Der Scan startet, bevor es überhaupt gezeichnet wird.

#[path = "../gui/help.rs"]
mod help;
#[path = "../gui/map.rs"]
mod map;
#[path = "../gui/pack.rs"]
mod pack;
#[path = "../gui/parts.rs"]
mod parts;
#[path = "../gui/signs.rs"]
mod signs;
#[path = "../gui/theme.rs"]
mod theme;
#[path = "../gui/tidy.rs"]
mod tidy;
#[path = "../gui/updates.rs"]
mod updates;

use eframe::egui::{self, pos2, vec2, Align, Align2, Color32, Key as K, Layout, Rect, Response, Sense, Stroke, StrokeKind, Ui};
use map::{Focus, Map};
use parts::{bevel, chip, dialog, entry, field, fit, focus_ring, gap, left, meter, progress, right, rule, shorten, sunk, tabs, tick, title_bar, whole, Button, Tick, BUTTON};
use rayon::prelude::*;
use signs::Sign;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime};
use theme::{age_of, bytes, font, kind_of, num, percent, secs, strong, Theme, AGES, FINAL, KINDS, OTHER};
use wiz::remove::{self, Job, Trouble};
use wiz::clean;
use wiz::search::Wanted;
use wiz::sys::{self, DriveInfo};
use wiz::twins;
use wiz::{Metric, News, Progress, Tree, NONE};

const ROW: f32 = 22.0;
/// Höhe der Reiter links und der Pfadleiste rechts, damit beide Felder auf einer Linie beginnen.
const STRIP: f32 = 30.0;
/// Breite der Bildlaufleiste
const BAR: f32 = 14.0;
/// Mehr Treffer zeigt die Liste nicht an, gezählt werden alle.
const SHOWN: usize = 5000;
#[cfg(windows)]
mod words {
    pub const SHOW: &str = "Im Explorer zeigen";
    pub const SHOW_SELECTED: &str = "Auswahl im Explorer zeigen";
    pub const RESCAN: &str = "F5 holt alle Änderungen seit dem letzten Scan\nUmschalt+F5 liest die ganze Platte neu";
    /// Zielfeld: Text im leeren Feld und beim Draufzeigen
    pub const TARGET: (&str, &str) = ("Ordner oder Server, z. B. NAS", "Laufwerk, Ordner oder Server aus Shellport, Enter startet den Scan\nZum Beispiel D:, NAS oder GameServer:/var\nEin Ordner lässt sich auch ins Fenster ziehen");
}
#[cfg(not(windows))]
mod words {
    pub const SHOW: &str = "Im Dateimanager zeigen";
    pub const SHOW_SELECTED: &str = "Auswahl im Dateimanager zeigen";
    pub const RESCAN: &str = "Alles neu lesen (F5)";
    pub const TARGET: (&str, &str) = ("Ordner, z. B. /home", "Laufwerk oder Ordner, Enter startet den Scan\nEin Ordner lässt sich auch ins Fenster ziehen");
}
use words::{RESCAN, SHOW, SHOW_SELECTED, TARGET};

/// So lange dauert das Hineinfahren in einen Ordner.
const ZOOM: f32 = 0.18;

/// Ein fertiger Scan samt allem, was daraus nur einmal berechnet wird.
struct Data {
    tree: Tree,
    /// Dateiart je Endung
    kinds: Vec<u8>,
    drive: Option<DriveInfo>,
    /// `remove::volume` beim Scan: Steckt dort jetzt ein anderes?
    volume: u64,
    path: String,
}

impl Data {
    /// Platzbedarf je Dateiart.
    fn sums(&self) -> [u64; KINDS.len()] {
        let mut s = [0u64; KINDS.len()];
        for (e, &k) in self.tree.exts.iter().zip(&self.kinds) {
            s[k as usize] += if self.tree.metric == Metric::Alloc { e.alloc } else { e.size };
        }
        s
    }

    /// Platzbedarf je Alter.
    fn ages(&self) -> Vec<u64> {
        let (t, now) = (&self.tree, theme::now());
        let start = Instant::now();
        let none = || vec![0u64; AGES.len()];
        let sums = t.nodes.par_chunks(1 << 15).fold(none, |mut s, part| {
            for n in part.iter().filter(|n| n.name != 0 && !n.is_dir() && t.dir(n.parent).is_some()) {
                s[age_of(n.mtime, now) as usize] += if t.metric == Metric::Alloc { n.alloc } else { n.size };
            }
            s
        });
        let s = sums.reduce(none, |a, b| a.iter().zip(&b).map(|(a, b)| a + b).collect());
        wiz::prof("Alter", start.elapsed());
        s
    }
}

struct Running {
    path: String,
    prog: Arc<Progress>,
    rx: Receiver<Result<Arrival, String>>,
    since: Instant,
    /// Der Stand, der gerade zu sehen ist, gehört zu einem anderen Ordner.
    other: bool,
}

const SHUT: &str = "Der Ordner ist gesperrt: Darin liegt vielleicht mehr, als wiz anzeigt.";
const MORE: &str = "Der Scan wurde vorzeitig beendet: Hier liegt vielleicht mehr, als wiz anzeigt.";

/// Größe für die Listen. Hat ein Scan hier nicht alles gelesen, steht es dabei.
fn weighed(t: &Tree, id: u32) -> String {
    match bytes(t.weight(id)) {
        _ if t.unread(id) || t.locked(id) && t.weight(id) == 0 => "?".into(),
        s if t.partly(id) || t.locked(id) => format!("> {s}"),
        s => s,
    }
}

enum Arrival {
    Whole(Data),
    /// Änderungen zu dem, was schon da ist
    #[cfg_attr(not(windows), allow(dead_code))]
    News(News, Option<DriveInfo>),
}

fn kinds(t: &Tree) -> Vec<u8> {
    t.exts.iter().map(|e| kind_of(&e.name)).collect()
}

/// `old`: nur die Änderungen seit diesem Ergebnis holen, wenn das geht.
fn start(path: &str, metric: Metric, old: Option<Arc<Data>>, ctx: Arc<OnceLock<egui::Context>>) -> Running {
    let prog = Arc::new(Progress::default());
    let (tx, rx) = channel();
    let since = Instant::now();
    let (p, pr) = (path.to_owned(), prog.clone());
    std::thread::spawn(move || {
        let image = wiz::is_image(&p);
        // „Als Pfad kopieren“ im Explorer: Bei einer Datei ist ihr Ordner gemeint
        let p = match std::path::Path::new(&wiz::fix_drive(&p)) {
            f if !image && f.is_file() => f.parent().map_or(p, |up| up.display().to_string()),
            _ => p,
        };
        // Eintragen und Löschen gehen nur, wenn den alten Stand sonst niemand hält: gleich wieder loslassen
        let (from, r) = match old.filter(|_| !image) {
            Some(d) => (d.tree.root_path.to_string_lossy().into_owned(), wiz::changes(&d.tree, &pr)),
            None => (p.clone(), Ok(None)),
        };
        let r = r.and_then(|news| news.map_or_else(|| wiz::scan(&from, &pr).map(News::All), Ok));
        let r = r.map(|news| {
            let mut tree = match news {
                News::All(tree) => tree,
                #[cfg(windows)]
                news => return Arrival::News(news, sys::drive_info(&p)),
            };
            if metric != tree.metric {
                tree.metric = metric;
                tree.finish();
            }
            let root = tree.root_path.to_string_lossy().into_owned();
            let drive = sys::drive_info(&root);
            let volume = if tree.is_remote() { 0 } else { remove::volume(&tree.root_path).unwrap_or(0) };
            Arrival::Whole(Data { kinds: kinds(&tree), tree, drive, volume, path: if image { p } else { root } })
        });
        let _ = tx.send(r);
        if let Some(c) = ctx.get() {
            c.request_repaint();
        }
    });
    Running { path: path.to_owned(), prog, rx, since, other: false }
}

/// Was ein Thread geschickt hat, `None` = noch nichts. `Some(None)` = Er ist abgestürzt, da kommt nie mehr etwas.
fn sent<T>(rx: &Receiver<T>) -> Option<Option<T>> {
    match rx.try_recv() {
        Ok(x) => Some(Some(x)),
        Err(TryRecvError::Empty) => None,
        Err(TryRecvError::Disconnected) => Some(None),
    }
}

type Quiet = (Arc<Progress>, Receiver<Option<Arrival>>);

/// Nur die Änderungen holen, ohne dass davon etwas zu sehen ist. Das Ergebnis `None` = geht auf diesem Laufwerk nicht.
fn peek(d: Arc<Data>, ctx: egui::Context) -> Quiet {
    let prog = Arc::new(Progress::default());
    let ((tx, rx), pr) = (channel(), prog.clone());
    std::thread::spawn(move || {
        let news = wiz::changes(&d.tree, &pr).ok().flatten().map(|n| Arrival::News(n, sys::drive_info(&d.path)));
        drop(d); // sonst lässt es sich nicht eintragen
        let _ = tx.send(news);
        ctx.request_repaint();
    });
    (prog, rx)
}

/// Der Stand zum Ändern. Ein gestoppter Scan hält ihn manchmal noch einen Augenblick fest.
fn own(data: &mut Option<Arc<Data>>) -> Option<&mut Data> {
    let d = data.as_mut()?;
    let t0 = Instant::now();
    while Arc::strong_count(d) > 1 && t0.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(1));
    }
    Arc::get_mut(d)
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Tab {
    Folders,
    Files,
    Types,
    Tidy,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum By {
    Name,
    Date,
    Files,
    Size,
}

/// Wonach eine Liste sortiert ist; `up` = Kleinstes, Ältestes, A zuerst.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Order {
    by: By,
    up: bool,
}

impl Order {
    const BIG: Order = Order { by: By::Size, up: false };

    /// Klick auf einen Spaltenkopf: dieselbe Spalte dreht um, eine neue beginnt mit dem Üblichen.
    fn click(&mut self, by: By) {
        *self = if self.by == by { Order { by, up: !self.up } } else { Order { by, up: by == By::Name } };
    }

    fn turn(self, o: std::cmp::Ordering) -> std::cmp::Ordering {
        if self.up { o } else { o.reverse() }
    }
}

/// Der Anfang eines Namens als Zahl: entscheidet fast jeden Vergleich, ohne den Namen anzufassen.
fn initials(name: &str) -> u64 {
    let mut b = [0u8; 8];
    let mut at = 0;
    for c in name.chars().flat_map(char::to_lowercase) {
        let mut one = [0u8; 4];
        for x in c.encode_utf8(&mut one).bytes() {
            if at == 8 {
                return u64::from_be_bytes(b);
            }
            b[at] = x;
            at += 1;
        }
    }
    u64::from_be_bytes(b)
}

/// Was die Oberfläche tun will. Erst nach dem Zeichnen ausgeführt.
enum Act {
    /// beim selben Laufwerk reichen die Änderungen
    Scan(String),
    Full(String),
    Pick(u32),
    Reveal(u32),
    Toggle(u32),
    Zoom(u32),
    /// was die Karte vorher gezeigt hat (0), und wieder vor (1)
    Turn(usize),
    /// die größten Dateien in diesem Ordner auflisten
    Largest(u32),
    Open(u32),
    Explorer(u32),
    Copy(Vec<u32>),
    /// zum Verschieben: im Explorer am neuen Ort einfügen
    Cut(Vec<u32>),
    /// fragen, ob Windows das gepackt speichern soll
    Pack(u32),
    Ask(Ask),
    Delete(Ask),
    /// was zuletzt in den Papierkorb kam, wieder zurück
    Undo,
    /// Stücke aus dem Papierkorb an ihren alten Ort
    Restore(Vec<u32>),
    /// gescheitertes Löschen wiederholen; `true` beendet vorher die genannten Programme
    Again(bool),
    Halt,
    /// laufenden Scan abbrechen
    Stop,
    /// laufenden Scan beenden und zeigen, was schon da ist
    Enough,
    Focus(Focus),
    /// Farben nach Alter statt nach Art
    Aged(bool),
    Metric(Metric),
    Dark(bool),
    Admin,
    /// beim Start nach neuen Versionen suchen, an oder aus
    Updates,
}

struct Hits {
    ids: Vec<u32>,
    count: usize,
    sum: u64,
}

/// Nummer, Ebene und für jede Ebene ein Bit: dort folgt weiter unten noch ein Geschwister.
type Row = (u32, u16, u64);

struct Anim {
    old: map::Sheet,
    /// Platz des Ordners in der weiteren Ansicht, als Anteil 0..1
    area: Rect,
    into: bool,
    since: Instant,
}

/// Rückfrage vor dem Löschen.
#[derive(Clone, PartialEq, Debug)]
struct Ask {
    ids: Vec<u32>,
    /// ohne Papierkorb
    forever: bool,
    /// aus dem Reiter „Aufräumen“: was benutzt wird, bleibt ohne Nachfrage liegen
    tidy: bool,
}

impl Ask {
    /// Geht es hier auch in den Papierkorb?
    #[cfg(any(windows, test))]
    fn bin(&self) -> bool {
        !self.forever || self.many()
    }

    fn many(&self) -> bool {
        self.tidy || self.ids.len() > 1
    }

    fn one(id: u32, forever: bool) -> Act {
        Act::Ask(Ask { ids: vec![id], forever, tidy: false })
    }
}

/// Warum etwas weg kann, ohne dass Inhalt verloren geht. Nachgeprüft wird direkt vor dem Löschen.
#[derive(Clone)]
enum Proof {
    /// Doppelte Datei: Größe, sie selbst, dazu Pfad und Stand der anderen, die bleibt
    Twin(u64, twins::Twin, String, twins::Twin),
    /// Der Inhalt liegt ausgepackt daneben
    Archive(twins::archive::Archive),
    /// Seit so vielen Tagen hat sich nichts daran geändert
    Old(u32),
}

impl Proof {
    fn holds(&self, path: &str, look: &Progress) -> bool {
        match self {
            Proof::Twin(size, mine, keep, theirs) => twins::both((path, mine), (keep, theirs), *size, look),
            Proof::Archive(z) => z.still(path, look),
            Proof::Old(days) => clean::rested(path, *days),
        }
    }
}

#[derive(Clone)]
struct Target {
    path: String,
    files: u64,
    /// der größere Wert von Belegt und Dateigröße: So rechnet der Papierkorb
    size: u64,
    /// nur den Inhalt, der Ordner bleibt
    inside: bool,
    /// nur löschen, solange das hier noch stimmt
    proof: Option<Proof>,
    /// Notiz des Papierkorbs, die danach weg kann
    note: Option<String>,
}

/// Ein Löschwunsch. Die Pfade zählen, die Nummern gelten nur für den Stand `version`.
struct Wish {
    ids: Vec<u32>,
    version: u64,
    list: Vec<Target>,
    name: String,
    dir: bool,
    files: u64,
    size: u64,
    forever: bool,
    tidy: bool,
}

impl Wish {
    fn several(&self) -> bool {
        self.tidy || self.list.len() > 1 || self.list.iter().any(|x| x.note.is_some())
    }
}

/// Mehrere Dinge löschen. Was nicht geht, wird nur gezählt.
fn clear(list: &[Target], root: &std::path::Path, forever: bool, job: &Job) -> Report {
    let (mut bad, mut kept, mut gone, mut unfit, mut lost) = (None, 0, 0, Vec::new(), 0);
    // Ist die andere inzwischen weg oder verändert, wäre das hier die letzte
    let away = remove::rerouted(list.iter().map(|x| x.path.as_str()), root);
    let last = |x: &Target| x.proof.as_ref().is_some_and(|p| !p.holds(&x.path, &job.look));
    // Einzelne Dateien kommen gemeinsam in den Papierkorb, das ist viel schneller. Von zwei gleichen darf dabei
    // nie auch die andere auf der Liste stehen: Geprüft wird ja, bevor eine von beiden weg ist. Aus demselben
    // Grund geht ein Archiv immer einzeln, nach allem anderen: Sein Inhalt könnte auch auf der Liste stehen
    let all: HashSet<&str> = if forever { HashSet::new() } else { list.iter().map(|x| x.path.as_str()).collect() };
    let mut quick: HashSet<&str> = HashSet::new();
    for part in list.chunks(100).filter(|part| !forever && part.len() > 1) {
        if job.stop.load(Relaxed) {
            break;
        }
        let part: Vec<&Target> = part.iter().filter(|x| !x.inside && !away.contains(x.path.as_str()) && x.note.is_none() && match &x.proof { None | Some(Proof::Old(_)) => true, Some(Proof::Twin(_, _, keep, _)) => !all.contains(keep.as_str()), Some(Proof::Archive(_)) => false } && !last(x)).collect();
        let batch = remove::all_to_bin(&part.iter().map(|x| (x.path.as_str(), x.size)).collect::<Vec<_>>());
        for x in part.iter().zip(batch.gone).filter_map(|(x, done)| done.then_some(x)) {
            quick.insert(&x.path);
            job.done.fetch_add(x.files, Relaxed);
        }
        lost += batch.lost;
        // dann auch der Rest nicht mehr
        job.stop.fetch_or(batch.stopped, Relaxed);
    }
    gone += quick.len();
    for x in list.iter().filter(|x| !quick.contains(x.path.as_str())) {
        if away.contains(x.path.as_str()) {
            unfit.push(remove::REROUTED.into());
            continue;
        }
        if last(x) && !job.stop.load(Relaxed) {
            match x.proof {
                Some(Proof::Old(_)) => unfit.push("es ist neuer, als es aussieht, oder daran hat sich etwas geändert".into()),
                _ => kept += 1,
            }
            continue;
        }
        let res = if job.stop.load(Relaxed) {
            Err(Trouble { stopped: true, ..Default::default() })
        } else if forever {
            remove::sweep(&x.path, x.inside, x.note.as_deref(), job)
        } else {
            remove::to_bin(&x.path, x.size).map(|()| _ = job.done.fetch_add(x.files, Relaxed))
        };
        match res {
            Ok(()) => gone += 1,
            Err(t) if t.no_bin() => unfit.push(t.why),
            Err(t) if t.why == remove::LOST => lost += 1,
            Err(t) if t.why == remove::MISSING => gone += 1,
            Err(t) => {
                let halt = t.stopped;
                bad = Some(t.after(bad.take()));
                if halt {
                    break;
                }
            }
        }
    }
    Report { res: bad.map_or(Ok(()), Err), kept, gone, unfit, lost, away: false }
}

struct Report {
    res: Result<(), Trouble>,
    /// blieben liegen, weil die andere Kopie weg oder verändert ist
    kept: u64,
    /// so viele Einträge der Liste sind ganz weg
    gone: usize,
    /// liegen noch da, weil sie nicht in den Papierkorb gehen oder nicht mehr alt sind: warum
    unfit: Vec<String>,
    /// hat Windows entgegen der Ansage endgültig gelöscht
    lost: u64,
    /// Das Laufwerk ist abgezogen oder nicht verbunden. Dann sieht alles nur so aus, als wäre es weg.
    away: bool,
}

impl Report {
    /// `volume`: das Laufwerk beim Scan. Unter Linux bleibt der leere Ordner nach dem Aushängen stehen, und
    /// unter Windows kann inzwischen ein anderer Stick denselben Buchstaben haben.
    fn at(self, root: &std::path::Path, volume: u64) -> Self {
        let same = remove::volume(root).is_some_and(|now| now == volume || now == 0 || volume == 0);
        Report { away: !same, ..self }
    }
}

struct Deleting {
    wish: Wish,
    since: SystemTime,
    job: Arc<Job>,
    rx: Receiver<Report>,
}

/// Einmal gelöscht, in den Papierkorb: alles, was Strg+Z zum Zurückholen braucht.
#[derive(Clone)]
struct Gone {
    paths: Vec<String>,
    since: SystemTime,
    until: SystemTime,
    name: String,
}

/// Wie viele Stücke wieder an ihrem Platz liegen, und was beim ersten anderen im Weg war.
type Back = (usize, Option<String>);

/// Wird gerade zurückgelegt.
struct Returning {
    name: String,
    /// danach auswählen
    first: String,
    /// für einen zweiten Versuch, falls gar nichts ging
    undo: Option<Gone>,
    rx: Receiver<Back>,
}

struct Stuck {
    wish: Wish,
    trouble: Trouble,
}

struct App {
    ctx: Arc<OnceLock<egui::Context>>,
    th: Theme,
    admin: bool,
    drives: Vec<DriveInfo>,
    find: Receiver<DriveInfo>,
    input: String,
    run: Option<Running>,
    data: Option<Arc<Data>>,
    /// belegter Platz beim vorigen Scan desselben Ziels
    before: Option<u64>,
    /// je Laufwerk: so viel war frei, als dieses Fenster es zum ersten Mal gelesen hat
    first: HashMap<String, u64>,
    /// der letzte Scan wurde von Hand gestoppt
    halted: bool,
    /// warum der letzte Scan nichts wurde
    failed: String,
    /// Fenster ist minimiert, der Arbeitsspeicher ist abgegeben
    #[cfg(windows)]
    resting: bool,
    version: u64,
    metric: Metric,
    tab: Tab,
    /// je Reiter
    sort: [Order; 3],
    /// (Endung, Platz, Dateien) in der gewählten Reihenfolge
    exts: Option<Vec<(u32, u64, u64)>>,
    /// Dateien und Endungen nur aus dem Ordner, den die Karte zeigt
    within: bool,
    open: HashSet<u32>,
    rows: Option<Vec<Row>>,
    sel: Option<u32>,
    scroll: bool,
    query: String,
    hits: Option<Hits>,
    focus: Focus,
    aged: bool,
    /// Platz je Alter, für welchen Stand
    ages: (u64, Vec<u64>),
    root: u32,
    /// Ordner, die die Karte davor und danach gezeigt hat
    trip: [Vec<u32>; 2],
    map: Option<Map>,
    /// die Hilfe ist offen
    help: bool,
    anim: Option<Anim>,
    /// Beim Zoomen sind zwei Bilder der Karte zu sehen, danach wartet eins hier auf das nächste Mal
    spare: Option<map::Sheet>,
    wheel: f32,
    hover: Option<u32>,
    ask: Option<Ask>,
    tidy: tidy::Tidy,
    /// mit Strg oder Umschalt dazugenommen, `sel` gehört immer dazu
    more: HashSet<u32>,
    /// von hier aus reicht Umschalt
    anchor: Option<u32>,
    origins: std::cell::RefCell<HashMap<u32, Option<(String, u32)>>>,
    bin: Option<Deleting>,
    stuck: Option<Stuck>,
    /// zur offenen Rückfrage: was der Papierkorb dort fasst und was schon darin liegt, sobald bekannt
    room: Arc<OnceLock<Option<(u64, u64)>>>,
    /// seit wann danach gefragt wird
    asking: Option<Instant>,
    /// ebenso: was davon geschützt ist und bleibt, als Satz
    spared: String,
    /// was man über das Gewählte wissen sollte
    wary: String,
    /// Ordner des Plugins, das in Shellport noch fehlt
    plugin: Option<String>,
    /// Meldung unten, ob es ein Fehler ist, seit wann, und ob „Rückgängig“ danebensteht
    note: Option<(String, bool, Instant, bool)>,
    /// gelöscht, seit wiz offen ist, das Neueste zuletzt
    gone: Vec<Gone>,
    back: Option<Returning>,
    /// Pfad, der nach dem nächsten Scan ausgewählt sein soll
    seek: Option<String>,
    pack: pack::Packer,
    updates: updates::Updater,
    /// so heißt das Fenster gerade
    title: String,
    /// seit wann etwas läuft
    busy: Option<Instant>,
    /// zuletzt ausgeschnitten: das gescannte Ziel und die Pfade darin
    cut: (String, Vec<String>),
    /// seit wann ein anderes Fenster vorn ist
    away: Option<Instant>,
    /// Änderungen, die im Hintergrund geholt werden
    quiet: Option<Quiet>,
    /// Hier lassen sich keine einzelnen Änderungen holen.
    still: bool,
    /// im Zufallstest: Nur in diesem Ordner darf etwas gelesen oder gelöscht werden
    #[cfg(test)]
    cage: Option<std::path::PathBuf>,
}

// ---------- Bausteine ----------

/// Menü der rechten Maustaste, überall gleich.
fn menu(ui: &mut Ui, th: &Theme, t: &Tree, id: u32, acts: &mut Vec<Act>) {
    ui.spacing_mut().item_spacing.y = 0.0;
    let mut item = |ui: &mut Ui, icon, label, key, on, a| {
        if entry(ui, th, icon, label, key, on) {
            acts.push(a);
        }
    };
    let near = !t.is_remote();
    if t.elsewhere(id) {
        item(ui, (Sign::Rescan, th.accent), "Dieses Laufwerk messen", "", true, Act::Scan(t.label(id)));
    } else if t.is_dir(id) {
        item(ui, (Sign::Folder, th.folder), "Auf der Karte öffnen", "", true, Act::Zoom(id));
        item(ui, (Sign::Search, th.soft), "Größte Dateien darin", "", !t.kids(id).is_empty(), Act::Largest(id));
    } else {
        item(ui, (Sign::Open, th.soft), "Datei öffnen", "", near, Act::Open(id));
    }
    item(ui, (Sign::Folder, th.folder), SHOW, "", near, Act::Explorer(id));
    item(ui, (Sign::Copy, th.soft), "Pfad kopieren", "Strg+C", true, Act::Copy(vec![id]));
    rule(ui, th);
    let can = removable(t, id);
    if cfg!(windows) {
        item(ui, (Sign::Cut, th.soft), "Ausschneiden", "Strg+X", movable(t, id), Act::Cut(vec![id]));
        if clean::note(t, id).is_none() {
            item(ui, (Sign::Pack, th.soft), "Gepackt speichern (spart Platz) …", "", wiz::pack::able(t, id), Act::Pack(id));
        }
    }
    if clean::note(t, id).is_some() {
        item(ui, (Sign::Up, th.accent), "Wiederherstellen", "", true, Act::Restore(vec![id]));
    } else {
        item(ui, (Sign::Trash, th.soft), "In den Papierkorb …", "Entf", can, Ask::one(id, false));
    }
    item(ui, (Sign::Close, th.danger), "Endgültig löschen …", "Umschalt+Entf", can, Ask::one(id, true));
    if !can {
        rule(ui, th);
        let text = ui.painter().layout(fixed(t, id), font(12.0), th.soft, 222.0);
        let (r, resp) = ui.allocate_exact_size(vec2(264.0, text.size().y + 8.0), Sense::hover());
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, text.text()));
        ui.painter().galley(r.min + vec2(32.0, 2.0), text, th.soft);
        if let Some((label, what)) = wiz::known::settings(t, id) {
            if entry(ui, th, (Sign::Open, th.accent), label, "", true) {
                sys::open(&what);
            }
        }
    }
}

/// Warum sich das nicht löschen lässt.
fn fixed(t: &Tree, id: u32) -> String {
    if t.is_remote() {
        return "Auf Servern löscht wiz nichts".into();
    }
    if id == t.root {
        return "Den gescannten Ordner selbst löscht wiz nicht".into();
    }
    format!("Geschützt. {}", wiz::known::about(t, id).unwrap_or("Als Ganzes löscht wiz das nicht, nur Einzelnes darin".into()))
}

/// Was man ins Suchfeld schreiben kann.
const EXAMPLES: [(Sign, &str, &str); 9] = [
    (Sign::Search, "Größer als 1 GB", ">1 GB"),
    (Sign::Search, "Seit 1 Jahr unverändert", ">1 Jahr"),
    (Sign::Search, "Groß und alt", ">100 MB >1 Jahr"),
    (Sign::Search, "Diese Woche geändert", "<7 Tage"),
    (Sign::Search, "Nur eine Endung", "*.iso"),
    (Sign::Search, "Eine von mehreren", "*.zip | *.7z | *.rar"),
    (Sign::Search, "Name und Größe", "backup >10 MB"),
    (Sign::Search, "In einem Ordner", "Downloads\\*.zip"),
    (Sign::Search, "Ordner auslassen", ">1 GB !steamapps"),
];

/// Dasselbe für mehrere ausgewählte Einträge.
fn menu_all(ui: &mut Ui, th: &Theme, t: &Tree, ids: &[u32], acts: &mut Vec<Act>) {
    ui.spacing_mut().item_spacing.y = 0.0;
    if entry(ui, th, (Sign::Copy, th.soft), &format!("{} Pfade kopieren", num(ids.len() as u64)), "Strg+C", true) {
        acts.push(Act::Copy(ids.to_vec()));
    }
    rule(ui, th);
    if cfg!(windows) && entry(ui, th, (Sign::Cut, th.soft), "Alle ausschneiden", "Strg+X", ids.iter().any(|&i| movable(t, i))) {
        acts.push(Act::Cut(ids.to_vec()));
    }
    let can = ids.iter().any(|&i| removable(t, i));
    let binned = ids.iter().all(|&i| clean::note(t, i).is_some());
    if binned && entry(ui, th, (Sign::Up, th.accent), "Alle wiederherstellen", "", true) {
        acts.push(Act::Restore(ids.to_vec()));
    }
    for (icon, label, key, forever) in [((Sign::Trash, th.soft), "Alle in den Papierkorb …", "Entf", false), ((Sign::Close, th.danger), "Alle endgültig löschen …", "Umschalt+Entf", true)] {
        if (forever || !binned) && entry(ui, th, icon, label, key, can) {
            acts.push(Act::Ask(Ask { ids: ids.to_vec(), forever, tidy: false }));
        }
    }
}

/// In ein Textfeld springen. Was schon darin steht, ist ausgewählt, Tippen ersetzt es.
fn enter(ctx: &egui::Context, id: egui::Id, text: &str) {
    use egui::text::{CCursor, CCursorRange};
    let mut state = egui::TextEdit::load_state(ctx, id).unwrap_or_default();
    state.cursor.set_char_range(Some(CCursorRange::two(CCursor::new(0), CCursor::new(text.chars().count()))));
    state.store(ctx, id);
    ctx.memory_mut(|m| m.request_focus(id));
}

/// Wurde die Taste gerade gedrückt, und was dazu? Im selben Bild kann Strg schon wieder losgelassen sein.
fn struck(ctx: &egui::Context, key: K) -> Option<egui::Modifiers> {
    ctx.input(|i| {
        i.events.iter().find_map(|e| match e {
            egui::Event::Key { key: k, pressed: true, modifiers, .. } if *k == key => Some(*modifiers),
            _ => None,
        })
    })
}

/// Was wurde beim Klick gehalten?
fn click(ctx: &egui::Context) -> egui::Modifiers {
    ctx.input(|i| {
        let at = i.events.iter().find_map(|e| match e {
            egui::Event::PointerButton { modifiers, .. } => Some(*modifiers),
            _ => None,
        });
        at.unwrap_or(i.modifiers)
    })
}

/// Wurzel und Verwaltungsdateien von NTFS ($MFT, $LogFile …) lassen sich nicht löschen, auf Servern nichts.
fn removable(t: &Tree, id: u32) -> bool {
    if t.is_remote() || id == t.root || t.nodes[id as usize].parent == t.root && cfg!(windows) && t.name(id).starts_with('$') {
        return false;
    }
    !sys::protected(&t.label(id))
}

fn files(n: u64) -> String {
    if n == 1 { "1 Datei".into() } else { format!("{} Dateien", num(n)) }
}

/// Im Papierkorb heißen die Dateien anders, von dort holt sie nur Windows richtig zurück.
fn movable(t: &Tree, id: u32) -> bool {
    removable(t, id) && clean::note(t, id).is_none() && !sys::odd(&t.label(id))
}

/// „VLC, Runtime Broker (gehört zu Windows)“
fn who(users: &[sys::User]) -> String {
    let mut names: Vec<String> = Vec::new();
    for u in users {
        let n = if u.name.eq_ignore_ascii_case("Runtime Broker") { "Runtime Broker (gehört zu Windows)".into() } else { u.name.clone() };
        if !names.contains(&n) {
            names.push(n);
        }
    }
    names.join(", ")
}

fn scroller(name: &str) -> egui::ScrollArea {
    egui::ScrollArea::vertical().id_salt(name).auto_shrink(false).scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
}

/// Liste, in der die Zeile `at` zu sehen ist. Gerollt wird nur, wenn sie es noch nicht ist.
fn scrolled(ui: &Ui, name: &str, tall: f32, at: Option<usize>) -> egui::ScrollArea {
    let area = scroller(name);
    let Some(top) = at.map(|i| i as f32 * tall) else { return area };
    let (room, now) = (ui.available_height(), egui::scroll_area::State::load(ui.ctx(), ui.make_persistent_id(egui::IdSalt::new(name))).map_or(0.0, |s| s.clamped_offset().y));
    match () {
        _ if top < now => area.vertical_scroll_offset(if now - top > room { (top - room / 2.0).max(0.0) } else { top }),
        _ if top + tall > now + room => area.vertical_scroll_offset(if top - now > 2.0 * room { top - room / 2.0 } else { top + tall - room }),
        _ => area,
    }
}

/// Schöne Schrittweite für die Skala: 1, 2 oder 5 mal Zehnerpotenz, in GB (1024) gerechnet.
fn step(total: f64, count: f64) -> f64 {
    let raw = total / count;
    let p = 10f64.powf(raw.log10().floor());
    [1.0, 2.0, 5.0, 10.0].into_iter().map(|m| m * p).find(|s| *s >= raw).unwrap_or(raw)
}

// ---------- Ablauf ----------

impl App {
    fn new(cc: &eframe::CreationContext, path: String, run: Running, ctx: Arc<OnceLock<egui::Context>>) -> Self {
        let _ = ctx.set(cc.egui_ctx.clone());
        theme::fonts(&cc.egui_ctx);
        let dark = cc.egui_ctx.system_theme().is_none_or(|t| t == egui::Theme::Dark);
        let th = if dark { theme::DARK } else { theme::LIGHT };
        th.apply(&cc.egui_ctx);
        let ((tx, find), c) = (channel(), cc.egui_ctx.clone());
        std::thread::spawn(move || {
            for d in sys::drives() {
                let (tx, c) = (tx.clone(), c.clone());
                std::thread::spawn(move || {
                    if let Some(d) = sys::drive_info(&d).filter(|d| d.total > 0) {
                        let _ = tx.send(d);
                        c.request_repaint();
                    }
                });
            }
        });
        let admin = sys::is_admin();
        let mut app = Self::blank(ctx, th, admin, path, run, find);
        app.updates = updates::Updater::start(&cc.egui_ctx, admin);
        app
    }

    fn blank(ctx: Arc<OnceLock<egui::Context>>, th: Theme, admin: bool, path: String, run: Running, find: Receiver<DriveInfo>) -> Self {
        App {
            ctx,
            th,
            admin,
            drives: Vec::new(),
            find,
            input: path,
            run: Some(run),
            data: None,
            before: None,
            first: HashMap::new(),
            halted: false,
            failed: String::new(),
            #[cfg(windows)]
            resting: false,
            version: 0,
            metric: Metric::Alloc,
            tab: Tab::Folders,
            sort: [Order::BIG; 3],
            exts: None,
            open: HashSet::new(),
            rows: None,
            sel: None,
            scroll: false,
            query: String::new(),
            hits: None,
            focus: Focus::All,
            aged: false,
            ages: (u64::MAX, vec![]),
            within: false,
            root: 0,
            trip: Default::default(),
            map: None,
            help: false,
            anim: None,
            spare: None,
            wheel: 0.0,
            hover: None,
            ask: None,
            tidy: Default::default(),
            more: HashSet::new(),
            anchor: None,
            origins: Default::default(),
            bin: None,
            stuck: None,
            room: Default::default(),
            asking: None,
            spared: String::new(),
            wary: String::new(),
            plugin: None,
            note: None,
            gone: Vec::new(),
            back: None,
            seek: None,
            pack: Default::default(),
            updates: updates::Updater::idle(),
            title: String::new(),
            busy: None,
            cut: Default::default(),
            away: None,
            quiet: None,
            still: false,
            #[cfg(test)]
            cage: None,
        }
    }

    fn say(&mut self, text: impl Into<String>, bad: bool) {
        self.note = Some((text.into(), bad, Instant::now(), false));
    }

    /// Gerade wird etwas gelöscht, zurückgelegt oder gepackt.
    fn moving(&self) -> bool {
        self.bin.is_some() || self.back.is_some() || self.pack.busy()
    }

    /// Taskleiste: wie weit ein langer Scan ist, und Bescheid geben, wenn etwas Langes fertig ist.
    fn announce(&mut self, ctx: &egui::Context) {
        let title = match (&self.run, &self.data) {
            (Some(r), _) if r.since.elapsed() > Duration::from_secs(2) => match r.prog.share() {
                Some(s) => format!("{} % – {} – wiz", (s * 100.0) as u32, r.path),
                None => format!("{} wird gescannt – wiz", r.path),
            },
            (_, Some(d)) => format!("{} – wiz", d.path),
            _ => "wiz".into(),
        };
        if title != self.title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.title = title;
        }
        if self.run.is_some() || self.moving() || self.tidy.busy() {
            self.busy.get_or_insert_with(Instant::now);
            ctx.request_repaint_after(Duration::from_millis(500));
        } else if self.busy.take().is_some_and(|t| t.elapsed() > Duration::from_secs(5)) && ctx.input(|i| i.viewport().focused) != Some(true) {
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(egui::UserAttentionType::Informational));
        }
    }

    /// Steht eine Frage offen, die zu dem gehört, was gerade zu sehen ist?
    fn asked(&self) -> bool {
        self.ask.is_some() || self.stuck.is_some() || self.pack.asking() || self.tidy.asking()
    }

    /// Zurück aus dem Explorer oder einem anderen Programm: Was sich inzwischen geändert hat, holt wiz von
    /// selbst. Zu sehen ist nur das Ergebnis.
    fn returned(&mut self, ctx: &egui::Context) {
        let front = ctx.input(|i| i.viewport().focused) == Some(true);
        let away = if front { self.away.take() } else { Some(*self.away.get_or_insert_with(Instant::now)) };
        let open = self.asked() || self.plugin.is_some() || egui::Popup::is_any_open(ctx);
        let busy = open || self.run.is_some() || self.moving() || self.tidy.busy();
        if let Some(res) = self.quiet.as_ref().and_then(|q| sent(&q.1)) {
            self.quiet = None;
            match res.flatten() {
                _ if busy => {} // verworfen, beim nächsten Mal kommt es wieder mit
                Some(news) => self.arrive(news, true),
                None => self.still = true,
            }
        }
        let Some((d, away)) = self.data.as_ref().zip(away).filter(|_| front && !busy) else { return };
        let gone = |p: &String| std::fs::symlink_metadata(p).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
        if d.path == self.cut.0 && self.cut.1.iter().take(100).any(gone) {
            // eingefügt: Das muss zu sehen sein, auch wenn es ganz neu gelesen werden muss
            let path = d.path.clone();
            self.cut = Default::default();
            self.act(ctx, Act::Scan(path));
        } else if cfg!(windows) && !self.still && self.quiet.is_none() && away.elapsed() > Duration::from_secs(1) {
            self.quiet = Some(peek(d.clone(), ctx.clone()));
        }
    }

    /// Der Baum wird gleich geändert oder ersetzt.
    fn hush(&mut self) {
        if let Some((prog, _)) = self.quiet.take() {
            prog.stop.store(true, Relaxed);
        }
    }

    fn poll(&mut self) {
        while let Ok(d) = self.find.try_recv() {
            self.drives.retain(|x| x.root != d.root);
            self.drives.push(d);
            self.drives.sort_by(|a, b| a.root.cmp(&b.root));
        }
        if let Some(res) = self.run.as_ref().and_then(|r| sent(&r.rx)) {
            self.run = None;
            match res.unwrap_or_else(|| Err("Beim Scannen ist etwas schiefgegangen, bitte noch einmal versuchen".into())) {
                Ok(d) => self.arrive(d, false),
                Err(e) => match e.strip_prefix(wiz::remote::SETUP) {
                    Some(dir) => self.plugin = Some(dir.into()),
                    // ohne alten Stand steht es groß in der Mitte
                    None if self.data.is_none() => self.failed = e,
                    None => self.say(e, true),
                },
            }
        }
        if let Some(res) = self.bin.as_ref().and_then(|b| sent(&b.rx)) {
            let b = self.bin.take().unwrap();
            match res {
                Some(res) => {
                    let gone = Gone { paths: b.wish.list.iter().map(|x| x.path.clone()).collect(), since: b.since, until: SystemTime::now(), name: b.wish.name.clone() };
                    let done = b.job.done.load(Relaxed);
                    let undo = !b.wish.forever && res.gone > 0;
                    self.removed(b.wish, res, done);
                    if undo {
                        self.gone.push(gone);
                        if let Some(n) = &mut self.note {
                            (n.2, n.3) = (Instant::now(), true);
                        }
                    }
                }
                None => {
                    // was wirklich weg ist, weiß nur die Platte
                    self.reload();
                    self.say("Beim Löschen ist etwas schiefgegangen", true);
                }
            }
        }
        if let Some(res) = self.back.as_ref().and_then(|b| sent(&b.rx)) {
            let Returning { name, first, undo, .. } = self.back.take().unwrap();
            if res.as_ref().is_some_and(|r| r.1.is_some()) {
                // Für den Rest später noch einmal, aber ganz nach hinten, damit es die anderen nicht aufhält
                undo.into_iter().for_each(|g| self.gone.insert(0, g));
            }
            self.reload();
            self.seek = res.as_ref().is_some_and(|r| r.0 > 0).then_some(first);
            match res {
                Some((0, None)) => self.say("Es war nichts zurückzulegen", false),
                Some((_, None)) => self.say(format!("{name} wieder am alten Ort"), false),
                Some((0, Some(why))) => self.say(format!("Nicht zurückgelegt: {why}"), true),
                Some((n, Some(why))) => self.say(format!("Nur {} zurückgelegt, beim Rest: {why}", num(n as u64)), true),
                None => self.say("Beim Zurücklegen ist etwas schiefgegangen", true),
            }
        }
        if let Some((text, bad)) = self.pack.poll() {
            self.reload();
            self.say(text, bad);
        }
        let searching = self.tidy.busy();
        if let Some(e) = self.tidy.poll(self.data.as_ref().map(|d| &d.tree)) {
            self.say(e, true);
        }
        // Von gleichen Dateien muss jetzt eine übrig bleiben, die offene Frage stimmt vielleicht nicht mehr
        if searching && !self.tidy.busy() && self.ask.take_if(|a| a.tidy).is_some() {
            self.say("Doppelte Dateien sind gefunden, bitte die Häkchen noch einmal ansehen", false);
        }
    }

    /// `quiet`: Danach hat niemand gefragt, dann bleibt auch die Dauer des letzten Scans stehen.
    fn arrive(&mut self, a: Arrival, quiet: bool) {
        // Auswahl, offene Ordner und Ausschnitt sollen bleiben. Freie Nummern werden neu vergeben, nach
        // einem vollen Scan meist alle: Dasselbe ist nur, was noch am selben Ort liegt.
        let (mut before, mut ext, mut places, mut stable) = (None, None, HashMap::new(), false);
        if let Some(o) = self.data.as_ref().filter(|o| if let Arrival::Whole(d) = &a { d.path == o.path } else { true }) {
            let t = &o.tree;
            before = Some(t.alloc(t.root)).filter(|_| t.missing == 0);
            stable = !matches!(&a, Arrival::Whole(d) if d.tree.mark.is_none() || t.mark.is_none());
            let all = self.open.iter().chain(&self.more).chain(self.tidy.marks()).chain(&self.sel).chain(&self.anchor).chain([&self.root]).chain(self.trip.iter().flatten());
            places = all.filter(|&&i| t.exists(i)).map(|&i| (i, (t.is_dir(i), t.label(i)))).collect();
            if let Focus::Ext(e) = self.focus {
                ext = Some(t.exts[e as usize].name.clone()); // auch Endungen werden neu nummeriert
            }
        }
        match a {
            Arrival::Whole(d) => {
                self.still = false;
                let old = self.data.replace(Arc::new(d));
                // mehrere Millionen Einträge freigeben soll das Bild nicht aufhalten
                std::thread::spawn(move || drop(old));
            }
            Arrival::News(news, drive) => {
                let Some(d) = own(&mut self.data) else {
                    if quiet {
                        return;
                    }
                    let path = self.data.as_ref().map(|d| d.path.clone());
                    return self.scan(path.unwrap_or_default(), true);
                };
                let was = (d.tree.secs, std::mem::take(&mut d.tree.method));
                d.tree.update(news);
                if quiet {
                    (d.tree.secs, d.tree.method) = was;
                }
                (d.kinds, d.drive) = (kinds(&d.tree), drive);
            }
        }
        let Some(d) = self.data.clone() else { return };
        let t = &d.tree;
        // Kleinkram soll nicht verdrängen, was sich vorher getan hat
        if !quiet || before.is_some_and(|b| b.abs_diff(t.alloc(t.root)) >= 1 << 20) {
            self.before = before.filter(|_| t.missing == 0);
        }
        if let Some(x) = &d.drive {
            self.first.entry(x.root.clone()).or_insert(x.free);
        }
        let same = |i: u32| places.get(&i).is_some_and(|(dir, path)| t.exists(i) && t.is_dir(i) == *dir && t.label(i) == *path);
        // Nach dem Pfad suchen dauert. Tausende Einträge auf einmal hat nur „alles auswählen“
        let few = places.len() <= 2000;
        let to = |i: u32| if same(i) { Some(i) } else { places.get(&i).filter(|_| few).and_then(|(dir, path)| t.find(path).filter(|&n| t.is_dir(n) == *dir)) };
        self.open = self.open.iter().filter_map(|&i| to(i)).filter(|&i| t.dir(i).is_some()).collect();
        self.sel = self.sel.and_then(to);
        self.anchor = self.anchor.and_then(to);
        self.more = self.more.iter().filter_map(|&i| to(i)).collect();
        if self.sel.is_none() {
            // die zuletzt angeklickte gibt es nicht mehr, die anderen bleiben ausgewählt
            self.sel = self.more.iter().next().copied();
            self.sel.map(|s| self.more.remove(&s));
        }
        self.trip = std::mem::take(&mut self.trip).map(|way| way.into_iter().filter_map(to).collect());
        if stable {
            self.tidy.keep(same);
        } else {
            self.tidy.reset();
        }
        self.root = to(self.root).filter(|&r| t.dir(r).is_some()).unwrap_or(t.root);
        self.focus = match self.focus {
            Focus::Ext(_) => ext.and_then(|name| t.exts.iter().position(|x| x.name == name)).map_or(Focus::All, |i| Focus::Ext(i as u32)),
            f => if places.is_empty() { Focus::All } else { f },
        };
        self.open.insert(t.root);
        self.ask = None;
        self.anim = None;
        if !quiet {
            self.input = d.path.clone(); // sonst wäre weg, was jemand gerade tippt
        }
        if let Some(new) = &d.drive {
            if let Some(x) = self.drives.iter_mut().find(|x| x.root == new.root) {
                *x = new.clone();
            }
        }
        self.changed();
        // eben zurückgeholt: gleich auswählen
        if let Some(i) = self.seek.take_if(|_| !quiet).and_then(|p| t.find(&p)) {
            self.pick(Some(i));
            self.reveal(i);
        }
    }

    /// Baum hat sich geändert: alles Abgeleitete neu rechnen.
    fn changed(&mut self) {
        self.version += 1;
        self.rows = None;
        self.hits = None;
        self.exts = None;
        self.hover = None;
        self.origins.borrow_mut().clear();
        // Ein offenes Menü gehört zu einer Zeile, und dort steht jetzt vielleicht etwas anderes
        if let Some(ctx) = self.ctx.get() {
            egui::Popup::close_all(ctx);
        }
        if let Some(d) = &self.data {
            self.tidy.refresh(&d.tree);
        }
    }

    /// Gelöschtes aus dem Baum nehmen, ohne neu zu scannen.
    fn forget(&mut self, id: u32) {
        let Some(d) = own(&mut self.data) else { return };
        if !d.tree.exists(id) {
            return;
        }
        if d.tree.is_under(self.root, id) {
            self.root = d.tree.nodes[id as usize].parent;
        }
        // Danach ist die nächste Zeile dran. Der Ordner darüber steht nur in der Ordnerliste
        let next = match (self.tab, &self.hits) {
            (Tab::Folders, _) => Some(d.tree.nodes[id as usize].parent),
            (Tab::Files, Some(h)) => h.ids.iter().position(|&i| i == id).and_then(|at| h.ids[at..].iter().chain(h.ids[..at].iter().rev()).copied().find(|&i| !d.tree.is_under(i, id))),
            _ => None,
        };
        d.tree.remove(id);
        let t = &d.tree;
        self.open.retain(|&i| t.dir(i).is_some());
        self.more.retain(|&i| t.exists(i));
        if self.sel.is_some_and(|s| !t.exists(s)) {
            self.pick(next);
        }
        self.changed();
    }

    fn scan(&mut self, path: String, full: bool) {
        if self.run.is_some() || self.moving() || path.trim().is_empty() {
            return;
        }
        self.hush();
        self.note = None;
        self.seek = None;
        self.halted = false;
        self.failed.clear();
        self.input = path.clone();
        let other = self.data.as_ref().is_some_and(|d| d.path != path);
        let old = self.data.clone().filter(|_| !full && !other);
        self.run = Some(Running { other, ..start(&path, self.metric, old, self.ctx.clone()) });
    }

    fn go(&mut self, to: u32) {
        let from = self.root;
        self.fly(to);
        if self.root != from {
            self.trip[0].push(from);
            self.trip[1].clear();
        }
    }

    /// Zurück (0) oder vor (1) auf der Karte. Was es nicht mehr gibt, wird übersprungen.
    fn again(&mut self, way: usize) {
        let from = self.root;
        while let Some(to) = self.trip[way].pop() {
            self.fly(to);
            if self.root != from {
                return self.trip[1 - way].push(from);
            }
        }
    }

    fn fly(&mut self, to: u32) {
        let Some(d) = self.data.clone() else { return };
        if to == self.root || d.tree.kids(to).is_empty() {
            return;
        }
        let into = d.tree.is_under(to, self.root);
        if let Some(m) = &self.map {
            let full = vec2(m.key.px[0] as f32, m.key.px[1] as f32);
            let part = |r: Rect| Rect::from_min_max((r.min.to_vec2() / full).to_pos2(), (r.max.to_vec2() / full).to_pos2());
            // hinaus: der Platz steht erst fest, wenn die neue Karte gezeichnet ist
            let area = if into { m.area(to).map(part) } else { Some(Rect::NOTHING) };
            self.anim = area.map(|area| Anim { old: m.sheet.clone(), area, into, since: Instant::now() });
        }
        self.root = to;
        self.hover = None;
        if self.within {
            self.recount();
        }
    }

    /// Die Listen zeigen nicht mehr das Richtige.
    fn recount(&mut self) {
        (self.hits, self.exts) = (None, None);
    }

    /// Ab hier zählt, was in den Listen steht.
    fn base(&self, t: &Tree) -> u32 {
        if self.within { self.root } else { t.root }
    }

    /// Zeile über den Listen, solange die Karte nur einen Ordner zeigt.
    fn limit(&mut self, ui: &mut Ui, t: &Tree) {
        if self.root == t.root {
            return;
        }
        let th = self.th;
        let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 24.0), Sense::click());
        let text = format!("Nur in „{}“", self.title(t, self.root));
        resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, self.within, &text));
        ui.painter().rect_filled(r, 0, if resp.hovered() { map::mix(th.raised, th.accent, 0.14) } else { th.raised });
        tick(ui, &th, pos2(r.min.x + 16.0, r.center().y), if self.within { Tick::On } else { Tick::Off });
        left(ui, r.min.x + 30.0, r.center().y, &text, font(12.0), th.text, r.width() - 40.0);
        focus_ring(ui, &th, &resp);
        if resp.on_hover_text("Der Ordner, den die Karte gerade zeigt").clicked() {
            self.within = !self.within;
            self.recount();
        }
    }

    /// Genau diesen einen Eintrag auswählen.
    fn pick(&mut self, id: Option<u32>) {
        (self.sel, self.anchor) = (id, id);
        self.more.clear();
    }

    /// Strg+Klick: dazunehmen oder wieder weglassen.
    fn add(&mut self, id: u32) {
        self.anchor = Some(id);
        if self.sel == Some(id) {
            self.sel = self.more.iter().next().copied();
            self.sel.map(|s| self.more.remove(&s));
        } else if !self.more.remove(&id) {
            self.more.extend(self.sel.replace(id));
        }
    }

    /// Umschalt+Klick: alles von der letzten Auswahl bis hier, so wie es gerade in der Liste steht.
    fn span(&mut self, id: u32) {
        let list: Vec<u32> = match self.tab {
            Tab::Folders => self.rows.iter().flatten().map(|r| r.0).collect(),
            Tab::Files => self.hits.iter().flat_map(|h| &h.ids).copied().collect(),
            _ => vec![],
        };
        let place = |i: Option<u32>| i.and_then(|i| list.iter().position(|&x| x == i));
        let (Some(a), Some(b)) = (place(self.anchor.or(self.sel)), place(Some(id))) else { return self.pick(Some(id)) };
        self.anchor = Some(list[a]);
        self.sel = Some(id);
        self.more = list[a.min(b)..=a.max(b)].iter().copied().filter(|&i| i != id).collect();
    }

    /// Was Doppelklick und Eingabetaste in der Liste tun.
    fn enter(&self, t: &Tree, id: u32) -> Option<Act> {
        match self.tab {
            Tab::Folders if t.elsewhere(id) => Some(Act::Scan(t.label(id))),
            Tab::Folders if t.is_dir(id) => Some(Act::Toggle(id)),
            // Dateien auf einem Server lassen sich von hier aus nicht öffnen
            _ if t.is_remote() => None,
            Tab::Folders => Some(Act::Open(id)),
            Tab::Files => Some(Act::Explorer(id)),
            _ => None,
        }
    }

    /// Was in diesem Reiter mit der Maus geht, solange nichts ausgewählt ist.
    fn tip(&self) -> &'static str {
        match self.tab {
            Tab::Folders => "Rechtsklick: öffnen oder löschen. Doppelklick oder Mausrad: auf der Karte in einen Ordner hinein",
            Tab::Files => "Rechtsklick: öffnen oder löschen. Doppelklick: im Ordner zeigen",
            Tab::Types => "Klick: auf der Karte hervorheben. Doppelklick: alle Dateien damit auflisten",
            Tab::Tidy => "Ankreuzen, dann unten auf „Löschen“. Klick auf eine Zeile: aufklappen",
        }
    }

    /// Reiter wechseln. Mehrfach ausgewählt bleibt nur, was man auch sieht.
    fn turn(&mut self, to: Tab) {
        if self.tab != to {
            self.tab = to;
            self.more.clear();
        }
    }

    fn is_on(&self, id: u32) -> bool {
        self.sel == Some(id) || self.more.contains(&id)
    }

    /// Alles Ausgewählte, das Größte zuerst. Was in einem ausgewählten Ordner steckt, zählt nicht doppelt.
    fn picked(&self, t: &Tree) -> Vec<u32> {
        let covered = |i: u32| {
            let mut up = i;
            while up != t.root {
                up = t.nodes[up as usize].parent;
                if self.is_on(up) {
                    return true;
                }
            }
            false
        };
        let mut v: Vec<u32> = self.sel.iter().chain(&self.more).copied().filter(|&i| t.exists(i)).collect();
        if v.len() > 1 {
            v.retain(|&i| !covered(i));
            v.sort_by_key(|&i| (std::cmp::Reverse(t.weight(i)), i));
        }
        v
    }

    /// In der Ordnerliste zeigen, dafür alles darüber aufklappen.
    fn reveal(&mut self, id: u32) {
        let Some(d) = self.data.clone() else { return };
        let mut i = id;
        while i != d.tree.root && i != NONE {
            i = d.tree.nodes[i as usize].parent;
            self.open.insert(i);
        }
        self.rows = None;
        self.scroll = true;
    }

    /// Was der Zufallstest nicht darf: andere Ordner, andere Programme, Einstellungen.
    #[cfg(test)]
    fn caged(&self, a: &Act) -> bool {
        let inside = |p: &str, c: &std::path::Path| std::path::Path::new(p).starts_with(c) && !p.contains("..");
        self.cage.as_ref().is_some_and(|c| match a {
            Act::Scan(p) | Act::Full(p) => !inside(p, c),
            Act::Open(_) | Act::Explorer(_) | Act::Cut(_) | Act::Again(true) | Act::Updates | Act::Admin | Act::Undo | Act::Restore(_) => true,
            _ => false,
        })
    }

    fn act(&mut self, ctx: &egui::Context, a: Act) {
        #[cfg(test)]
        if self.caged(&a) {
            return;
        }
        let path = |s: &Self, id: u32| s.data.as_ref().map(|d| d.tree.label(id)).unwrap_or_default();
        // auf Servern wird nur angeschaut
        if matches!(a, Act::Open(_) | Act::Explorer(_) | Act::Ask(..) | Act::Delete(..) | Act::Restore(..)) && self.data.as_ref().is_some_and(|d| d.tree.is_remote()) {
            return self.say("Auf Servern zeigt wiz nur an. Den Pfad kannst du kopieren", false);
        }
        match a {
            Act::Scan(p) => self.scan(p, false),
            Act::Full(p) => self.scan(p, true),
            Act::Pick(id) => {
                // in einer Liste gehören Strg und Umschalt zum Klick
                let m = click(ctx);
                match (m.shift, m.command) {
                    (true, _) => self.span(id),
                    (_, true) => self.add(id),
                    _ => self.pick(Some(id)),
                }
            }
            Act::Reveal(id) => {
                if self.tab != Tab::Files {
                    self.turn(Tab::Folders);
                }
                if click(ctx).command { self.add(id) } else { self.pick(Some(id)) }
                self.reveal(id);
            }
            Act::Toggle(id) => {
                if !self.open.remove(&id) {
                    self.open.insert(id);
                } else if let Some(d) = &self.data {
                    // zugeklappt: Was darin ausgewählt war, sieht jetzt niemand mehr
                    let hidden = |i: u32| i != id && d.tree.is_under(i, id);
                    self.more.retain(|&i| !hidden(i));
                    if self.sel.is_some_and(hidden) {
                        self.more.remove(&id);
                        (self.sel, self.anchor) = (Some(id), Some(id));
                    }
                }
                self.rows = None;
            }
            Act::Zoom(id) => self.go(id),
            Act::Turn(way) => self.again(way),
            Act::Largest(id) => {
                self.go(id);
                self.turn(Tab::Files);
                (self.within, self.focus) = (true, Focus::All);
                self.sort[Tab::Files as usize] = Order::BIG;
                self.query.clear();
                self.recount();
            }
            Act::Open(id) => sys::open(&path(self, id)),
            Act::Explorer(id) => sys::show(&path(self, id)),
            Act::Copy(ids) => {
                ctx.copy_text(ids.iter().map(|&i| path(self, i)).collect::<Vec<_>>().join("\n"));
                self.say(if ids.len() == 1 { "Pfad kopiert".into() } else { format!("{} Pfade kopiert", num(ids.len() as u64)) }, false);
            }
            Act::Cut(mut ids) => {
                let Some(d) = self.data.clone() else { return };
                ids.retain(|&i| d.tree.exists(i) && movable(&d.tree, i));
                let paths: Vec<String> = ids.iter().map(|&i| d.tree.label(i)).collect();
                let what = match ids[..] {
                    [] => return,
                    [one] => d.tree.name(one).to_owned(),
                    _ => format!("{} Einträge", num(ids.len() as u64)),
                };
                #[cfg(all(windows, not(test)))]
                if !sys::cut(&paths) {
                    return self.say("Die Zwischenablage ist gerade belegt", true);
                }
                self.cut = (d.path.clone(), paths);
                self.say(format!("{what} ausgeschnitten, jetzt im Explorer am neuen Ort einfügen"), false);
            }
            Act::Pack(id) => {
                if let Some(d) = self.data.clone().filter(|d| !self.moving() && wiz::pack::able(&d.tree, id)) {
                    self.pack.ask(ctx, d, id);
                }
            }
            Act::Ask(mut a) => {
                self.spared.clear();
                self.wary.clear();
                if let Some(d) = self.data.clone() {
                    let t = &d.tree;
                    let (ids, stay): (Vec<u32>, Vec<u32>) = a.ids.iter().filter(|&&i| t.exists(i)).partition(|&&i| removable(t, i));
                    match (&ids[..], &stay[..]) {
                        (_, []) => {}
                        ([], [one, ..]) => return self.say(fixed(t, *one), false),
                        (_, [one]) => self.spared = format!(" {} ist geschützt und bleibt.", t.label(*one)),
                        _ => self.spared = format!(" {} weitere sind geschützt und bleiben.", num(stay.len() as u64)),
                    }
                    a.ids = ids;
                }
                // Hier gilt, was die Gruppe sagt: manche Ordner nur leeren, von gleichen Dateien eine behalten
                a.tidy |= self.tab == Tab::Tidy && a.ids.iter().all(|&i| self.tidy.lists(i));
                if let Some(t) = self.data.as_ref().map(|d| &d.tree) {
                    let owner = |i| wiz::known::owner(t, i).filter(|_| !a.tidy);
                    let hint = |&i: &u32| wiz::known::about(t, i).filter(|x| x.contains("löschen")).or_else(|| owner(i));
                    let mut seen = HashSet::new();
                    let wary: Vec<String> = a.ids.iter().filter(|&&i| t.exists(i)).filter_map(hint).filter(|x| seen.insert(x.clone())).collect();
                    self.wary = match &wary[..] {
                        [] => String::new(),
                        [one] => one.clone(),
                        [one, more @ ..] => format!("{one}. Dazu noch {} mit so einem Hinweis", num(more.len() as u64)),
                    };
                }
                // was schon im Papierkorb liegt, kann nur noch ganz weg
                a.forever |= self.data.as_ref().is_some_and(|d| a.ids.iter().any(|&i| d.tree.exists(i) && clean::note(&d.tree, i).is_some()));
                (self.room, self.asking) = (Default::default(), None);
                #[cfg(all(windows, not(test)))]
                if let Some(d) = self.data.as_ref().filter(|d| a.bin() && a.ids.first().is_some_and(|&i| d.tree.exists(i))) {
                    let (path, room, c) = (d.tree.label(a.ids[0]), self.room.clone(), ctx.clone());
                    self.asking = Some(Instant::now());
                    std::thread::spawn(move || {
                        let _ = room.set(sys::bin_room(&path));
                        c.request_repaint();
                    });
                }
                (self.ask, self.stuck) = (Some(a), None);
            }
            Act::Delete(Ask { mut ids, forever, tidy }) => {
                let Some(d) = self.data.clone() else { return };
                let t = &d.tree;
                ids.retain(|&i| t.exists(i) && removable(t, i));
                let gone: HashSet<u32> = ids.iter().copied().collect();
                let aged = if tidy { self.tidy.aged() } else { Default::default() };
                let mut list = Vec::new();
                ids.sort_by_key(|&i| tidy && self.tidy.archive(i).is_some());
                ids.retain(|&i| {
                    let Ok(twin) = (if tidy { self.tidy.other(t, i, &gone) } else { Ok(None) }) else { return false };
                    list.push(Target {
                        path: t.label(i),
                        files: t.dir(i).map_or(1, |x| x.files as u64),
                        size: t.alloc(i).max(t.size(i)),
                        inside: tidy && self.tidy.inside(i),
                        proof: twin.map(|(size, me, keep)| Proof::Twin(size, me, t.label(keep.id), keep)).or_else(|| self.tidy.archive(i).filter(|_| tidy).cloned().map(Proof::Archive)).or_else(|| aged.get(&i).copied().map(Proof::Old)),
                        note: clean::note(t, i),
                    });
                    true
                });
                let Some(&first) = ids.first() else { return };
                let w = Wish {
                    version: self.version,
                    list,
                    name: if ids.len() == 1 { self.origin(t, first).map_or_else(|| t.name(first).to_owned(), |o| o.0) } else { format!("{} Einträge", num(ids.len() as u64)) },
                    dir: ids.len() > 1 || t.is_dir(first),
                    files: ids.iter().map(|&i| t.dir(i).map_or(1, |x| x.files as u64)).sum(),
                    size: ids.iter().map(|&i| t.alloc(i)).sum(),
                    ids,
                    forever,
                    tidy,
                };
                self.remove(ctx, w, None);
            }
            Act::Undo => {
                if self.moving() {
                    return;
                }
                let Some(g) = self.gone.pop() else { return self.say("In diesem Fenster kam noch nichts in den Papierkorb", false) };
                self.put_back(ctx, g.name.clone(), g.paths[0].clone(), Some(g.clone()), move || remove::undo(&g.paths, g.since, g.until));
            }
            Act::Restore(ids) => {
                let Some(d) = self.data.clone().filter(|_| !self.moving()) else { return };
                let t = &d.tree;
                let list: Vec<(String, String)> = ids.iter().filter(|&&i| t.exists(i)).filter_map(|&i| Some((clean::note(t, i)?, self.origin(t, i)?.0))).collect();
                let name = match &list[..] {
                    [] => return self.say("Der alte Ort ist nicht vermerkt", true),
                    [one] => one.1.clone(),
                    _ => format!("{} Einträge", num(list.len() as u64)),
                };
                self.put_back(ctx, name, list[0].1.clone(), None, move || {
                    let (mut n, mut bad) = (0, None);
                    for (note, to) in list {
                        match remove::restore(note.as_ref(), &to) {
                            Ok(()) => n += 1,
                            Err(why) => _ = bad.get_or_insert(why),
                        }
                    }
                    sys::refresh_bin();
                    (n, bad)
                });
            }
            Act::Again(close) => {
                if self.run.is_none() {
                    if let Some(s) = self.stuck.take() {
                        self.remove(ctx, s.wish, close.then_some(s.trouble));
                    }
                }
            }
            Act::Halt => {
                if let Some(b) = &self.bin {
                    b.job.halt();
                }
                self.pack.halt();
            }
            Act::Stop => {
                if let Some(run) = self.run.take() {
                    run.prog.stop.store(true, Relaxed);
                    self.halted = true;
                    if let Some(d) = &self.data {
                        self.input = d.path.clone();
                        self.say("Scan gestoppt, zu sehen ist weiter der vorige Stand", false);
                    }
                }
            }
            Act::Enough => {
                if let Some(run) = &self.run {
                    run.prog.enough.store(true, Relaxed);
                }
            }
            Act::Focus(f) => {
                self.focus = if self.focus == f { Focus::All } else { f };
                self.hits = None;
            }
            Act::Aged(on) => {
                self.aged = on;
                if matches!(self.focus, Focus::Kind(_) | Focus::Age(_)) {
                    (self.focus, self.hits) = (Focus::All, None);
                }
            }
            Act::Metric(m) => {
                self.metric = m;
                self.hush();
                if let Some(d) = own(&mut self.data) {
                    d.tree.metric = m;
                    d.tree.finish();
                    self.changed();
                }
            }
            Act::Dark(dark) => {
                self.th = if dark { theme::DARK } else { theme::LIGHT };
                self.th.apply(ctx);
                ctx.send_viewport_cmd(egui::ViewportCommand::SetTheme(if dark { egui::SystemTheme::Dark } else { egui::SystemTheme::Light }));
            }
            Act::Updates => {
                self.updates.toggle(ctx);
                self.say(if self.updates.on() { "wiz sucht beim Start nach neuen Versionen" } else { "wiz sucht nicht mehr nach neuen Versionen" }, false);
            }
            Act::Admin => {
                #[cfg(windows)]
                if sys::relaunch_admin(&arguments(&self.input)) {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
    }

    /// Sichtbare Zeilen des Ordnerbaums.
    fn build_rows(&self, t: &Tree) -> Vec<Row> {
        let sort = self.sort[Tab::Folders as usize];
        let sorted = |id: u32| -> Vec<u32> {
            let mut v = t.kids(id).to_vec(); // schon nach Größe
            match sort.by {
                By::Size if sort.up => v.reverse(),
                By::Size => {}
                By::Name => v.sort_by_cached_key(|&i| t.name(i).to_lowercase()),
                By::Date => v.sort_by_key(|&i| t.mtime(i)),
                By::Files => v.sort_by_key(|&i| t.dir(i).map_or(0, |d| d.files as u64 + 1)),
            }
            if sort.by != By::Size && !sort.up {
                v.reverse();
            }
            v
        };
        let mut out = Vec::new();
        let mut stack = vec![(t.root, 0u16, 0u64)];
        while let Some((id, lvl, more)) = stack.pop() {
            out.push((id, lvl, more));
            if self.open.contains(&id) {
                let bit = 1u64.checked_shl(lvl as u32 + 1).unwrap_or(0);
                stack.extend(sorted(id).into_iter().rev().enumerate().map(|(i, k)| (k, lvl + 1, if i == 0 { more } else { more | bit })));
            }
        }
        out
    }

    /// Suche und Filter über alle Dateien (bei Textsuche auch Ordner).
    fn find(&self, d: &Data) -> Hits {
        let (t, start) = (&d.tree, Instant::now());
        let (q, focus, sort) = (self.query.trim(), self.focus, self.sort[Tab::Files as usize]);
        let now = theme::now();
        let (want, base) = (Wanted::read(q, now), self.base(t));
        let mut all: Vec<(u64, u32)> = t
            .nodes
            .par_iter()
            .enumerate()
            .filter(|&(i, n)| {
                n.name != 0
                    && match focus {
                        Focus::All => want.dirs || !n.is_dir(),
                        Focus::Kind(k) => !n.is_dir() && d.kinds.get(n.ext() as usize).copied().unwrap_or(OTHER) == k,
                        Focus::Ext(e) => !n.is_dir() && n.ext() == e,
                        Focus::Age(a) => !n.is_dir() && age_of(n.mtime, now) == a,
                    }
                    && (q.is_empty() || want.fits(t, i as u32))
                    && t.dir(n.parent).is_some()
                    && (base == t.root || i as u32 != base && t.is_under(i as u32, base))
            })
            .map(|(i, n)| {
                let key = match sort.by {
                    By::Name => initials(t.arena.get(n.name)),
                    By::Date => n.mtime as u64,
                    _ => t.weight(i as u32),
                };
                (key, i as u32)
            })
            .collect();
        // Ordner nicht mitzählen, ihr Inhalt steckt sonst doppelt drin
        let sum = all.par_iter().filter(|x| !t.is_dir(x.1)).map(|x| t.weight(x.1)).sum();
        let count = all.len();
        let order = |a: &(u64, u32), b: &(u64, u32)| {
            let names = || if sort.by == By::Name { t.name(a.1).to_lowercase().cmp(&t.name(b.1).to_lowercase()) } else { std::cmp::Ordering::Equal };
            sort.turn(a.0.cmp(&b.0).then_with(names)).then(a.1.cmp(&b.1))
        };
        if count > SHOWN {
            all.select_nth_unstable_by(SHOWN, order);
            all.truncate(SHOWN);
        }
        all.par_sort_unstable_by(order);
        wiz::prof("Suche", start.elapsed());
        Hits { ids: all.into_iter().map(|x| x.1).collect(), count, sum }
    }

    // ---------- Kopfzeile ----------

    fn bar(&mut self, ui: &mut Ui, d: Option<&Data>, acts: &mut Vec<Act>) {
        let th = self.th;
        let busy = self.run.is_some();
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            let now = self.run.as_ref().map(|r| r.path.clone()).or(d.map(|d| d.path.clone())).unwrap_or_default();
            // im Feld steht schon etwas anderes: Dann meint auch der Knopf das
            let fresh = !busy && !self.input.trim().is_empty() && self.input != now;
            // bei vielen Laufwerken im kleinen Fenster nur die Buchstaben
            let names: Vec<f32> = self.drives.iter().map(|x| fit(ui, &x.name, strong(13.0), th.text, 90.0).size().x.ceil().max(16.0)).collect();
            let slim = names.iter().map(|w| w + 48.0).sum::<f32>() + 764.0 > ui.available_width();
            // reicht auch das nicht, gibt der Knopf zum Scannen seine Beschriftung her
            let tight = names.iter().map(|w| w + 18.0).sum::<f32>() + 764.0 > ui.available_width();
            // und bliebe vom Pfadfeld kaum etwas, stehen die Laufwerke in einer Liste
            let listed = tight && ui.available_width() - names.iter().map(|w| w + 18.0).sum::<f32>() - 496.0 < 160.0;
            if listed {
                let inside = |x: &&DriveInfo| now.get(..x.root.len()).is_some_and(|p| p.eq_ignore_ascii_case(&x.root));
                let here = self.drives.iter().filter(inside).max_by_key(|x| x.root.len());
                let b = Button { icon: Sign::Down, ink: Some(th.soft), text: here.map_or("Laufwerke", |x| &x.name), hint: "Laufwerk wählen", ..Default::default() }.show(ui, &th);
                egui::Popup::menu(&b).show(|ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    for x in &self.drives {
                        let mine = here.is_some_and(|h| h.root == x.root);
                        if entry(ui, &th, (if mine { Sign::Check } else { Sign::None }, th.accent), &format!("{}  {}", x.name, x.label), &format!("{} frei", bytes(x.free)), !busy) {
                            acts.push(Act::Scan(x.root.clone()));
                        }
                    }
                });
            }
            for (x, &text) in self.drives.iter().zip(&names).filter(|_| !listed) {
                let (r, resp) = ui.allocate_exact_size(vec2(text + if slim { 16.0 } else { 46.0 }, BUTTON), Sense::click());
                let here = now.eq_ignore_ascii_case(&x.root);
                let used = x.total.saturating_sub(x.free);
                resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, !busy, here, format!("Laufwerk {} scannen", x.name)));
                let down = here || resp.is_pointer_button_down_on();
                bevel(ui, &th, r, if resp.hovered() && !down { map::mix(th.raised, th.accent, 0.12) } else { th.raised }, down);
                if here {
                    parts::chosen(ui, &th, r);
                }
                let push = if down { 1.0 } else { 0.0 };
                left(ui, r.min.x + 8.0 + push, r.center().y + push, &x.name, if here { strong(13.0) } else { font(13.0) }, th.text, text + 1.0);
                let full = used as f32 / x.total.max(1) as f32;
                if !slim {
                    meter(ui, Rect::from_min_size(pos2(r.max.x - 34.0 + push, r.center().y - 4.0 + push), vec2(26.0, 9.0)), full, th.accent, th.mute, th.well);
                }
                focus_ring(ui, &th, &resp);
                if resp.on_hover_text(format!("{} {}\n{} von {} belegt", if x.label.is_empty() { "Laufwerk" } else { &x.label }, x.fs, bytes(used), bytes(x.total))).clicked() && !busy {
                    acts.push(Act::Scan(x.root.clone()));
                }
            }
            ui.add_space(6.0);
            // auch neben der Liste kann es eng werden, wenn jemand alles größer stellt
            let short = tight && !listed || ui.available_width() < 700.0;
            let (label, wide, rest) = if short { ("", 0.0, 490.0) } else { (if busy { "Stoppen" } else if fresh { "Scannen" } else { "Neu scannen" }, 122.0, 584.0) };
            // In der Schrift von Windows sind „Belegt“ und „Dateigröße“ zusammen 99 breit, unter Linux oft breiter
            let words: f32 = ["Belegt", "Dateigröße"].map(|w| fit(ui, w, font(13.0), th.text, 200.0).size().x).iter().sum();
            let width = (ui.available_width() - rest - (words - 99.0).max(0.0)).clamp(56.0, 380.0);
            let r = field(ui, &mut self.input, egui::Id::unique("ziel"), TARGET.0, width, 7, 7).on_hover_text(TARGET.1);
            if r.lost_focus() && ui.input(|i| i.key_pressed(K::Enter)) {
                acts.push(Act::Scan(self.input.clone()));
            }
            ui.add_space(4.0);
            let scan = if busy {
                Button { icon: Sign::Stop, ink: Some(th.danger), text: label, hint: "Scan abbrechen (Esc)", min: wide, ..Default::default() }
            } else {
                Button { icon: Sign::Rescan, ink: Some(th.accent), text: label, hint: if fresh { "Diesen Ordner scannen (Eingabe)" } else { RESCAN }, min: wide, ..Default::default() }
            };
            let clicked = scan.show(ui, &th).clicked();
            if clicked && busy {
                acts.push(Act::Stop);
            } else if clicked {
                let target = d.filter(|_| !fresh).map_or_else(|| self.input.clone(), |d| d.path.clone());
                acts.push(if click(ui.ctx()).shift { Act::Full(target) } else { Act::Scan(target) });
            }
            // Stoppuhr: läuft beim Scannen mit und bleibt danach stehen
            let (r, resp) = ui.allocate_exact_size(vec2(82.0, BUTTON), Sense::hover());
            sunk(ui, &th, r, th.well);
            let (t, c) = match (&self.run, d) {
                (Some(run), _) => (Some(run.since.elapsed().as_secs_f64()), th.accent),
                (None, d) => (d.map(|d| d.tree.secs), th.text),
            };
            let t = t.map_or("–".into(), |t| format!("{} s", secs(t)));
            resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, format!("Dauer des Scans: {t}")));
            right(ui, r.max.x - 8.0, r.center().y, &t, strong(14.0), c);
            let tip = d.filter(|_| !busy).map_or("So lange läuft der Scan schon".into(), |d| {
                let t = &d.tree;
                let all = t.dir(t.root).map_or((0, 0), |r| (r.files as u64, r.folders as u64));
                format!("So lange hat der letzte Scan gedauert\n{}\n{}, {} Ordner\n{} nicht lesbar", t.method, files(all.0), num(all.1), num(t.errors))
            });
            resp.on_hover_text(tip);

            gap(ui, &th);
            let sel = d.map_or(vec![], |d| self.picked(&d.tree));
            let id = sel.first().copied().unwrap_or(0);
            let near = !sel.is_empty() && d.is_some_and(|d| !d.tree.is_remote());
            let can = d.is_some_and(|d| sel.iter().any(|&s| removable(&d.tree, s)));
            let any = !sel.is_empty();
            for (icon, ink, hint, on, a) in [
                (Sign::Folder, th.folder, SHOW_SELECTED, near, Act::Explorer(id)),
                (Sign::Copy, th.text, "Pfad der Auswahl kopieren", any, Act::Copy(sel.clone())),
                (Sign::Trash, th.text, "Auswahl in den Papierkorb (Entf)\nMit Umschalt+Entf endgültig löschen", can, Act::Ask(Ask { ids: sel, forever: false, tidy: false })),
            ] {
                if (Button { icon, ink: Some(ink), hint, off: !on, ..Default::default() }).show(ui, &th).clicked() {
                    acts.push(a);
                }
            }

            gap(ui, &th);
            for (m, text, hint) in [
                (Metric::Alloc, "Belegt", "So viel Platz nehmen die Dateien auf der Platte wirklich weg"),
                (Metric::Size, "Dateigröße", "So groß ist der Inhalt der Dateien\nKomprimierte Dateien und solche, die nur in der Cloud liegen, belegen weniger"),
            ] {
                if (Button { text, hint, down: self.metric == m, ..Default::default() }).show(ui, &th).clicked() && !busy && self.metric != m {
                    acts.push(Act::Metric(m));
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                self.help |= Button { text: "?", hint: "Hilfe: Tasten, Maus und Suche (F1)", min: 28.0, ..Default::default() }.show(ui, &th).clicked();
                if (Button { icon: if th.dark { Sign::Sun } else { Sign::Moon }, hint: if th.dark { "Helle Farben" } else { "Dunkle Farben" }, ..Default::default() }).show(ui, &th).clicked() {
                    acts.push(Act::Dark(!th.dark));
                }
                let on = self.updates.on();
                let hint = if on { "Sucht beim Start nach neuen Versionen von wiz\nKlick schaltet das aus" } else { "Sucht nicht nach neuen Versionen von wiz\nKlick schaltet das ein" };
                if (Button { icon: Sign::Download, ink: Some(if on { th.accent } else { th.soft }), hint, down: on, ..Default::default() }).show(ui, &th).clicked() {
                    acts.push(Act::Updates);
                }
            });
        });
    }

    // ---------- Messlatte ----------

    /// Farbe einer Datei, in Listen wie auf der Karte.
    fn color(&self, d: &Data, id: u32) -> Color32 {
        let n = &d.tree.nodes[id as usize];
        if self.aged { AGES[age_of(n.mtime, theme::now()) as usize].1 } else { KINDS[d.kinds.get(n.ext() as usize).copied().unwrap_or(OTHER) as usize].1 }
    }

    /// Das ganze Laufwerk als Lineal: jede Dateiart (oder jedes Alter) ein Abschnitt, darunter die Skala, rechts der freie Platz.
    fn ruler(&mut self, ui: &mut Ui, d: &Data, acts: &mut Vec<Act>) {
        let th = self.th;
        let t = &d.tree;
        let (sums, table): (Vec<u64>, &[(&str, Color32)]) = if self.aged {
            if self.ages.0 != self.version {
                self.ages = (self.version, d.ages());
            }
            (self.ages.1.clone(), &AGES)
        } else {
            (d.sums().to_vec(), &KINDS)
        };
        let part = |k: usize| if self.aged { Focus::Age(k as u8) } else { Focus::Kind(k as u8) };
        let mine: u64 = sums.iter().sum();
        // Freien Platz gibt es nur für ganze Laufwerke und nur zum belegten Platz passend
        let drive = d.drive.as_ref().filter(|_| t.metric == Metric::Alloc && d.path.len() <= 3);
        let total = drive.map_or(mine, |x| x.total.max(mine)).max(1);
        let used = drive.map_or(mine, |x| x.total.saturating_sub(x.free).max(mine));

        let w = ui.available_width();
        let (head, _) = ui.allocate_exact_size(vec2(w, 18.0), Sense::hover());
        let y = head.center().y;
        let name = match drive {
            Some(x) if !x.label.is_empty() && x.label != x.name && cfg!(windows) => format!("{} {}", x.name, x.label),
            Some(x) => format!("Laufwerk {}", x.root.trim_end_matches('\\')),
            None => d.path.clone(),
        };
        let free = drive.map_or(0.0, |dr| {
            let mut s = format!("{} frei von {}", bytes(dr.free), bytes(dr.total));
            let first = self.first.get(&dr.root).copied().unwrap_or(dr.free);
            if dr.free.abs_diff(first) >= 100 << 20 && w > 700.0 {
                s += &format!(", {} {} als beim Start", bytes(dr.free.abs_diff(first)), if dr.free > first { "mehr" } else { "weniger" });
            }
            right(ui, head.max.x, y, &s, font(13.0), th.soft)
        });
        let what = if t.metric == Metric::Alloc { "belegt" } else { "Dateigröße" };
        let x = head.min.x + left(ui, head.min.x, y, &name, strong(13.0), th.text, w - free - 190.0) + 16.0;
        left(ui, x, y, &format!("{} {what}", bytes(used)), font(13.0), th.text, 180.0);

        ui.add_space(4.0);
        let (pane, _) = ui.allocate_exact_size(vec2(w, 26.0), Sense::hover());
        sunk(ui, &th, pane, th.well);
        let bar = pane.shrink(1.0);
        let w = bar.width().max(0.0);
        let px = |b: u64| b as f64 / total as f64 * w as f64;
        let mut at = 0u64;
        for (k, &s) in sums.iter().enumerate() {
            let r = whole(Rect::from_min_max(pos2(bar.min.x + px(at) as f32, bar.min.y), pos2(bar.min.x + px(at + s) as f32, bar.max.y)));
            at += s;
            if r.width() < 1.0 {
                continue;
            }
            let resp = ui.interact(r, ui.scope_id().with(("art", k)), Sense::click());
            let on = matches!(self.focus, Focus::All | Focus::Ext(_)) || self.focus == part(k);
            let c = if on { table[k].1 } else { map::mix(th.well, table[k].1, 0.25) };
            bevel(ui, &Theme { edge: map::mix(c, Color32::BLACK, 0.55), dark: true, ..th }, r, c, false);
            if resp.hovered() {
                ui.painter().rect_stroke(r, 0, Stroke::new(2.0, th.text), StrokeKind::Inside);
            }
            let what = if self.aged { "Letzte Änderung: " } else { "" };
            if resp.on_hover_text(format!("{what}{}\n{}, {}", table[k].0, bytes(s), percent(s, used))).clicked() {
                acts.push(Act::Focus(part(k)));
            }
        }
        // was Windows zusätzlich als belegt meldet: Ordnerlisten, Dateisystem, Schattenkopien
        if used > mine {
            let r = whole(Rect::from_min_max(pos2(bar.min.x + px(mine) as f32, bar.min.y), pos2(bar.min.x + px(used) as f32, bar.max.y)));
            bevel(ui, &th, r, th.line, false);
            ui.interact(r, ui.scope_id().with("rest"), Sense::hover()).on_hover_text(format!("{}\n{}", match (t.missing, t.errors) {
                (0, 0) => "Dateisystem und Reserviertes",
                (0, _) => "Dateisystem, Reserviertes und was sich nicht lesen ließ",
                _ => "Noch nicht gelesen, dazu Dateisystem und Reserviertes",
            }, bytes(used - mine)));
        }

        // Skala
        let (sc, _) = ui.allocate_exact_size(vec2(w, 20.0), Sense::hover());
        let sc = sc.translate(vec2(1.0, 0.0));
        // bis 10 TB in GB beschriftet, damit die Schritte rund bleiben
        let (mut unit, mut name) = (1f64, 0);
        while total as f64 / unit >= 10_000.0 && name < 5 {
            unit *= 1024.0;
            name += 1;
        }
        let each = step(total as f64 / unit, (w as f64 / 96.0).clamp(2.0, 20.0)).max(1.0);
        let line = Stroke::new(1.0, th.mute);
        let (mut i, fifth) = (0u32, each / 5.0);
        while i as f64 * fifth * unit <= total as f64 {
            let x = (sc.min.x + (i as f64 * fifth * unit / total as f64 * w as f64) as f32).round() + 0.5;
            let long = i % 5 == 0;
            ui.painter().vline(x, sc.min.y + 1.0..=sc.min.y + if long { 12.0 } else { 5.0 }, line);
            if long && i > 0 && x < sc.max.x - 60.0 {
                let label = format!("{} {}", num((i as f64 * fifth).round() as u64), ["B", "KB", "MB", "GB", "TB", "PB"][name]);
                left(ui, x + 3.5, sc.min.y + 12.0, &label, font(11.0), th.mute, 90.0);
            }
            i += 1;
        }

        // Legende, gleichzeitig Filter
        ui.add_space(2.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(2.0, 2.0);
            for (aged, text, hint) in [(false, "Art", "Farben nach der Art der Dateien"), (true, "Alter", "Farben danach, wie lange sich eine Datei nicht geändert hat")] {
                if (Button { text, hint, down: self.aged == aged, ..Default::default() }).show(ui, &th).clicked() && self.aged != aged {
                    acts.push(Act::Aged(aged));
                }
            }
            ui.add_space(6.0);
            for (k, &s) in sums.iter().enumerate() {
                if s == 0 {
                    continue;
                }
                let on = self.focus == part(k);
                let a = ui.painter().layout_no_wrap(table[k].0.into(), font(13.0), th.text);
                let b = ui.painter().layout_no_wrap(bytes(s), font(13.0), th.mute);
                let (wa, wb) = (a.size().x, b.size().x);
                let (r, resp) = ui.allocate_exact_size(vec2((wa + wb + 40.0).ceil(), 24.0), Sense::click());
                resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, on, table[k].0));
                let down = on || resp.is_pointer_button_down_on();
                if down || resp.hovered() {
                    bevel(ui, &th, r, th.raised, down);
                }
                let y = r.center().y;
                chip(ui, r.min.x + 13.0, y, table[k].1);
                let (ya, yb) = (y - a.size().y / 2.0, y - b.size().y / 2.0);
                ui.painter().galley(pos2(r.min.x + 25.0, ya).round(), a, th.text);
                ui.painter().galley(pos2(r.min.x + 31.0 + wa, yb).round(), b, th.mute);
                focus_ring(ui, &th, &resp);
                if resp.on_hover_text(if on { "Filter aufheben (Esc)" } else { "Nur diese Dateien zeigen" }).clicked() {
                    acts.push(Act::Focus(part(k)));
                }
            }
        });
    }

    // ---------- Listen ----------

    fn side(&mut self, ui: &mut Ui, d: &Data, acts: &mut Vec<Act>) {
        let th = self.th;
        let (all, _) = ui.allocate_exact_size(ui.available_size(), Sense::hover());
        let all = whole(all);
        let pane = Rect::from_min_max(pos2(all.min.x, all.min.y + STRIP), all.max);
        sunk(ui, &th, pane, th.well);
        let row = Rect::from_min_max(pos2(all.min.x, all.min.y + 3.0), pos2(all.max.x, pane.min.y));
        let (to, x) = tabs(ui, &th, row, self.tab, &[(Tab::Folders, "Ordner"), (Tab::Files, "Dateien"), (Tab::Types, "Endungen"), (Tab::Tidy, "Aufräumen")]);
        if let Some(t) = to {
            self.turn(t);
            self.scroll = t == Tab::Folders;
        }

        let id = egui::Id::unique("suche");
        let place = Rect::from_min_max(pos2((x + 12.0).max(all.max.x - 260.0), all.min.y), pos2(all.max.x, all.min.y + BUTTON));
        let mut c = ui.new_child(egui::UiBuilder::new().id_salt("suchfeld").max_rect(place));
        let r = field(&mut c, &mut self.query, id, "Suchen, z. B. *.mp4 >1 GB", place.width(), 26, 24)
;
        Sign::Search.paint(c.painter(), pos2(r.rect.min.x + 14.0, r.rect.center().y), 13.0, th.mute);
        let mut fresh = r.changed();
        let b = Rect::from_center_size(pos2(r.rect.max.x - 13.0, r.rect.center().y), vec2(22.0, 22.0));
        if self.query.is_empty() {
            let x = c.interact(b, id.with("beispiele"), Sense::click());
            x.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Beispiele für die Suche"));
            Sign::Down.paint(c.painter(), b.center(), 10.0, if x.hovered() { th.text } else { th.mute });
            focus_ring(&c, &th, &x);
            egui::Popup::menu(&x).align(egui::RectAlign::BOTTOM_END).show(|ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for (sign, label, query) in EXAMPLES {
                    if entry(ui, &th, (sign, th.soft), label, query, true) {
                        self.query = query.into();
                        fresh = true;
                    }
                }
            });
            x.on_hover_text("Beispiele");
        }
        if fresh {
            self.hits = None;
            if !self.query.is_empty() {
                self.turn(Tab::Files);
            }
        }
        if !self.query.is_empty() && !fresh {
            let x = c.interact(b, id.with("leeren"), Sense::click());
            x.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Suche leeren"));
            Sign::Close.paint(c.painter(), b.center(), 10.0, if x.hovered() { th.text } else { th.mute });
            if x.on_hover_text("Suche leeren").clicked() {
                self.query.clear();
                self.hits = None;
            }
        }

        let mut list = ui.new_child(egui::UiBuilder::new().id_salt("liste").max_rect(pane.shrink(1.0)).layout(Layout::top_down(Align::Min)));
        list.set_clip_rect(pane.shrink(1.0).intersect(ui.clip_rect()));
        list.spacing_mut().item_spacing.y = 0.0;
        match self.tab {
            Tab::Folders => self.folders(&mut list, d, acts),
            Tab::Files => self.files(&mut list, d, acts),
            Tab::Types => self.types(&mut list, d, acts),
            Tab::Tidy => self.cleaning(&mut list, d, acts),
        }
    }

    /// Spaltenköpfe, rechtsbündig ab dem rechten Rand.
    /// Ein Klick darauf sortiert. Liefert true, wenn sich die Reihenfolge geändert hat.
    fn head(&mut self, ui: &mut Ui, first: &str, cols: &[(&str, f32, By)]) -> bool {
        let th = self.th;
        let sort = self.sort[self.tab as usize];
        let mut to = None;
        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::hover());
        ui.painter().rect_filled(r, 0, th.raised);
        let y = r.center().y;
        let mut x = r.max.x - BAR;
        let mut cell = |ui: &mut Ui, c: Rect, name: &str, by: By| {
            let resp = ui.interact(c, egui::Id::unique("kopf").with(name), Sense::click());
            resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("Nach {name} sortieren")));
            if resp.hovered() {
                ui.painter().rect_filled(c, 0, map::mix(th.raised, th.accent, 0.14));
            }
            focus_ring(ui, &th, &resp);
            if resp.clicked() {
                to = Some(by);
            }
        };
        // Pfeil an der Spalte, nach der sortiert ist: Spitze oben = Kleinstes oder A zuerst
        let arrow = |ui: &Ui, x: f32| {
            let (tip, base) = if sort.up { (-2.5, 2.0) } else { (2.5, -2.0) };
            let points = vec![pos2(x - 4.0, y + base), pos2(x + 4.0, y + base), pos2(x, y + tip)];
            ui.painter().add(egui::Shape::convex_polygon(points, th.accent, Stroke::NONE));
        };
        for (i, &(name, w, by)) in cols.iter().enumerate() {
            // die erste Spalte reicht bis über die Bildlaufleiste
            cell(ui, Rect::from_min_max(pos2(x - w + 1.0, r.min.y), pos2(if i == 0 { r.max.x } else { x }, r.max.y - 1.0)), name, by);
            // „Anteil“ sortiert wie „Größe“, der Pfeil steht nur einmal
            let on = sort.by == by && cols.iter().position(|c| c.2 == by) == Some(i);
            let w0 = right(ui, x - 8.0, y, name, font(12.0), if on { th.text } else { th.soft });
            if on {
                arrow(ui, x - 8.0 - w0 - 8.0);
            }
            x -= w;
            ui.painter().rect_filled(Rect::from_min_max(pos2(x, r.min.y + 3.0), pos2(x + 1.0, r.max.y - 4.0)), 0, th.line);
        }
        cell(ui, Rect::from_min_max(r.min, pos2(x, r.max.y - 1.0)), "Name", By::Name);
        let on = sort.by == By::Name;
        let w0 = left(ui, r.min.x + 8.0, y, first, font(12.0), if on { th.text } else { th.soft }, x - r.min.x - 32.0);
        if on {
            arrow(ui, r.min.x + 8.0 + w0 + 10.0);
        }
        ui.painter().rect_filled(Rect::from_min_max(pos2(r.min.x, r.max.y - 1.0), r.max), 0, th.edge);
        let Some(by) = to else { return false };
        self.sort[self.tab as usize].click(by);
        self.rows = None;
        self.hits = None;
        self.exts = None;
        true
    }

    /// Grund der Zeile, dazu die drei Textfarben, die darauf gelten.
    fn row_back(&self, ui: &Ui, r: Rect, resp: &Response, on: bool) -> [Color32; 3] {
        let th = &self.th;
        if on {
            ui.painter().rect_filled(r, 0, th.select);
            return [th.on_select; 3];
        }
        if resp.hovered() {
            ui.painter().rect_filled(r, 0, th.hover);
        }
        [th.text, th.soft, th.mute]
    }

    fn folders(&mut self, ui: &mut Ui, d: &Data, acts: &mut Vec<Act>) {
        let th = self.th;
        let t = &d.tree;
        let wide = ui.available_width();
        let (date, files) = (wide > 580.0, wide > 450.0);
        let mut cols = vec![("Größe", 72.0, By::Size), ("Anteil", 116.0, By::Size)];
        if files {
            cols.push(("Dateien", 76.0, By::Files));
        }
        if date {
            cols.push(("Geändert", 88.0, By::Date));
        }
        self.head(ui, "Name", &cols);
        if self.rows.is_none() {
            self.rows = Some(self.build_rows(t));
        }
        let fixed: f32 = cols.iter().map(|c| c.1).sum::<f32>();
        let rows = self.rows.as_ref().unwrap();
        let at = if std::mem::take(&mut self.scroll) { self.sel.and_then(|s| rows.iter().position(|r| r.0 == s)) } else { None };
        scrolled(ui, "ordner", ROW, at).show_rows(ui, ROW, rows.len(), |ui, range| {
            for &(id, lvl, more) in &rows[range] {
                let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
                let on = self.is_on(id);
                resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::ListBoxOption, true, on, t.name(id)));
                let [text, soft, mute] = self.row_back(ui, r, &resp, on);
                let y = r.center().y;
                let dir = t.is_dir(id);
                let opened = self.open.contains(&id);
                // sehr tiefe Bäume rücken nicht endlos ein
                const IN: f32 = 16.0;
                let room = (wide - fixed - 150.0).max(0.0);
                let shift = (lvl as f32 * IN).min(room);
                let x = r.min.x + 6.0 + shift;
                let mid = x + 6.0;
                let has = dir && !t.kids(id).is_empty();
                // Verbindungslinien
                let p = ui.painter();
                let bar = |x0: f32, y0: f32, x1: f32, y1: f32| {
                    p.rect_filled(Rect::from_min_max(pos2(x0, y0), pos2(x1, y1)), 0, th.line);
                };
                if lvl as f32 * IN <= room {
                    for l in 1..=lvl {
                        let gx = r.min.x + 12.0 + (l - 1) as f32 * IN;
                        let goes = more.checked_shr(l as u32).unwrap_or(0) & 1 == 1;
                        if goes || l == lvl {
                            bar(gx, r.min.y, gx + 1.0, if goes { r.max.y } else { y + 1.0 });
                        }
                    }
                    if lvl > 0 {
                        bar(mid - IN, y, if has { mid - 4.0 } else { mid + 6.0 }, y + 1.0);
                    }
                    if opened && has && (lvl + 1) as f32 * IN <= room {
                        bar(mid, y, mid + 1.0, r.max.y);
                    }
                }
                let mut on_knob = false;
                if has {
                    Sign::knob(p, pos2(mid, y), &th, opened);
                    on_knob = resp.interact_pointer_pos().is_some_and(|q| q.x < mid + 10.0 && q.x > mid - 10.0);
                }
                if dir {
                    Sign::Folder.paint(p, pos2(x + 24.0, y), 15.0, th.folder);
                } else {
                    chip(ui, x + 24.0, y, self.color(d, id));
                }
                let room = r.max.x - fixed - x - 40.0;
                let name = if id == t.root { shorten(ui, &d.path, font(13.0), room).into() } else { self.title(t, id) };
                let w0 = left(ui, x + 36.0, y, &name, font(13.0), text, room);
                if t.elsewhere(id) {
                    left(ui, x + 46.0 + w0, y, "eigenes Laufwerk, Doppelklick misst es", font(12.0), mute, room - w0 - 10.0);
                } else if t.unread(id) {
                    left(ui, x + 46.0 + w0, y, "noch nicht gelesen", font(12.0), mute, room - w0 - 10.0);
                } else if t.locked(id) {
                    left(ui, x + 46.0 + w0, y, "gesperrt", font(12.0), mute, room - w0 - 10.0);
                }
                let mut cx = r.max.x - 8.0;
                right(ui, cx, y, &weighed(t, id), font(13.0), text);
                cx -= cols[0].1;
                // Anteil am Ordner darüber
                let all = if id == t.root { t.weight(id) } else { t.weight(t.nodes[id as usize].parent) };
                right(ui, cx, y, &percent(t.weight(id), all), font(12.0), soft);
                let share = if all == 0 { 0.0 } else { t.weight(id) as f32 / all as f32 };
                let [c, rim, back] = if on { [th.on_select, th.on_select, th.select] } else { [th.accent, th.mute, th.well] };
                meter(ui, Rect::from_min_size(pos2(cx - 100.0, y - 5.0), vec2(48.0, 11.0)), share, c, rim, back);
                cx -= cols[1].1;
                if files {
                    if let Some(a) = t.dir(id) {
                        right(ui, cx, y, &if t.locked(id) && a.files == 0 { "?".into() } else { num(a.files as u64) }, font(12.0), soft);
                    }
                    cx -= cols[2].1;
                }
                if date {
                    right(ui, cx, y, sys::fmt_time(t.mtime(id)).get(..10).unwrap_or(""), font(12.0), mute);
                }
                if resp.clicked() {
                    acts.push(Act::Pick(id));
                    if on_knob {
                        acts.push(Act::Toggle(id));
                    }
                }
                if resp.double_clicked() && !on_knob {
                    acts.extend(self.enter(t, id));
                }
                self.row_menu(&resp, t, id, acts);
            }
        });
    }

    fn files(&mut self, ui: &mut Ui, d: &Data, acts: &mut Vec<Act>) {
        let th = self.th;
        let t = &d.tree;
        self.limit(ui, t);
        if self.hits.is_none() {
            let h = self.find(d);
            // andere Suche, anderer Filter: Was nicht mehr in der Liste steht, ist nicht mehr mit ausgewählt
            if !self.more.is_empty() {
                let shown: HashSet<u32> = h.ids.iter().copied().collect();
                self.more.retain(|i| shown.contains(i));
            }
            self.hits = Some(h);
        }
        let h = self.hits.as_ref().unwrap();
        let title = format!("Name ({}, {})", files(h.count as u64), bytes(h.sum));
        if self.head(ui, &title, &[("Größe", 72.0, By::Size), ("Geändert", 88.0, By::Date)]) {
            self.hits = Some(self.find(d));
        }
        let h = self.hits.as_ref().unwrap();
        if h.ids.is_empty() {
            let r = ui.available_rect_before_wrap();
            left(ui, r.min.x + 8.0, r.min.y + 18.0, "Nichts gefunden. Suche oder Filter mit Esc aufheben", font(13.0), th.soft, r.width() - 16.0);
            return;
        }
        const TALL: f32 = 38.0;
        let at = if std::mem::take(&mut self.scroll) { self.sel.and_then(|s| h.ids.iter().position(|&i| i == s)) } else { None };
        scrolled(ui, "dateien", TALL, at).show_rows(ui, TALL, h.ids.len(), |ui, range| {
            for &id in &h.ids[range] {
                let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), TALL), Sense::click());
                let on = self.is_on(id);
                resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::ListBoxOption, true, on, t.name(id)));
                let [text, _, mute] = self.row_back(ui, r, &resp, on);
                let (y1, y2) = (r.min.y + 12.0, r.min.y + 27.0);
                if t.is_dir(id) {
                    Sign::Folder.paint(ui.painter(), pos2(r.min.x + 15.0, y1), 15.0, th.folder);
                } else {
                    chip(ui, r.min.x + 15.0, y1, self.color(d, id));
                }
                left(ui, r.min.x + 28.0, y1, &self.title(t, id), font(13.0), text, r.width() - 28.0 - 168.0);
                let place = shorten(ui, &t.label(t.nodes[id as usize].parent), font(11.0), r.width() - 36.0);
                let used = left(ui, r.min.x + 28.0, y2, &place, font(11.0), mute, r.width() - 36.0);
                if let Some(what) = wiz::known::itself(t, id).filter(|_| r.width() - used > 160.0) {
                    left(ui, r.min.x + 42.0 + used, y2, what, font(11.0), text, r.width() - used - 50.0);
                }
                right(ui, r.max.x - 8.0, y1, &bytes(t.weight(id)), font(13.0), text);
                right(ui, r.max.x - 80.0, y1, sys::fmt_time(t.mtime(id)).get(..10).unwrap_or(""), font(12.0), mute);
                if resp.clicked() {
                    acts.push(Act::Pick(id));
                }
                if resp.double_clicked() {
                    acts.extend(self.enter(t, id));
                }
                self.row_menu(&resp, t, id, acts);
            }
        });
    }

    /// Rechte Maustaste in einer Liste: auf einer Auswahl aus mehreren gilt das Menü für alle.
    fn row_menu(&self, resp: &Response, t: &Tree, id: u32, acts: &mut Vec<Act>) {
        if resp.secondary_clicked() && !self.is_on(id) {
            acts.push(Act::Pick(id));
        }
        resp.context_menu(|ui| {
            // erst hier ausrechnen, nicht in jeder Zeile
            let all = if !self.more.is_empty() && self.is_on(id) { self.picked(t) } else { vec![] };
            if all.len() > 1 { menu_all(ui, &self.th, t, &all, acts) } else { menu(ui, &self.th, t, id, acts) }
        });
    }

    fn types(&mut self, ui: &mut Ui, d: &Data, acts: &mut Vec<Act>) {
        let th = self.th;
        let t = &d.tree;
        self.limit(ui, t);
        let base = self.base(t);
        let all = t.weight(base).max(1);
        self.head(ui, "Endung", &[("Größe", 72.0, By::Size), ("Anteil", 116.0, By::Size), ("Dateien", 76.0, By::Files)]);
        let sort = self.sort[Tab::Types as usize];
        let order = self.exts.take().unwrap_or_else(|| {
            let start = Instant::now();
            let mut v: Vec<(u32, u64, u64)> = if base == t.root {
                t.ext_order.iter().map(|&i| (i, &t.exts[i as usize])).map(|(i, e)| (i, if t.metric == Metric::Alloc { e.alloc } else { e.size }, e.files)).collect()
            } else {
                (0..).zip(wiz::search::sums(t, base)).map(|(i, (size, files))| (i, size, files)).filter(|x| x.2 > 0).collect()
            };
            let name = |i: u32| &t.exts[i as usize].name;
            v.sort_by(|a, b| match sort.by {
                By::Name => sort.turn(name(a.0).cmp(name(b.0))),
                By::Files => sort.turn(a.2.cmp(&b.2)).then(b.1.cmp(&a.1)),
                _ => sort.turn(a.1.cmp(&b.1)),
            });
            wiz::prof("Endungen", start.elapsed());
            v
        });
        let at = if std::mem::take(&mut self.scroll) { order.iter().position(|x| self.focus == Focus::Ext(x.0)) } else { None };
        let mut list = None;
        scrolled(ui, "endungen", ROW, at).show_rows(ui, ROW, order.len(), |ui, range| {
            for &(i, v, files) in &order[range] {
                let e = &t.exts[i as usize];
                let on = self.focus == Focus::Ext(i);
                let label = if e.name.is_empty() { "ohne Endung".to_owned() } else { format!(".{}", e.name) };
                let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::click());
                resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::ListBoxOption, true, on, &label));
                let [text, soft, mute] = self.row_back(ui, r, &resp, on);
                let y = r.center().y;
                let k = d.kinds.get(i as usize).copied().unwrap_or(OTHER) as usize;
                chip(ui, r.min.x + 15.0, y, KINDS[k].1);
                let w = left(ui, r.min.x + 28.0, y, &label, font(13.0), text, r.width() - 28.0 - 272.0);
                left(ui, r.min.x + 28.0 + w + 10.0, y, KINDS[k].0, font(12.0), mute, r.width() - 48.0 - w - 264.0);
                right(ui, r.max.x - 8.0, y, &bytes(v), font(13.0), text);
                right(ui, r.max.x - 80.0, y, &percent(v, all), font(12.0), soft);
                let [c, rim, back] = if on { [th.on_select, th.on_select, th.select] } else { [KINDS[k].1, th.mute, th.well] };
                meter(ui, Rect::from_min_size(pos2(r.max.x - 180.0, y - 5.0), vec2(48.0, 11.0)), v as f32 / all as f32, c, rim, back);
                right(ui, r.max.x - 196.0, y, &num(files), font(12.0), soft);
                if resp.double_clicked() {
                    list = Some(i); // der erste Klick davon hat schon gefiltert oder wieder nicht mehr
                } else if resp.clicked() {
                    acts.push(Act::Focus(Focus::Ext(i)));
                }
                resp.on_hover_text("Klick hebt sie auf der Karte hervor, Doppelklick listet die Dateien auf");
            }
        });
        self.exts = Some(order);
        if let Some(i) = list {
            (self.focus, self.hits) = (Focus::Ext(i), None);
            self.turn(Tab::Files);
        }
    }

    // ---------- Karte ----------

    fn chart(&mut self, ui: &mut Ui, d: &Data, acts: &mut Vec<Act>) {
        /// So breit darf ein Name im Weg höchstens sein.
        const STEP: f32 = 260.0;
        let th = self.th;
        let t = &d.tree;
        let (all, _) = ui.allocate_exact_size(ui.available_size(), Sense::hover());
        let all = whole(all);
        // Weg vom Laufwerk bis hierher
        let mut bar = ui.new_child(egui::UiBuilder::new().id_salt("weg").max_rect(Rect::from_min_size(all.min, vec2(all.width(), BUTTON))).layout(Layout::left_to_right(Align::Center)));
        {
            let ui = &mut bar;
            ui.spacing_mut().item_spacing.x = 0.0;
            if (Button { icon: Sign::Up, hint: "Eine Ebene höher (Rücktaste)", off: self.root == t.root, ..Default::default() }).show(ui, &th).clicked() {
                acts.push(Act::Zoom(t.nodes[self.root as usize].parent));
            }
            ui.add_space(4.0);
            let line = ui.available_rect_before_wrap();
            sunk(ui, &th, line, th.well);
            let size = right(ui, line.max.x - 8.0, line.center().y, &bytes(t.weight(self.root)), font(13.0), th.soft);
            let end = line.max.x - 16.0 - size;
            ui.add_space(3.0);
            let mut way = vec![self.root];
            while let Some(&l) = way.last().filter(|&&l| l != t.root && way.len() < 4096) {
                way.push(t.nodes[l as usize].parent);
            }
            way.reverse();
            // Wird es eng, fallen die mittleren Ebenen weg: Anfang und Ende sagen am meisten
            let room = end - ui.cursor().min.x - 24.0;
            let base = shorten(ui, &d.path, font(13.0), if way.len() == 1 { room } else { room / 2.0 });
            let name = |id: u32| if id == t.root { base.as_str().into() } else { self.title(t, id) };
            let wide = |ui: &Ui, id: u32| fit(ui, &name(id), font(13.0), th.soft, STEP).size().x.ceil() + 22.0;
            let mut free = room - wide(ui, t.root);
            let mut cut = way.len();
            while cut > 1 {
                free -= wide(ui, way[cut - 1]);
                if free < 0.0 && cut < way.len() {
                    break;
                }
                cut -= 1;
            }
            for (i, &id) in way.iter().enumerate() {
                if i > 0 && i < cut {
                    if i == 1 {
                        let (r, _) = ui.allocate_exact_size(vec2(16.0, 20.0), Sense::hover());
                        left(ui, r.min.x + 3.0, r.center().y, "…", font(13.0), th.mute, 16.0);
                    }
                    continue;
                }
                let x = ui.cursor().min.x;
                if x + 40.0 > end {
                    break;
                }
                if i > 0 {
                    let (r, _) = ui.allocate_exact_size(vec2(12.0, 20.0), Sense::hover());
                    Sign::Right.paint(ui.painter(), r.center(), 8.0, th.mute);
                }
                let last = i + 1 == way.len();
                let name = name(id);
                let g = fit(ui, &name, font(13.0), if last { th.text } else { th.soft }, (end - x - 24.0).min(if i == 0 { room } else { STEP }));
                let (r, resp) = ui.allocate_exact_size(vec2(g.size().x.ceil() + 10.0, 20.0), if last { Sense::hover() } else { Sense::click() });
                resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Link, !last, &*name));
                if resp.hovered() && !last {
                    bevel(ui, &th, r, th.raised, resp.is_pointer_button_down_on());
                }
                let at = (r.center() - g.size() / 2.0).round();
                ui.painter().galley(at, g, th.text);
                focus_ring(ui, &th, &resp);
                if resp.clicked() {
                    acts.push(Act::Zoom(id));
                }
            }
        }

        let pane = Rect::from_min_max(pos2(all.min.x, all.min.y + STRIP), all.max);
        sunk(ui, &th, pane, th.back);
        let avail = pane.shrink(1.0);
        // eine alte Grafikkarte kann nur kleinere Bilder, dann eben etwas gröber
        let most = ui.input(|i| i.max_texture_side) as f32;
        // ist gar kein Platz mehr da, sind beide Seiten negativ und ergäben zusammen ein riesiges Bild
        let room = avail.size().max(vec2(0.0, 0.0));
        let scale = ui.ctx().pixels_per_point().min(most / room.max_elem());
        // genau auf Bildschirmpixel legen, sonst verschwimmt alles
        let px = [room.x, room.y].map(|n| (n * scale).floor().max(1.0) as usize);
        let min = pos2((avail.min.x * scale).round() / scale, (avail.min.y * scale).round() / scale);
        let area = Rect::from_min_size(min, vec2(px[0] as f32, px[1] as f32) / scale);
        let resp = ui.interact(area, ui.scope_id().with("karte"), Sense::click());
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Image, true, "Karte der Dateien"));
        if t.weight(self.root) == 0 {
            ui.painter().text(area.center(), Align2::CENTER_CENTER, "Hier liegt nichts", font(13.0), th.soft);
            self.anim = None; // hält sonst das alte Bild fest
            return;
        }
        let key = map::Key { root: self.root, px, focus: self.focus, aged: self.aged, query: self.query.clone(), dark: th.dark, version: self.version };
        if self.map.as_ref().is_none_or(|m| m.key != key) {
            let before = self.map.as_ref().map(|m| m.key.root);
            let fresh = self.map.as_ref().is_none_or(|m| (m.key.root, m.key.version) != (key.root, key.version));
            let mut old = self.map.take().map(|m| m.sheet);
            if self.anim.as_ref().zip(old.as_ref()).is_some_and(|(a, o)| a.old.same(o)) {
                std::mem::swap(&mut old, &mut self.spare);
            }
            let m = map::build(ui.ctx(), t, &d.kinds, th, key, scale, fresh, old);
            if let Some(a) = self.anim.as_mut().filter(|a| !a.into && a.area == Rect::NOTHING) {
                let full = vec2(px[0] as f32, px[1] as f32);
                match before.and_then(|b| m.area(b)) {
                    Some(r) => a.area = Rect::from_min_max((r.min.to_vec2() / full).to_pos2(), (r.max.to_vec2() / full).to_pos2()),
                    None => self.anim = None,
                }
            }
            self.map = Some(m);
        }
        let m = self.map.as_ref().unwrap();
        let p = ui.painter().with_clip_rect(area);

        // Rasten am Mausrad, ein Touchpad schickt Bruchteile. Während die Karte gleitet, wird höchstens
        // eine vorgemerkt, sonst führe ein frei drehendes Rad durch alles hindurch.
        let notches = |e: &egui::Event| match e {
            egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta, .. } => delta.y / 40.0,
            egui::Event::MouseWheel { delta, .. } => delta.y,
            _ => 0.0,
        };
        let roll: f32 = ui.input(|i| i.events.iter().map(notches).sum());
        self.wheel = match () {
            _ if !resp.hovered() => 0.0,
            _ if roll * self.wheel < 0.0 => roll,
            _ => self.wheel + roll,
        }
        .clamp(-2.0, 2.0);

        // Hineinfahren: der Ordner wächst auf seinen Platz. Hinaus: umgekehrt.
        if let Some(a) = &self.anim {
            let k = a.since.elapsed().as_secs_f32() / ZOOM;
            if k < 1.0 {
                let e = 1.0 - (1.0 - k).powi(3);
                let small = Rect::from_min_max(area.min + a.area.min.to_vec2() * area.size(), area.min + a.area.max.to_vec2() * area.size());
                let (back, front, from, to) = if a.into { (&a.old, &m.sheet, small, area) } else { (&m.sheet, &a.old, area, small) };
                let now = Rect::from_min_max(from.min.lerp(to.min, e), from.max.lerp(to.max, e));
                back.show(&p, area, Color32::WHITE);
                front.show(&p, now, if a.into { Color32::WHITE } else { Color32::WHITE.gamma_multiply(1.0 - e * 0.8) });
                ui.ctx().request_repaint();
                return;
            }
            self.anim = None;
        }
        let m = self.map.as_ref().unwrap();
        m.sheet.show(&p, area, Color32::WHITE);
        let pts = |r: Rect| Rect::from_min_max(area.min + r.min.to_vec2() / scale, area.min + r.max.to_vec2() / scale);
        let mut bright = Vec::new();
        if self.tab == Tab::Tidy && !self.tidy.shine.is_empty() {
            let shine: HashSet<u32> = self.tidy.shine.iter().copied().collect();
            bright = m.areas(|i| shine.contains(&i));
            if !bright.is_empty() {
                p.rect_filled(area, 0, th.back.gamma_multiply(0.8));
                m.sheet.show_parts(&p, bright.iter().map(|r| r.round()).map(|r| (r, pts(r))));
            }
        }
        for l in &m.labels {
            let r = pts(l.area);
            let x = r.min.x + 6.0;
            if l.dir {
                let y = r.center().y + 0.5;
                let size = if r.width() > 150.0 { right(ui, r.max.x - 6.0, y, &l.size, font(12.0), th.soft) + 8.0 } else { 0.0 };
                left(ui, x, y, &l.name, font(12.0), l.ink, r.width() - 12.0 - size);
            } else {
                // die Schrift passt zur Farbe der Kachel, nicht zum Grau darüber
                let gray = !bright.is_empty() && !bright.iter().any(|b| b.contains(l.area.center()));
                let ink = if gray { th.soft } else { l.ink };
                left(ui, x, r.min.y + 11.0, &l.name, font(12.0), ink, r.width() - 10.0);
                if r.height() > 38.0 {
                    left(ui, x, r.min.y + 26.0, &l.size, font(12.0), ink.gamma_multiply(0.8), r.width() - 10.0);
                }
            }
        }

        for r in m.areas(|i| i != self.root && self.is_on(i)) {
            let r = pts(r);
            p.rect_stroke(r.expand(1.0), 0, Stroke::new(1.0, Color32::BLACK), StrokeKind::Outside);
            p.rect_stroke(r, 0, Stroke::new(2.0, Color32::WHITE), StrokeKind::Inside);
        }
        // beim offenen Menü gilt weiter das, worauf geklickt wurde
        if !resp.context_menu_opened() {
            self.hover = resp.hover_pos().and_then(|q| m.at(((q - area.min) * scale).to_pos2()));
        }
        let Some(h) = self.hover.filter(|&h| t.exists(h)) else { return };
        if let Some(r) = m.area(h).filter(|_| h != self.root) {
            p.rect_stroke(pts(r), 0, Stroke::new(1.0, Color32::WHITE), StrokeKind::Inside);
        }
        // Was keinen Platz für seinen Namen hat, sagt ihn, sobald die Maus stehen bleibt
        let name = self.title(t, h);
        let named = |r: Rect| m.labels.iter().any(|l| l.name == name && r.contains_rect(l.area) && !fit(ui, &name, font(12.0), th.text, pts(l.area).width() - 10.0).elided);
        if h != self.root && !m.area(h).is_some_and(named) {
            resp.clone().on_hover_ui_at_pointer(|ui| {
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                ui.label(egui::RichText::new(shorten(ui, &name, strong(13.0), 480.0)).font(strong(13.0)));
                ui.label(format!("{}, geändert {}", bytes(t.weight(h)), sys::fmt_time(t.mtime(h)).get(..10).unwrap_or("nie")));
            });
        }
        // Mausrad: hinein in den Ordner unter dem Zeiger, hinaus eine Ebene
        if self.wheel.abs() > 0.99 {
            let before = acts.len();
            if self.wheel > 0.0 {
                let mut i = h;
                while i != self.root && t.nodes[i as usize].parent != self.root {
                    i = t.nodes[i as usize].parent;
                }
                if t.is_dir(i) {
                    acts.push(Act::Zoom(i));
                }
            } else if self.root != t.root {
                acts.push(Act::Zoom(t.nodes[self.root as usize].parent));
            }
            self.wheel = if acts.len() > before { self.wheel - self.wheel.signum() } else { 0.0 };
        }
        if resp.double_clicked() {
            acts.push(Act::Zoom(if t.is_dir(h) { h } else { t.nodes[h as usize].parent }));
        } else if resp.clicked() {
            acts.push(Act::Reveal(h));
        }
        self.row_menu(&resp, t, h, acts);
    }

    // ---------- Fußzeile ----------

    fn foot(&mut self, ui: &mut Ui, d: Option<&Data>, acts: &mut Vec<Act>) {
        let th = self.th;
        // auf einem ausgelasteten Rechner sehen die Tests sonst zu spät nach
        let brief = if cfg!(test) { 60 } else { 4 };
        if self.note.as_ref().is_some_and(|n| n.2.elapsed().as_secs() >= if n.1 || n.3 { brief.max(12) } else { brief }) {
            self.note = None;
        }
        let r = ui.available_rect_before_wrap();
        let cell = |ui: &Ui, x0: f32, x1: f32| {
            let c = Rect::from_min_max(pos2(x0.round(), r.min.y), pos2(x1.round(), r.max.y));
            ui.painter().rect_stroke(c, 0, Stroke::new(1.0, th.line), StrokeKind::Inside);
            (c.min.x + 7.0, c.center().y, c.width() - 14.0)
        };
        let mut end = r.max.x;
        let mut work = self.pack.state().map(|(s, part)| (s, Some(part)));
        if let Some(b) = &self.bin {
            let (w, done) = (&b.wish, b.job.done.load(Relaxed));
            let is = if w.ids.len() > 1 { "werden" } else { "wird" };
            // Kleines ist schneller verglichen, als man es lesen kann
            let (read, all) = (b.job.look.done.load(Relaxed), b.job.look.total.load(Relaxed));
            let slow = all >= 200 << 20;
            let s = match (w.forever, w.dir) {
                (false, _) if w.several() => format!("{} {is} in den Papierkorb gelegt: {} von {}", w.name, num(done), files(w.files)),
                (false, _) => format!("{} {is} in den Papierkorb gelegt", w.name),
                (true, false) => format!("{} {is} gelöscht", w.name),
                (true, true) => format!("{} {is} gelöscht: {} von {}", w.name, num(done), files(w.files)),
            };
            work = Some(if slow {
                (format!("{} {is} vorher noch einmal verglichen: {} von {}", w.name, bytes(read), bytes(all)), Some(read as f32 / all as f32))
            } else {
                (s, (w.forever && w.dir || w.several()).then_some(done as f32 / w.files.max(1) as f32))
            });
        }
        if let Some((s, part)) = work {
            if let Some(part) = part {
                let place = Rect::from_min_max(pos2(end - 90.0, r.min.y), r.max);
                let mut c = ui.new_child(egui::UiBuilder::new().id_salt("anhalten").max_rect(place));
                if (Button { text: "Anhalten", min: 90.0, ..Default::default() }).show(&mut c, &th).clicked() {
                    acts.push(Act::Halt);
                }
                end = place.min.x - 4.0;
                progress(ui, &th, Rect::from_min_max(pos2(end - 206.0, r.min.y + 4.0), pos2(end, r.max.y - 4.0)), Some(part));
                end -= 210.0;
            }
            let (x, y, w) = cell(ui, r.min.x, end);
            left(ui, x, y, &s, font(13.0), th.text, w);
            ui.ctx().request_repaint_after(Duration::from_millis(100));
            return;
        }
        if self.note.as_ref().is_some_and(|n| n.3) {
            let place = Rect::from_min_max(pos2(end - 110.0, r.min.y), r.max);
            let mut c = ui.new_child(egui::UiBuilder::new().id_salt("rueckgaengig").max_rect(place));
            if (Button { text: "Rückgängig", hint: "Wieder an den alten Ort legen (Strg+Z)", min: 110.0, ..Default::default() }).show(&mut c, &th).clicked() {
                acts.push(Act::Undo);
            }
            end = place.min.x - 4.0;
        }
        let t = d.map(|d| &d.tree);
        // rechts, was sich seit dem vorigen Scan getan hat
        let now = t.filter(|_| self.run.is_none()).map(|t| t.alloc(t.root));
        if let Some((a, b)) = now.zip(self.before).filter(|(a, b)| a.abs_diff(*b) >= 1 << 20) {
            let g = fit(ui, &format!("{} {}", bytes(a.abs_diff(b)), if a > b { "mehr als vorher" } else { "weniger als vorher" }), font(13.0), th.soft, 260.0);
            let x0 = end - g.size().x - 14.0;
            let (x, y, _) = cell(ui, x0, end);
            let at = pos2(x, y - g.size().y / 2.0).round();
            ui.painter().galley(at, g, th.soft);
            end = x0.round() - 2.0;
        }
        if let Some((text, bad, ..)) = &self.note {
            let (x, y, w) = cell(ui, r.min.x, end);
            left(ui, x, y, text, font(13.0), if *bad { th.danger } else { th.text }, w);
            ui.ctx().request_repaint_after(Duration::from_millis(500));
            return;
        }
        let ids = t.filter(|_| self.hover.is_none() && !self.more.is_empty()).map_or(vec![], |t| self.picked(t));
        if let Some(t) = t.filter(|_| ids.len() > 1) {
            let count: u64 = ids.iter().map(|&i| t.dir(i).map_or(1, |x| x.files as u64)).sum();
            let (x, y, w) = cell(ui, r.min.x, end);
            left(ui, x, y, &format!("{} Einträge ausgewählt, zusammen {} in {}", num(ids.len() as u64), bytes(ids.iter().map(|&i| t.weight(i)).sum()), files(count)), font(13.0), th.text, w);
            return;
        }
        let Some((t, id)) = t.and_then(|t| Some((t, self.hover.or(self.sel).filter(|&i| t.exists(i))?))) else {
            let (x, y, w) = cell(ui, r.min.x, end);
            left(ui, x, y, if d.is_some() { self.tip() } else if self.run.is_some() { "Scan läuft" } else { "Bereit" }, font(13.0), th.soft, w);
            return;
        };
        let (a, b) = (t.alloc(id), t.size(id));
        let mut size = weighed(t, id);
        // nur erwähnen, wenn es sich wirklich unterscheidet (komprimiert, nur in der Cloud, …)
        if a.abs_diff(b) > b / 20 + (1 << 20) {
            size = format!("{} belegt, {} groß", bytes(a), bytes(b));
        }
        let count = t.dir(id).map_or(String::new(), |x| files(x.files as u64));
        let when = if t.mtime(id) > 0 { format!("geändert {}", sys::fmt_time(t.mtime(id))) } else { String::new() };
        for (s, min) in [(when, 178.0), (count, 124.0), (size, 84.0)] {
            let g = fit(ui, &s, font(13.0), th.soft, 260.0);
            let x0 = end - (g.size().x + 14.0).max(min);
            let (x, y, _) = cell(ui, x0, end);
            let at = pos2(x, y - g.size().y / 2.0).round();
            ui.painter().galley(at, g, th.soft);
            end = x0.round() - 2.0;
        }
        let bin = self.origin(t, id).map(|o| format!("Im Papierkorb: {}", o.0));
        // was es ist, wenn es nach nichts aussieht; ein langer Pfad behält die Hälfte
        let mut about = || self.tidy.group(t, id).map(|g| format!("Aufräumen: {g}")).or_else(|| wiz::known::about(t, id));
        let about = if bin.is_none() { about() } else { None };
        let label = bin.unwrap_or_else(|| t.label(id));
        if let Some(s) = about {
            let all = end - r.min.x;
            let need = ui.painter().layout_no_wrap(label.clone(), font(13.0), th.text).size().x + 18.0;
            let g = fit(ui, &s, font(13.0), th.text, (all - need).max(all / 2.0) - 14.0);
            let x0 = end - g.size().x - 14.0;
            let (x, y, _) = cell(ui, x0, end);
            let at = pos2(x, y - g.size().y / 2.0).round();
            ui.painter().galley(at, g, th.text);
            end = x0.round() - 2.0;
        }
        let (x, y, w) = cell(ui, r.min.x, end);
        left(ui, x, y, &shorten(ui, &label, font(13.0), w), font(13.0), th.text, w);
    }

    /// Solange es noch nichts zu sehen gibt: die Uhr läuft.
    fn waiting(&self, ui: &mut Ui, acts: &mut Vec<Act>) {
        let th = self.th;
        let all = ui.available_rect_before_wrap();
        // Ordner für Ordner dauert es: schon zeigen, wo der Platz steckt
        let tops = self.run.as_ref().and_then(|r| r.prog.tops.get());
        const LINE: f32 = 22.0;
        let rows = tops.map_or(0, |t| t.len().min(8).min(((all.height() - 240.0) / LINE).max(0.0) as usize));
        let list = if rows > 0 { rows as f32 * LINE + 44.0 } else { 0.0 };
        let (says, ink) = match (self.halted, self.failed.is_empty()) {
            (true, _) => ("Es wurde nichts verändert.", th.text),
            (_, true) => ("Das Ziel ließ sich nicht lesen.", th.text),
            _ => (self.failed.as_str(), th.danger),
        };
        let says = ui.painter().layout(says.into(), font(13.0), ink, 488.0);
        let more = if self.run.is_some() { list } else { says.size().y - 16.0 };
        let r = whole(Rect::from_center_size(all.center() - vec2(0.0, if rows > 0 { 0.0 } else { 40.0 }), vec2(520.0, 160.0 + more)));
        bevel(ui, &th, r, th.panel, false);
        let bar = Rect::from_min_size(r.min + vec2(1.0, 1.0), vec2(r.width() - 2.0, 26.0));
        let (x, w) = (r.min.x + 16.0, r.width() - 32.0);
        if let Some(run) = &self.run {
            title_bar(ui, &th, bar, &format!("{} wird gescannt", run.path));
            left(ui, x, r.min.y + 58.0, &format!("{} s", secs(run.since.elapsed().as_secs_f64())), strong(32.0), th.text, w);
            let done = run.prog.done.load(Relaxed);
            progress(ui, &th, Rect::from_min_size(pos2(x, r.min.y + 88.0), vec2(w, 22.0)), run.prog.share());
            // ein Server meldet sich erst, wenn er fertig ist
            let what = if cfg!(windows) && done == 0 && !run.path.contains('\\') { "Wenn Shellport nachfragt, bitte dort freigeben".into() } else { format!("{} Einträge gelesen", num(done)) };
            left(ui, x, r.min.y + 132.0, &what, font(13.0), th.soft, w - if tops.is_some() { 276.0 } else { 110.0 });
            let foot = Rect::from_min_size(pos2(x, r.min.y + 119.0), vec2(w, BUTTON));
            let mut c = ui.new_child(egui::UiBuilder::new().id_salt("stoppen").max_rect(foot).layout(Layout::right_to_left(Align::Center)));
            if (Button { icon: Sign::Stop, ink: Some(th.danger), text: "Stoppen", min: 100.0, ..Default::default() }).show(&mut c, &th).clicked() {
                acts.push(Act::Stop);
            }
            let Some(tops) = tops else { return };
            let off = done == 0 || run.prog.enough.load(Relaxed);
            if (Button { text: "Bisheriges zeigen", hint: "Nicht weiterlesen und zeigen, was schon da ist", off, ..Default::default() }).show(&mut c, &th).clicked() {
                acts.push(Act::Enough);
            }
            if rows == 0 {
                return;
            }
            let y = r.min.y + 160.0;
            ui.painter().rect_filled(Rect::from_min_size(pos2(x, y), vec2(w, 1.0)), 0, th.line);
            left(ui, x, y + 16.0, "Bisher am größten", font(12.0), th.soft, w);
            let mut now: Vec<(u64, &str)> = tops.iter().map(|t| (t.1.load(Relaxed), t.0.as_str())).filter(|t| t.0 > 0).collect();
            now.sort_by(|a, b| b.cmp(a));
            let room = run.prog.room.load(Relaxed).max(1);
            for (i, (size, name)) in now.into_iter().take(rows).enumerate() {
                let y = y + 38.0 + i as f32 * LINE;
                Sign::Folder.paint(ui.painter(), pos2(x + 8.0, y), 15.0, th.folder);
                left(ui, x + 22.0, y, name, font(13.0), th.text, w - 250.0);
                meter(ui, Rect::from_min_size(pos2(x + w - 212.0, y - 6.0), vec2(120.0, 12.0)), size as f32 / room as f32, th.accent, th.mute, th.well);
                right(ui, x + w, y, &bytes(size), font(13.0), th.text);
            }
        } else {
            title_bar(ui, &th, bar, if self.halted { "Scan gestoppt" } else { "Nichts gescannt" });
            let y = r.min.y + 48.0 + says.size().y;
            ui.painter().galley(pos2(x, r.min.y + 48.0), says, ink);
            left(ui, x, y + 14.0, if cfg!(windows) { "Oben ein Laufwerk wählen oder einen Ordner oder Server eingeben." } else { "Oben ein Laufwerk wählen oder einen Ordner eingeben." }, font(13.0), th.soft, w);
            let mut c = ui.new_child(egui::UiBuilder::new().id_salt("nochmal").max_rect(Rect::from_min_size(pos2(x, r.max.y - 42.0), vec2(w, BUTTON))));
            if (Button { icon: Sign::Rescan, ink: Some(th.accent), text: if self.halted { "Von vorn scannen" } else { "Erneut versuchen" }, ..Default::default() }).show(&mut c, &th).clicked() {
                acts.push(Act::Scan(self.input.clone()));
            }
        }
    }

    /// Rückfrage vor dem Löschen.
    /// Geht das in den Papierkorb, und was sollte man vorher wissen?
    fn bin_says(&self, t: &Tree, ids: &[u32]) -> (bool, Option<String>) {
        let one = |&i: &u32| t.alloc(i).max(t.size(i));
        let size: u64 = ids.iter().map(one).sum();
        match self.room.get().copied().flatten() {
            Some((0, _)) => (false, Some("An diesem Ort gibt es keinen Papierkorb, es geht nur endgültig.".into())),
            Some((most, _)) if ids.iter().all(|i| one(i) >= most) => (false, Some(format!("Der Papierkorb fasst hier höchstens {}, es geht nur endgültig.", bytes(most)))),
            Some((most, _)) if size >= most => (true, Some(format!("Zusammen ist das mehr, als der Papierkorb fasst (höchstens {}). Ein Teil davon wäre endgültig weg.", bytes(most)))),
            Some((most, used)) if used + size > most => (true, Some(format!("Im Papierkorb liegen schon {}, er fasst höchstens {}. Windows wirft dafür das Älteste darin endgültig weg.", bytes(used), bytes(most)))),
            _ => (true, None),
        }
    }

    /// Bei vollem Papierkorb braucht Windows einen Moment für die Antwort. Vorher soll niemand etwas hineinlegen, vor
    /// dem wiz gleich warnen wird. Kommt nach drei Sekunden nichts, geht es auch ohne.
    fn bin_unknown(&self, ctx: &egui::Context) -> bool {
        let wait = self.asking.filter(|_| self.room.get().is_none()).and_then(|t| Duration::from_secs(3).checked_sub(t.elapsed()));
        wait.inspect(|&w| ctx.request_repaint_after(w)).is_some()
    }

    fn confirm(&mut self, ctx: &egui::Context, d: &Data, acts: &mut Vec<Act>) {
        let t = &d.tree;
        let Some(ask) = self.ask.clone().filter(|a| a.ids.iter().any(|&i| t.exists(i))) else { return };
        let th = self.th;
        if ask.many() {
            return self.confirm_all(ctx, t, ask, acts);
        }
        let (id, forever, wait) = (ask.ids[0], ask.forever, self.bin_unknown(ctx));
        let (fits, warn) = if forever { (false, None) } else { self.bin_says(t, &[id]) };
        let what = if t.is_dir(id) { "Ordner" } else { "Datei" };
        let title = match (forever, fits) {
            (true, _) => format!("{what} endgültig löschen"),
            (_, true) => format!("{what} in den Papierkorb legen"),
            _ => format!("{what} löschen"),
        };
        let body = |ui: &mut Ui| {
            // erst der Name, dann der Ordner: In einem langen Pfad ginge er unter
            let path = self.origin(t, id).map_or_else(|| t.label(id), |o| o.0);
            let (dir, name) = path.rfind(['/', '\\']).filter(|&at| at + 1 < path.len()).map_or(("", path.as_str()), |at| path.split_at(at + 1));
            ui.add(egui::Label::new(egui::RichText::new(name).font(strong(13.0))).wrap_mode(egui::TextWrapMode::Wrap));
            if !dir.is_empty() {
                ui.add(egui::Label::new(egui::RichText::new(dir).color(th.text)).wrap_mode(egui::TextWrapMode::Wrap));
            }
            let owner = || wiz::known::owner(t, id).filter(|_| !ask.tidy).map(|s| (s, th.danger));
            let known = || wiz::known::about(t, id).map(|s| if s.contains("löschen") { (s, th.danger) } else { (s, th.text) });
            if let Some((what, c)) = known().or_else(owner) {
                ui.label(egui::RichText::new(what + ".").color(c));
            }
            let mut s = bytes(t.alloc(id));
            if let Some(x) = t.dir(id) {
                s += &format!(" in {}", files(x.files as u64));
            }
            s += match (forever, fits) {
                (true, _) => ". Das lässt sich nicht rückgängig machen.",
                (_, true) => ". Platz wird erst frei, wenn der Papierkorb geleert ist.",
                _ => ".",
            };
            ui.label(egui::RichText::new(s + &self.spared).color(th.soft));
            if let Some(warn) = &warn {
                ui.label(egui::RichText::new(warn).color(th.danger));
            }
            if t.partly(id) || t.locked(id) {
                ui.label(egui::RichText::new(if t.locked(id) { SHUT } else { MORE }).color(th.danger));
            }
        };
        let close = dialog(ctx, &th, &title, body, |ui, _| {
            if forever {
                if (Button { text: "Endgültig löschen", fill: Some(FINAL), ..Default::default() }).show(ui, &th).clicked() {
                    acts.push(Act::Delete(ask.clone()));
                }
                return;
            }
            if fits && (Button { icon: Sign::Trash, text: "In den Papierkorb", off: wait, ..Default::default() }).show(ui, &th).clicked() {
                acts.push(Act::Delete(ask.clone()));
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                if (Button { text: "Endgültig löschen …", ..Default::default() }).show(ui, &th).clicked() {
                    acts.push(Ask::one(id, true));
                }
            });
        });
        if close {
            self.ask = None;
        }
    }

    /// Dasselbe für mehrere Einträge auf einmal.
    fn confirm_all(&mut self, ctx: &egui::Context, t: &Tree, ask: Ask, acts: &mut Vec<Act>) {
        let th = self.th;
        let ids: Vec<u32> = ask.ids.iter().copied().filter(|&i| t.exists(i)).collect();
        // Geleerte Zwischenspeicher im Papierkorb brächten keinen Platz
        let bin = !ids.iter().any(|&i| ask.tidy && self.tidy.inside(i) || clean::note(t, i).is_some());
        let (fits, warn) = if bin { self.bin_says(t, &ids) } else { (false, None) };
        let wait = self.bin_unknown(ctx);
        let twins = ask.tidy && self.tidy.any_twin(&ids);
        let title = if ids.len() == 1 { "1 Eintrag löschen".to_owned() } else { format!("{} Einträge löschen", num(ids.len() as u64)) };
        let body = |ui: &mut Ui| {
            const LINES: usize = 8;
            let w = ui.available_width();
            for &i in ids.iter().take(if ids.len() > LINES { LINES - 1 } else { LINES }) {
                let (r, _) = ui.allocate_exact_size(vec2(w, 18.0), Sense::hover());
                let size = right(ui, r.max.x, r.center().y, &bytes(t.alloc(i)), font(13.0), th.soft);
                left(ui, r.min.x, r.center().y, &self.origin(t, i).map_or_else(|| t.label(i), |o| o.0), font(13.0), th.text, w - size - 12.0);
            }
            if ids.len() > LINES {
                ui.label(egui::RichText::new(format!("und {} weitere", num((ids.len() - LINES + 1) as u64))).color(th.soft));
            }
            let mut s = if ids.len() > 1 { format!("Zusammen {}. ", bytes(ids.iter().map(|&i| t.alloc(i)).sum())) } else { String::new() };
            s += "Endgültig Gelöschtes lässt sich nicht zurückholen.";
            if twins {
                s += " Von jeder doppelten Datei bleibt eine.";
            }
            s += " Was gerade benutzt wird, bleibt liegen.";
            if ids.iter().all(|&i| ask.tidy && self.tidy.inside(i)) {
                s += if ids.len() == 1 { " Der Ordner selbst bleibt, er wird nur geleert." } else { " Die Ordner selbst bleiben, sie werden nur geleert." };
            }
            ui.label(egui::RichText::new(s + &self.spared).color(th.soft));
            if !self.wary.is_empty() {
                ui.label(egui::RichText::new(format!("{}.", self.wary)).color(th.danger));
            }
            if let Some(warn) = &warn {
                ui.label(egui::RichText::new(warn).color(th.danger));
            }
            if ids.iter().any(|&i| t.partly(i)) {
                ui.label(egui::RichText::new(MORE).color(th.danger));
            }
        };
        let close = dialog(ctx, &th, &title, body, |ui, _| {
            if (Button { text: "Endgültig löschen", fill: Some(FINAL), ..Default::default() }).show(ui, &th).clicked() {
                acts.push(Act::Delete(Ask { forever: true, ..ask.clone() }));
            }
            if fits && (Button { icon: Sign::Trash, text: "In den Papierkorb", off: wait, ..Default::default() }).show(ui, &th).clicked() {
                acts.push(Act::Delete(Ask { forever: false, ..ask.clone() }));
            }
        });
        if close {
            self.ask = None;
        }
    }

    /// Etwas ließ sich nicht löschen: sagen warum, und was jetzt geht.
    fn explain(&mut self, ctx: &egui::Context, acts: &mut Vec<Act>) {
        let Some(s) = &self.stuck else { return };
        let th = self.th;
        // Dorthin geht es nur ganz weg, und das soll niemand aus Versehen tun
        let only = (s.trouble.no_bin() && s.wish.version == self.version).then(|| s.wish.ids[0]);
        let names = who(&s.trouble.users);
        let can = !names.is_empty() && s.trouble.users.iter().all(|u| u.closable);
        let body = |ui: &mut Ui| {
            ui.add(egui::Label::new(egui::RichText::new(&s.trouble.path).font(strong(13.0))).wrap_mode(egui::TextWrapMode::Wrap));
            let mut text = if s.trouble.no_bin() {
                format!("Das {}. Es liegt noch an seinem Platz.", s.trouble.why)
            } else if names.is_empty() {
                format!("Grund: {}.", s.trouble.why)
            } else {
                format!("Geöffnet in: {names}.")
            };
            if s.trouble.left > 1 {
                text += &format!(" Insgesamt blieben {} Einträge übrig.", num(s.trouble.left));
            }
            if can {
                text += " Beim Beenden kann dort nicht Gespeichertes verloren gehen.";
            }
            ui.label(egui::RichText::new(text).color(th.soft));
        };
        let close = dialog(ctx, &th, if s.trouble.no_bin() { "Nichts gelöscht" } else if names.is_empty() { "Nicht alles ließ sich löschen" } else { "Datei ist noch geöffnet" }, body, |ui, _| {
            if let Some(id) = only {
                if (Button { text: "Endgültig löschen …", ..Default::default() }).show(ui, &th).clicked() {
                    acts.push(Ask::one(id, true));
                }
            } else if (Button { text: "Nochmal versuchen", ..Default::default() }).show(ui, &th).clicked() {
                acts.push(Act::Again(false));
            }
            if can && (Button { text: "Beenden und löschen", fill: Some(FINAL), ..Default::default() }).show(ui, &th).clicked() {
                acts.push(Act::Again(true));
            }
        });
        if close {
            self.stuck = None;
        }
    }

    /// Beim ersten Server: so kommt das Plugin nach Shellport.
    fn set_up(&mut self, ctx: &egui::Context, acts: &mut Vec<Act>) {
        let Some(dir) = &self.plugin else { return };
        let th = self.th;
        let mut again = false;
        let body = |ui: &mut Ui| {
            ui.label(egui::RichText::new("Server misst wiz über Shellport. Dort fehlt noch das Plugin, das geht einmalig so:").color(th.soft));
            for step in ["1.  In Shellport Einstellungen, Plugins öffnen", "2.  „Plugin hinzufügen“ und diesen Ordner wählen:"] {
                ui.label(step);
            }
            ui.add(egui::Label::new(egui::RichText::new(dir).font(strong(13.0))).wrap_mode(egui::TextWrapMode::Wrap));
            ui.label("3.  „Ansehen und einrichten“ anklicken, bestätigen und hier noch einmal messen");
        };
        let close = dialog(ctx, &th, "Plugin in Shellport einrichten", body, |ui, _| {
            again = (Button { icon: Sign::Rescan, ink: Some(th.accent), text: "Messen", ..Default::default() }).show(ui, &th).clicked();
            if (Button { icon: Sign::Copy, text: "Pfad kopieren", ..Default::default() }).show(ui, &th).clicked() {
                ui.ctx().copy_text(dir.clone());
            }
        });
        if again {
            acts.push(Act::Scan(self.input.clone()));
        }
        if close || again {
            self.plugin = None;
        }
    }

    /// Löschen im Hintergrund starten. `close` nennt Programme, die vorher beendet werden sollen.
    fn remove(&mut self, ctx: &egui::Context, w: Wish, close: Option<Trouble>) {
        (self.ask, self.stuck) = (None, None);
        #[cfg(test)]
        if let Some(c) = &self.cage {
            for x in &w.list {
                let p = std::path::Path::new(&x.path);
                assert!(p.starts_with(c) && p != c && !x.path.contains(".."), "außerhalb: {}", x.path);
            }
            if !w.forever || close.is_some() {
                return;
            }
        }
        if self.moving() || self.run.is_some() {
            return self.say("Erst fertig werden lassen, dann löschen", false);
        }
        self.hush();
        self.note = None;
        let job = Arc::new(Job::default());
        let ((tx, rx), c, j, forever, since) = (channel(), ctx.clone(), job.clone(), w.forever, SystemTime::now());
        let (root, volume) = self.data.as_ref().map(|d| (d.tree.root_path.clone(), d.volume)).unwrap_or_default();
        if w.several() {
            let list = w.list.clone();
            std::thread::spawn(move || {
                let _ = tx.send(clear(&list, &root, forever, &j).at(&root, volume));
                sys::refresh_bin();
                c.request_repaint();
            });
            self.bin = Some(Deleting { wish: w, since, job, rx });
            return;
        }
        let (path, size) = (w.list[0].path.clone(), w.list[0].size);
        std::thread::spawn(move || {
            let closed = close.map_or(Ok(()), |t| {
                sys::close_users(&t.path, &t.users).map_err(|why| Trouble { why, users: sys::users(&t.path), ..t })
            });
            let res = closed.and_then(|()| match remove::rerouted([path.as_str()], &root).is_empty() {
                false => Err(Trouble { path: path.clone(), why: remove::REROUTED.into(), left: 1, ..Default::default() }),
                true if forever => remove::forever(&path, &j),
                true => remove::to_bin(&path, size),
            });
            let gone = res.is_ok() as usize;
            let _ = tx.send(Report { res, kept: 0, gone, unfit: vec![], lost: 0, away: false }.at(&root, volume));
            c.request_repaint();
        });
        self.bin = Some(Deleting { wish: w, since, job, rx });
    }

    fn put_back(&mut self, ctx: &egui::Context, name: String, first: String, undo: Option<Gone>, work: impl FnOnce() -> Back + Send + 'static) {
        self.hush();
        // Danach wird sowieso neu gelesen
        if let Some(run) = self.run.take_if(|r| !r.other) {
            run.prog.stop.store(true, Relaxed);
        }
        self.note = None;
        let ((tx, rx), c) = (channel(), ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(work());
            c.request_repaint();
        });
        self.back = Some(Returning { name, first, undo, rx });
    }

    /// `done`: so viele Dateien sind weg.
    fn removed(&mut self, w: Wish, Report { res, kept, gone, unfit, lost, away }: Report, done: u64) {
        let alarm = if lost > 0 { format!(". Achtung: {} hat Windows endgültig gelöscht statt in den Papierkorb gelegt", files(lost)) } else { String::new() };
        if away {
            let at = self.data.as_ref().map(|d| d.path.clone()).unwrap_or_default();
            return self.say(format!("{at} ist nicht mehr erreichbar. Was davon noch da ist, zeigt F5, sobald es wieder verbunden ist{alarm}"), true);
        }
        let fresh = w.version == self.version;
        if w.several() {
            // von manchem bleibt der Ordner oder etwas Benutztes übrig: nachsehen statt rechnen
            match self.data.as_ref().filter(|_| fresh) {
                Some(d) => self.tidy.unmark(&d.tree, &w.ids),
                None => self.tidy.clear_marks(),
            }
            self.reload();
            if self.sel.iter().chain(&self.more).any(|i| w.ids.contains(i)) {
                self.pick(None);
            }
            let what = if w.forever { "gelöscht" } else { "im Papierkorb" };
            let left = match res {
                Ok(()) => 0,
                Err(t) if t.stopped => {
                    let part = if gone > 0 { format!(", {} von {} Einträgen {what}", num(gone as u64), num(w.ids.len() as u64)) } else { String::new() };
                    return self.say(format!("Löschen abgebrochen{part}{alarm}"), false);
                }
                Err(t) => t.left,
            };
            let mut s = match (kept, left + unfit.len() as u64) {
                (0, 0) => format!("{} {what}, {}", w.name, bytes(w.size)),
                _ if done == 0 && gone == 0 => "Nichts gelöscht".into(),
                // von einem Ordner können Dateien weg sein, auch wenn er selbst noch dasteht
                _ if gone == 0 => format!("{} teilweise {what}", w.name),
                _ => format!("{} von {} Einträgen {what}", num(gone as u64), num(w.ids.len() as u64)),
            };
            if kept > 0 {
                let other = if w.list.iter().any(|x| matches!(x.proof, Some(Proof::Archive(_)))) { "die andere Kopie oder der ausgepackte Inhalt" } else { "die andere Kopie" };
                s += &format!(". Von {} hat sich {other} geändert, darum bleiben sie", files(kept));
            }
            s += &alarm;
            if let Some(why) = unfit.first() {
                s += &if unfit.len() == 1 { format!(". 1 Eintrag bleibt: {why}") } else { format!(". {} Einträge bleiben: {why}", num(unfit.len() as u64)) };
            }
            if left > 0 {
                s += &if left == 1 { ". 1 Datei ist in Benutzung oder gesperrt und bleibt".into() } else { format!(". {} sind in Benutzung oder gesperrt und bleiben", files(left)) };
            }
            return self.say(s, false);
        }
        match res {
            Ok(()) => {
                // Wurde zwischendurch neu gelesen, gilt die alte Nummer nicht mehr
                if fresh { self.forget(w.ids[0]) } else { self.reload() }
                self.say(if w.forever { format!("{} gelöscht, {}", w.name, bytes(w.size)) } else { format!("{} liegt im Papierkorb", w.name) }, false);
            }
            Err(t) if t.why == remove::MISSING => {
                if fresh { self.forget(w.ids[0]) } else { self.reload() }
                self.say(format!("{} {}", w.name, t.why), false);
            }
            Err(t) => {
                // ein Teil des Ordners kann schon weg sein
                if w.forever && w.dir {
                    self.reload();
                }
                if t.stopped {
                    self.say(format!("{}: Löschen abgebrochen", w.name), false);
                } else {
                    self.stuck = Some(Stuck { wish: w, trouble: t });
                }
            }
        }
    }

    fn reload(&mut self) {
        if let Some(p) = self.data.as_ref().map(|d| d.path.clone()) {
            self.scan(p, false);
        }
    }

    fn keys(&mut self, ctx: &egui::Context, d: Option<&Data>, acts: &mut Vec<Act>) {
        if let Some(p) = ctx.input(|i| i.raw.dropped_files.first().map(|f| f.path().to_path_buf())) {
            let p = if p.is_dir() { p } else { p.parent().map(Into::into).unwrap_or(p) };
            acts.push(Act::Scan(p.display().to_string()));
        }
        if self.asked() || self.plugin.is_some() || self.updates.showing() {
            return;
        }
        self.help ^= ctx.input(|i| i.key_pressed(K::F1));
        if self.help {
            return;
        }
        let find = egui::Id::unique("suche");
        if let Some(m) = struck(ctx, K::F5) {
            let p = d.map_or_else(|| self.input.clone(), |d| d.path.clone());
            acts.push(if m.shift { Act::Full(p) } else { Act::Scan(p) });
        }
        for (key, id, text) in [(K::F, find, &self.query), (K::L, egui::Id::unique("ziel"), &self.input)] {
            if struck(ctx, key).is_some_and(|m| m.command && !m.alt) {
                enter(ctx, id, text);
            }
        }
        // ein offenes Menü nimmt Esc für sich
        let esc = ctx.input(|i| i.key_pressed(K::Escape)) && !egui::Popup::is_any_open(ctx);
        if esc && self.run.is_some() {
            acts.push(Act::Stop);
            return;
        }
        let Some(d) = d else { return };
        let t = &d.tree;
        if esc {
            if !self.query.is_empty() {
                self.query.clear();
                self.hits = None;
            } else if self.focus != Focus::All {
                acts.push(Act::Focus(self.focus));
            }
        }
        for (way, button, key) in [(0, egui::PointerButton::Extra1, K::ArrowLeft), (1, egui::PointerButton::Extra2, K::ArrowRight)] {
            if ctx.input(|i| i.pointer.button_pressed(button)) || struck(ctx, key).is_some_and(|m| m.alt) {
                return acts.push(Act::Turn(way));
            }
        }
        for (key, tab) in [(K::Num1, Tab::Folders), (K::Num2, Tab::Files), (K::Num3, Tab::Types), (K::Num4, Tab::Tidy)] {
            if struck(ctx, key).is_some_and(|m| m.command && !m.alt) {
                self.turn(tab);
            }
        }
        if ctx.egui_wants_keyboard_input() {
            return; // gerade wird getippt
        }
        // Einfach lostippen oder einfügen: Das Suchfeld wird erst nach uns gezeichnet und nimmt es gleich mit
        if ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Text(s) | egui::Event::Paste(s) if !s.trim().is_empty()))) && !egui::Popup::is_any_open(ctx) {
            return ctx.memory_mut(|m| m.request_focus(find));
        }
        let hit = |k| ctx.input(|i| i.key_pressed(k));
        if struck(ctx, K::Z).is_some_and(|m| m.command && !m.shift && !m.alt) {
            return acts.push(Act::Undo);
        }
        if hit(K::Backspace) && self.root != t.root {
            acts.push(Act::Zoom(t.nodes[self.root as usize].parent));
        }
        // hinauf und hinunter in der Liste, die gerade zu sehen ist
        let sel = self.sel.filter(|&s| t.exists(s));
        let step = [(K::ArrowDown, 1), (K::ArrowUp, -1), (K::PageDown, 15), (K::PageUp, -15), (K::End, isize::MAX), (K::Home, isize::MIN)].into_iter().find(|x| hit(x.0));
        if self.tab == Tab::Tidy {
            self.tidy_keys(ctx, t, step.map(|s| s.1), acts);
        }
        if let (Tab::Types, Some(list)) = (self.tab, &self.exts) {
            let here = list.iter().position(|x| self.focus == Focus::Ext(x.0));
            let to = step.map(|(_, by)| here.map_or(0, |i| i.saturating_add_signed(by).min(list.len().saturating_sub(1))));
            if let Some(x) = to.and_then(|i| list.get(i)) {
                (self.focus, self.hits, self.scroll) = (Focus::Ext(x.0), None, true);
            } else if here.is_some() && hit(K::Enter) {
                return self.turn(Tab::Files);
            }
        }
        if let Some((key, by)) = step {
            let list: Vec<u32> = match (&self.rows, &self.hits, self.tab) {
                (Some(rows), _, Tab::Folders) => rows.iter().map(|r| r.0).collect(),
                (_, Some(h), Tab::Files) => h.ids.clone(),
                _ => return,
            };
            // noch nichts ausgewählt: oben anfangen
            let to = sel.and_then(|s| list.iter().position(|&i| i == s)).map_or(0, |i| i.saturating_add_signed(by).min(list.len() - 1));
            if let Some(&to) = list.get(to) {
                if struck(ctx, key).is_some_and(|m| m.shift) { self.span(to) } else { self.pick(Some(to)) }
                self.scroll = true;
            }
            return;
        }
        if self.tab == Tab::Files && struck(ctx, K::A).is_some_and(|m| m.command) {
            if let Some((first, last)) = self.hits.as_ref().and_then(|h| h.ids.first().copied().zip(h.ids.last().copied())) {
                self.pick(Some(first));
                self.span(last);
            }
            if let Some(h) = self.hits.as_ref().filter(|h| h.count > h.ids.len()) {
                let s = format!("Ausgewählt sind die ersten {} von {}, mehr zeigt die Liste nicht", num(h.ids.len() as u64), num(h.count as u64));
                self.say(s, false);
            }
        }
        let Some(s) = self.sel.filter(|&s| t.exists(s)) else { return };
        // Umschalt+Entf kommt unter Windows als „Ausschneiden“ an, Strg+X aber auch. Ist Umschalt im selben Bild
        // schon wieder los, verrät es das losgelassene Entf
        let del = struck(ctx, K::Delete);
        let (cut, up) = ctx.input(|i| (i.events.contains(&egui::Event::Cut), i.key_released(K::Delete) || i.modifiers.shift && !i.modifiers.command));
        let shift = del.map_or(cut && up, |m| m.shift);
        if (del.is_some() || shift) && !self.moving() {
            let ids = self.picked(t);
            if ids.iter().any(|&i| removable(t, i)) {
                acts.push(Act::Ask(Ask { ids, forever: shift, tidy: false }));
            } else {
                self.say(&fixed(t, ids[0]), false);
            }
        }
        if cut && !shift && cfg!(windows) {
            acts.push(Act::Cut(self.picked(t)));
        }
        if ctx.input(|i| i.events.contains(&egui::Event::Copy)) {
            acts.push(Act::Copy(self.picked(t)));
        }
        if hit(K::Enter) {
            acts.extend(self.enter(t, s));
        }
        if self.tab != Tab::Folders {
            return;
        }
        let opened = self.open.contains(&s);
        if (hit(K::ArrowRight) && !opened && t.is_dir(s)) || (hit(K::ArrowLeft) && opened) {
            acts.push(Act::Toggle(s));
        } else if hit(K::ArrowLeft) && s != t.root {
            self.pick(Some(t.nodes[s as usize].parent));
            self.scroll = true;
        }
    }
}

impl eframe::App for App {
    /// Läuft auch, wenn das Fenster nicht zu sehen ist.
    fn logic(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.poll();
        self.returned(ctx);
        self.announce(ctx);
        #[cfg(windows)]
        self.rest(ctx);
    }

    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        self.frame(ui);
    }
}

impl App {
    /// Minimiert braucht wiz fast keinen Arbeitsspeicher.
    #[cfg(windows)]
    fn rest(&mut self, ctx: &egui::Context) {
        let away = ctx.input(|i| i.viewport().minimized == Some(true)) && self.run.is_none();
        if away && !self.resting {
            sys::rest();
        }
        self.resting = away;
    }

    fn frame(&mut self, ui: &mut Ui) {
        let start = Instant::now();
        self.paint(ui);
        // länger als ein Bild auf einem 60-Hz-Schirm
        if start.elapsed().as_millis() > 16 {
            wiz::prof("Bild gezeichnet", start.elapsed());
        }
    }

    fn paint(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        self.poll();
        // Strg+Plus nur so weit, wie noch alles ins Fenster passt
        let (size, zoom) = (ctx.content_rect().size(), ctx.zoom_factor());
        let most = zoom * (size / LEAST).min_elem();
        if zoom > 1.0 && most < zoom && size.min_elem() > 100.0 {
            ctx.set_zoom_factor(most.max(1.0));
        }
        // Wer ein anderes Laufwerk misst, will nicht das alte sehen. Geht es schnell, flackert auch nichts.
        // Eine offene Frage gehört aber noch zum alten Stand, die bleibt stehen.
        let away = !self.asked() && self.run.as_ref().is_some_and(|r| r.other && r.since.elapsed() > Duration::from_millis(400));
        let d = self.data.clone().filter(|_| !away);
        let mut acts = Vec::new();
        self.keys(&ctx, d.as_deref(), &mut acts);
        let th = self.th;
        let frame = |left, right, top, bottom| egui::Frame::new().fill(th.panel).inner_margin(egui::Margin { left, right, top, bottom });

        egui::Panel::top("kopf").exact_size(40.0).frame(frame(8, 8, 0, 0)).show(ui, |ui| self.bar(ui, d.as_deref(), &mut acts));
        // Linux liest immer Ordner für Ordner; dort stört nur, was anderen Benutzern gehört
        let locked = d.as_ref().map_or(0, |d| d.tree.errors);
        let missing = d.as_ref().map_or(0, |d| d.tree.missing);
        if missing > 0 {
            egui::Panel::top("fehlt").exact_size(34.0).frame(frame(8, 8, 0, 0).fill(map::mix(th.panel, th.notice, 0.22))).show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::hover());
                    Sign::Warn.paint(ui.painter(), r.center(), 15.0, th.text);
                    let what = if missing == 1 { "1 Ordner ist noch nicht gelesen und fehlt".into() } else { format!("{} Ordner sind noch nicht gelesen und fehlen", num(missing)) };
                    ui.label(format!("Scan vorzeitig beendet: {what} in den Größen"));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if (Button { icon: Sign::Rescan, text: "Ganz scannen", ..Default::default() }).show(ui, &th).clicked() {
                            acts.push(Act::Full(d.as_ref().unwrap().path.clone()));
                        }
                    });
                });
            });
        } else if !self.admin && (cfg!(windows) || locked > 0) && !d.as_ref().is_some_and(|d| d.tree.is_remote()) {
            egui::Panel::top("rechte").exact_size(34.0).frame(frame(8, 8, 0, 0).fill(map::mix(th.panel, th.notice, 0.22))).show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::hover());
                    Sign::Warn.paint(ui.painter(), r.center(), 15.0, th.text);
                    if cfg!(not(windows)) {
                        ui.label(format!("{} Ordner gehören anderen Benutzern und fehlen hier. Alles misst im Terminal: sudo wiz {}", num(locked), d.as_ref().map_or("/", |d| &d.path)));
                        return;
                    }
                    ui.label("Ohne Adminrechte dauert der erste Scan länger, und gesperrte Ordner fehlen");
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if (Button { text: "Als Admin neu starten", ..Default::default() }).show(ui, &th).clicked() {
                            acts.push(Act::Admin);
                        }
                    });
                });
            });
        }
        egui::Panel::bottom("fuss").exact_size(32.0).show_separator_line(false).frame(frame(8, 8, 2, 4)).show(ui, |ui| self.foot(ui, d.as_deref(), &mut acts));
        if let Some(d) = d.as_deref() {
            egui::Panel::top("latte").resizable(false).show_separator_line(false).frame(frame(8, 8, 8, 4)).show(ui, |ui| self.ruler(ui, d, &mut acts));
            // im kleinen Fenster bleibt der Karte immer fast die Hälfte
            let most = (ui.available_width() * 0.55).clamp(440.0, 900.0);
            egui::Panel::left("listen").resizable(true).show_separator_line(false).default_size(600.0).size_range(440.0..=most).frame(frame(8, 3, 2, 2)).show(ui, |ui| self.side(ui, d, &mut acts));
            egui::CentralPanel::default().frame(frame(3, 8, 2, 2)).show(ui, |ui| self.chart(ui, d, &mut acts));
            self.confirm(&ctx, d, &mut acts);
            self.explain(&ctx, &mut acts);
            self.pack.show(&ctx, &th);
            self.tidy.ask(&ctx, &th);
        } else {
            egui::CentralPanel::default().frame(frame(0, 0, 0, 0)).show(ui, |ui| self.waiting(ui, &mut acts));
        }
        self.set_up(&ctx, &mut acts);
        let free = self.run.is_none() && !self.asked() && self.plugin.is_none() && !self.moving() && !self.help;
        self.updates.show(&ctx, &th, free);
        if self.help && help::show(&ctx, &th) {
            self.help = false;
        }
        drop(d); // damit Löschen und Umrechnen den Baum ändern dürfen
        for a in acts {
            self.act(&ctx, a);
            ctx.request_repaint();
        }
        if self.run.is_some() {
            ctx.request_repaint_after(Duration::from_millis(33));
        }
    }
}

/// Fenster ohne OpenGL aufbauen.
#[cfg(windows)]
const NO_GL: &str = "--ohne-opengl";

#[cfg(windows)]
/// Abschließendes \ weglassen: \" würde das Anführungszeichen schlucken.
fn arguments(path: &str) -> String {
    let gl = if std::env::args().any(|a| a == NO_GL) { NO_GL } else { "" };
    format!("\"{}\" {gl}", path.trim_matches('"').trim_end_matches('\\'))
}

/// Ohne Terminal sähe man sonst nur: Es passiert nichts.
fn main() -> std::process::ExitCode {
    static SPOT: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());
    let usual = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |p| {
        *SPOT.lock().unwrap_or_else(|e| e.into_inner()) = p.to_string();
        usual(p);
    }));
    let why = match std::panic::catch_unwind(launch) {
        Ok(Ok(())) => return std::process::ExitCode::SUCCESS,
        Ok(Err(e)) => no_window(&e.to_string()),
        Err(_) => format!("wiz ist abgestürzt.\n\nBitte melde es mit diesem Text (Strg+C kopiert ihn) auf github.com/LennyGodart/wiz/issues:\n\nwiz {}, {}", env!("CARGO_PKG_VERSION"), SPOT.lock().unwrap_or_else(|e| e.into_inner())),
    };
    eprintln!("{why}");
    #[cfg(windows)]
    sys::alarm(&why);
    std::process::ExitCode::FAILURE
}

/// `wizgui C:\Program Files`: Wer die Anführungszeichen vergisst, meint trotzdem einen Ordner.
fn joined(mut parts: Vec<String>) -> Option<String> {
    let (whole, there) = (parts.join(" "), |p: &str| std::path::Path::new(p).exists());
    if parts.len() > 1 && (there(&whole) || !there(&parts[0])) {
        return Some(whole);
    }
    (!parts.is_empty()).then(|| parts.swap_remove(0))
}

fn no_window(why: &str) -> String {
    format!("wiz bekommt hier kein Fenster auf. Meist fehlt ein aktueller Grafiktreiber.\n\nIm Terminal geht es auch ohne: wiz {}\n\nMeldung: {why}", if cfg!(windows) { "C:" } else { "/" })
}

fn launch() -> eframe::Result {
    let path = joined(std::env::args().skip(1).filter(|a| !a.starts_with("--ohne-")).collect());
    #[cfg(windows)]
    let ask = !std::env::args().any(|a| a == "--ohne-admin");
    let path = path.unwrap_or_else(|| if cfg!(windows) { std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into()) } else { "/".into() });
    let path = if wiz::is_image(&path) { path } else { wiz::fix_drive(&path).display().to_string() };
    // als Admin startet wiz in einem anderen Ordner, `.` wäre dann etwas anderes. `NAS:/volume1` ist ein Server
    let path = std::path::absolute(&path).ok().filter(|_| !path.contains(':') && !path.starts_with(['/', '\\']) && std::path::Path::new(&path).exists()).map_or(path, |p| p.display().to_string());
    // Nur mit Adminrechten lässt sich die Platte direkt lesen. Wer ablehnt, bekommt den langsamen Weg.
    #[cfg(windows)]
    if ask && !sys::is_admin() && sys::relaunch_admin(&arguments(&path)) {
        return Ok(());
    }
    wiz::init_pool();
    let ctx = Arc::new(OnceLock::new());
    let run = start(&path, Metric::Alloc, None, ctx.clone());
    let first = std::rc::Rc::new(std::cell::RefCell::new(Some((path, run, ctx))));
    let open = |renderer| {
        let first = first.clone();
        let make = move |cc: &eframe::CreationContext| {
            let (path, run, ctx) = first.take().ok_or("wiz läuft schon")?;
            Ok(Box::new(App::new(cc, path, run, ctx)) as Box<dyn eframe::App>)
        };
        eframe::run_native("wiz", options(renderer), Box::new(make))
    };
    // OpenGL kommt mit einem Bruchteil des Speichers aus. Fehlt es, bricht eframe ab, je nach Grund
    // mitten im Aufbau: dann neu starten, mit Vulkan oder DirectX.
    #[cfg(windows)]
    if !std::env::args().any(|a| a == NO_GL) {
        let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| open(eframe::Renderer::Glow)));
        if first.borrow().is_none() {
            return done.unwrap_or_else(|why| std::panic::resume_unwind(why));
        }
        // die Frage nach Adminrechten ist schon beantwortet
        let again = std::env::current_exe().and_then(|exe| std::process::Command::new(exe).args([NO_GL, "--ohne-admin"]).args(std::env::args_os().skip(1)).spawn());
        return again.map(|_| ()).map_err(|e| eframe::Error::AppCreation(e.into()));
    }
    open(eframe::Renderer::Wgpu)
}

/// So viel Platz braucht der Inhalt, wenn alles größer gestellt ist.
const LEAST: egui::Vec2 = vec2(680.0, 400.0);

/// Kleiner geht das Fenster nicht.
const SMALL: egui::Vec2 = vec2(960.0, 600.0);

/// Größe und Ort beim Start. Passt das Fenster nicht auf den Bildschirm, füllt es ihn, sonst lägen die Knöpfe
/// unten hinter der Taskleiste.
fn place(view: egui::ViewportBuilder, room: Option<[f32; 4]>) -> egui::ViewportBuilder {
    const SIZE: egui::Vec2 = vec2(1440.0, 900.0);
    const RIM: egui::Vec2 = vec2(16.0, 39.0); // Rahmen und Titelleiste von Windows
    let Some([x, y, w, h]) = room else { return view.with_inner_size(SIZE) };
    let rest = vec2(w, h) - SIZE - RIM;
    if rest.min_elem() < 0.0 {
        // die Größe gilt, sobald jemand das Fenster wieder verkleinert
        return view.with_inner_size((vec2(w, h) * 0.9 - RIM).max(SMALL)).with_maximized(true);
    }
    view.with_inner_size(SIZE).with_position(pos2(x, y) + (rest / 2.0).floor())
}

fn options(renderer: eframe::Renderer) -> eframe::NativeOptions {
    eframe::NativeOptions {
        renderer,
        viewport: place(egui::ViewportBuilder::default().with_title("wiz").with_app_id("wiz").with_icon(egui::IconData { rgba: include_bytes!("../../assets/wiz-64.rgba").to_vec(), width: 64, height: 64 }).with_min_inner_size(SMALL), sys::work_area()),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::Pos2;
    use egui::{Event, Modifiers, PointerButton};

    /// Die echte Oberfläche ohne Fenster, mit nachgestellter Maus und Tastatur.
    pub struct Stage {
        pub ctx: egui::Context,
        pub app: App,
        pub time: f64,
        pub dir: std::path::PathBuf,
        pub size: egui::Vec2,
    }

    impl Stage {
        pub fn new(tag: &str) -> Self {
            Self::open(std::env::temp_dir().join(format!("wiz-ui-{tag}-{}", std::process::id())), |_| ())
        }
        /// Nicht unter %TEMP%, dort gilt alles als Teil eines Programms.
        pub fn set(tag: &str, more: impl FnOnce(&std::path::Path)) -> Self {
            Self::open(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("target/ui-{tag}-{}", std::process::id())), more)
        }
        fn open(dir: std::path::PathBuf, more: impl FnOnce(&std::path::Path)) -> Self {
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("gross/innen")).unwrap();
            std::fs::create_dir_all(dir.join("klein")).unwrap();
            std::fs::write(dir.join("gross/innen/film.mp4"), vec![1u8; 900_000]).unwrap();
            std::fs::write(dir.join("gross/ton.mp3"), vec![1u8; 300_000]).unwrap();
            std::fs::write(dir.join("klein/text.txt"), vec![1u8; 200_000]).unwrap();
            more(&dir);
            let ctx = egui::Context::default();
            theme::fonts(&ctx);
            theme::DARK.apply(&ctx);
            let p = dir.display().to_string();
            let run = start(&p, Metric::Alloc, None, Arc::new(OnceLock::new()));
            let app = App::blank(Arc::new(OnceLock::new()), theme::DARK, true, p, run, channel().1);
            let mut s = Stage { ctx, app, time: 0.0, dir, size: vec2(1440.0, 900.0) };
            s.settle();
            s
        }
        pub fn step(&mut self, events: Vec<Event>) -> egui::FullOutput {
            self.time += 0.05;
            let raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, self.size)), time: Some(self.time), events, ..Default::default() };
            let mut out = self.ctx.run_ui(raw, |ui| self.app.frame(ui));
            out.textures_delta.clear(); // im Test malt niemand
            out
        }
        /// Warten, bis Scan und Animation fertig sind.
        pub fn settle(&mut self) {
            for i in 0.. {
                self.step(vec![]);
                if self.app.run.is_none() && self.app.anim.is_none() && !self.app.tidy.busy() && i > 3 {
                    return;
                }
                let a = &self.app;
                assert!(i < 3000, "wird nicht fertig: Scan {}, Karte {}, Aufräumen {}, Meldung {:?}", a.run.is_some(), a.anim.is_some(), a.tidy.busy(), a.note.as_ref().map(|n| &n.0));
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        pub fn click(&mut self, pos: Pos2, times: usize) {
            self.step(vec![Event::PointerMoved(pos)]);
            for _ in 0..times {
                for pressed in [true, false] {
                    let modifiers = self.ctx.input(|i| i.modifiers);
                    self.step(vec![Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers }]);
                }
            }
        }
        pub fn key(&mut self, key: K) {
            let modifiers = self.ctx.input(|i| i.modifiers); // was gerade gehalten wird
            for pressed in [true, false] {
                self.step(vec![Event::Key { key, physical_key: None, pressed, repeat: false, modifiers }]);
            }
        }
        pub fn id(&self, name: &str) -> u32 {
            let t = &self.app.data.as_ref().unwrap().tree;
            (0..t.nodes.len() as u32).find(|&i| t.exists(i) && t.name(i) == name).unwrap()
        }
        /// Mitte der Namenszeile eines Ordners oder einer Datei auf der Karte.
        fn on_map(&self, name: &str) -> Pos2 {
            let m = self.app.map.as_ref().unwrap();
            let r = m.area(self.id(name)).unwrap();
            let left = 1440.0 - 9.0 - m.key.px[0] as f32;
            let top = 900.0 - 32.0 - 3.0 - m.key.px[1] as f32;
            pos2(left + r.center().x, top + r.min.y + 8.0)
        }
    }
    impl Drop for Stage {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// Wild klicken, tippen, löschen und neu lesen, während sich der Ordner von außen ändert. Danach muss
    /// noch alles stimmen. Länger und mit anderem Zufall: `WIZ_AFFE=200000 WIZ_ZUFALL=5`.
    #[test]
    fn affe() {
        let read = |name: &str| std::env::var(name).ok().and_then(|v| v.parse::<u64>().ok());
        let (steps, seed) = (read("WIZ_AFFE").unwrap_or(if cfg!(debug_assertions) { 300 } else { 1500 }), read("WIZ_ZUFALL").unwrap_or(1));
        let mut s = Stage::set(&format!("affe{seed}"), |_| ());
        s.app.cage = Some(s.dir.clone());
        let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let mut any = move |n: usize| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 11) as usize % n
        };
        const KEYS: [K; 23] = [
            K::F5, K::Delete, K::Enter, K::Enter, K::Escape, K::Backspace, K::ArrowUp, K::ArrowDown, K::ArrowLeft, K::ArrowRight, K::Home, K::End, K::PageDown, K::PageUp, K::Tab, K::F1, K::Space,
            K::A, K::F, K::Num1, K::Num2, K::Num3, K::Num4,
        ];
        const WORDS: [&str; 17] = ["/", "C:", "gross\\", "*.mp4", ">1 MB", "a", "!", "\"", "<", ">", "|", " ", "ß", "*", "7 Tage", "!gross", "\\"];
        const NAMES: [&str; 10] = ["film.mp4", "Übung", "a", "a.txt", "node_modules", "package.json", "package-lock.json", "Cache", "x y.zip", "日本.iso"];
        let mut size = vec2(1440.0, 900.0);
        // Scans, gelöscht, Rückfragen, Aufräumen, in Ordner hinein, Filter, Suche, von selbst aktuell, gepackt
        let mut did = [0; 9];
        for n in 0..steps {
            let mods = match any(6) {
                0 => Modifiers::CTRL | Modifiers::COMMAND,
                1 => Modifiers::SHIFT,
                2 => Modifiers::ALT,
                _ => Modifiers::NONE,
            };
            let mut events = vec![Event::ModifiersChanged(mods)];
            match any(21) {
                0..=7 => {
                    let at = pos2(any(size.x as usize + 1) as f32, any(size.y as usize + 1) as f32);
                    events.push(Event::PointerMoved(at));
                    let button = [PointerButton::Primary, PointerButton::Primary, PointerButton::Primary, PointerButton::Secondary, PointerButton::Extra1, PointerButton::Extra2][any(6)];
                    for _ in 0..1 + any(2) {
                        for pressed in [true, false] {
                            events.push(Event::PointerButton { pos: at, button, pressed, modifiers: mods });
                        }
                    }
                }
                8..=13 => {
                    let key = KEYS[any(KEYS.len())];
                    for pressed in [true, false] {
                        events.push(Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: mods });
                    }
                }
                14 => events.push(Event::Text(WORDS[any(WORDS.len())].into())),
                15 => events.push(Event::MouseWheel { source: egui::MouseWheelSource::Wheel, unit: egui::MouseWheelUnit::Line, delta: vec2(0.0, any(9) as f32 - 4.0), phase: egui::TouchPhase::Move, modifiers: mods }),
                16 => events.push(Event::Cut),
                17 => {
                    // von außen: etwas kommt dazu, verschwindet oder heißt anders
                    let dirs = ["", "gross", "gross/innen", "klein", "klein/node_modules", "Übung", "a"];
                    let dir = s.dir.join(dirs[any(dirs.len())]);
                    let (one, two) = (dir.join(NAMES[any(NAMES.len())]), dir.join(NAMES[any(NAMES.len())]));
                    match any(5) {
                        0 => _ = std::fs::create_dir_all(&one),
                        1 => _ = std::fs::rename(&one, &two),
                        2 => _ = std::fs::remove_file(&one).or_else(|_| std::fs::remove_dir_all(&one)),
                        _ => _ = std::fs::write(&one, vec![any(3) as u8; any(3_000_000)]),
                    }
                }
                18 => size = [vec2(1440.0, 900.0), vec2(700.0, 420.0), vec2(2560.0, 1400.0), vec2(960.0, 600.0), vec2(200.0, 90.0), vec2(0.0, 0.0)][any(6)],
                20 => s.ctx.set_zoom_factor([1.0, 1.0, 1.5, 3.0][any(4)]),
                // in ein anderes Programm und länger als eine Sekunde später zurück
                19 if any(2) == 0 => s.app.away = Instant::now().checked_sub(Duration::from_secs(2)),
                19 if s.app.ask.is_none() => {
                    let there = |i: &u32| s.app.data.as_ref().is_some_and(|d| d.tree.exists(*i));
                    let id = s.app.sel.filter(there).unwrap_or(s.app.root);
                    let ctx = s.ctx.clone();
                    s.app.act(&ctx, Act::Pack(id));
                    for _ in 0..200 {
                        if !s.app.pack.asking() || s.app.pack.ready().is_some() {
                            break;
                        }
                        s.step(vec![]);
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    if any(4) > 0 && s.app.pack.ready().is_some() {
                        s.app.pack.start(&ctx, any(3) == 0);
                        did[8] += 1;
                    }
                }
                _ => s.time += any(4) as f64,
            }
            if any(300) == 0 {
                same_as_fresh(&mut s);
            }
            s.time += 0.02;
            let mut raw = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)), time: Some(s.time), events, ..Default::default() };
            raw.viewports.entry(egui::ViewportId::ROOT).or_default().focused = Some(true);
            let now = |a: &App| [a.run.is_some(), a.bin.is_some(), a.ask.is_some(), a.tab == Tab::Tidy, a.root != a.data.as_ref().map_or(0, |d| d.tree.root), a.focus != Focus::All, !a.query.is_empty(), a.quiet.is_some()];
            let was = now(&s.app);
            let look = |ui: &mut Ui| {
                s.app.returned(ui.ctx());
                s.app.frame(ui)
            };
            s.ctx.run_ui(raw, look).textures_delta.clear();
            did.iter_mut().zip(was).zip(now(&s.app)).for_each(|((n, was), is)| *n += (is && !was) as u32);
            // jede dritte Rückfrage bestätigen, aber nie über den echten Papierkorb
            if s.app.ask.is_some() && any(3) == 0 {
                let a = Ask { forever: true, ..s.app.ask.take().unwrap() };
                s.app.act(&s.ctx.clone(), Act::Delete(a));
                did[1] += s.app.bin.is_some() as u32;
            }
            let Some(d) = &s.app.data else { continue };
            let t = &d.tree;
            let there = |i: u32| (i as usize) < t.nodes.len() && t.exists(i);
            assert!(t.dir(s.app.root).is_some(), "Schritt {n}: Die Karte zeigt einen Ordner, den es nicht gibt");
            assert!(s.app.sel.iter().chain(&s.app.more).all(|&i| there(i)), "Schritt {n}: ausgewählt ist etwas, das es nicht gibt");
        }
        eprintln!("Zufall {seed}: {did:?}");
        assert!(steps < 4000 || did[..if cfg!(windows) { 9 } else { 8 }].iter().all(|&n| n > 0), "Das meiste kam nie dran: {did:?}");
        same_as_fresh(&mut s);
    }

    /// Zur Ruhe kommen, die Änderungen holen, mit einem frischen Scan vergleichen.
    fn same_as_fresh(s: &mut Stage) {
        let open = |a: &App| [("Scan", a.run.is_some()), ("Löschen", a.moving()), ("Rückfrage", a.ask.is_some()), ("Packen", a.pack.asking()), ("Hindernis", a.stuck.is_some()), ("Hilfe", a.help)].into_iter().filter(|x| x.1).map(|x| x.0).collect::<Vec<_>>();
        s.step(vec![Event::ModifiersChanged(Modifiers::NONE)]); // Strg+Esc schließt nichts
        for n in 0.. {
            s.key(K::Escape);
            let left = open(&s.app);
            if left.is_empty() {
                break;
            }
            assert!(n < 1000, "geht mit Esc nicht zu: {left:?}, {:?}", s.app.note);
            std::thread::sleep(Duration::from_millis(10));
        }
        s.settle();
        let path = s.dir.display().to_string();
        s.app.act(&s.ctx.clone(), Act::Scan(path.clone()));
        assert!(s.app.run.is_some(), "F5 geht nicht mehr: {:?}", s.app.note);
        s.settle();
        let list = |t: &Tree| {
            let ids = (0..t.nodes.len() as u32).filter(|&i| t.exists(i) && t.is_under(i, t.root));
            let mut v: Vec<_> = ids.map(|i| (t.label(i), t.size(i), t.alloc(i), t.mtime(i), t.dir(i).map(|d| (d.files, t.kids(i).len())))).collect();
            v.sort();
            v
        };
        let (old, new) = (list(&s.app.data.as_ref().unwrap().tree), list(&wiz::scan(&path, &Progress::default()).unwrap()));
        let wrong: Vec<_> = old.iter().filter(|x| !new.contains(x)).chain(new.iter().filter(|x| !old.contains(x))).collect();
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// Bleibt die Maus auf einer Fläche ohne lesbaren Namen stehen, steht er daneben.
    #[test]
    fn name_neben_der_maus() {
        let mut s = Stage::set("hinweis", |d| {
            std::fs::write(d.join("gross.mp4"), vec![1; 4 << 20]).unwrap();
            std::fs::write(d.join("winzig.txt"), vec![1; 40_000]).unwrap();
        });
        let mut hint = |name: &str| {
            let r = s.app.map.as_ref().unwrap().area(s.id(name)).unwrap();
            let at = s.on_map(name) - vec2(0.0, 8.0 - r.height().min(16.0) / 2.0);
            s.step(vec![Event::PointerMoved(at)]);
            for _ in 0..4 {
                s.time += 0.5;
                s.step(vec![]);
            }
            assert_eq!(s.app.hover, Some(s.id(name)));
            s.ctx.memory(|m| m.areas().visible_layer_ids().iter().any(|l| l.order == egui::Order::Tooltip))
        };
        assert!(hint("winzig.txt"));
        assert!(!hint("gross.mp4"));
    }

    #[cfg(windows)]
    #[test]
    fn gepackt_speichern() {
        let mut s = Stage::new("packen");
        let act = |s: &mut Stage, a| {
            let ctx = s.ctx.clone();
            s.app.act(&ctx, a);
        };
        let wait = |s: &mut Stage, done: fn(&App) -> bool| {
            for _ in 0..3000 {
                s.step(vec![]);
                if done(&s.app) {
                    return s.settle();
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("wird nicht fertig");
        };
        let used = |s: &Stage| s.app.data.as_ref().unwrap().tree.alloc(s.app.root);
        let (before, gross) = (used(&s), s.id("gross"));
        act(&mut s, Act::Pack(gross));
        assert!(s.app.pack.asking());
        wait(&mut s, |a| a.pack.ready().is_some());
        assert_eq!(s.app.pack.ready(), Some((true, false)));
        // solange das Fenster offen ist, löscht Entf nichts. Escape schließt es
        s.app.pick(Some(gross));
        s.key(K::Delete);
        assert!(s.app.ask.is_none());
        s.key(K::Escape);
        assert!(!s.app.pack.asking() && !s.app.moving());
        act(&mut s, Act::Pack(gross));
        wait(&mut s, |a| a.pack.ready().is_some());
        let ctx = s.ctx.clone();
        s.app.pack.start(&ctx, false);
        assert!(s.app.moving());
        wait(&mut s, |a| !a.moving());
        let small = used(&s);
        assert!(small * 3 < before, "{small} statt {before}");
        assert!(s.app.note.as_ref().unwrap().0.starts_with("gross gepackt, das spart 1,"), "{:?}", s.app.note);
        assert_eq!(std::fs::read(s.dir.join("gross/ton.mp3")).unwrap(), vec![1u8; 300_000]);
        // und zurück
        let gross = s.id("gross");
        act(&mut s, Act::Pack(gross));
        wait(&mut s, |a| a.pack.ready().is_some());
        assert_eq!(s.app.pack.ready(), Some((false, true)));
        s.app.pack.start(&ctx, true);
        wait(&mut s, |a| !a.moving());
        assert_eq!(used(&s), before);
        // das ganze Laufwerk und Windows selbst nie
        assert!(!wiz::pack::able(&wiz::scan("C:\\Windows\\Media", &Progress::default()).unwrap(), 0));
    }

    #[test]
    fn karte_auswaehlen_hinein_und_hinaus() {
        let mut s = Stage::new("karte");
        let (film, innen, top) = (s.id("film.mp4"), s.id("innen"), s.app.root);
        s.click(s.on_map("film.mp4"), 1);
        assert_eq!(s.app.sel, Some(film));
        assert!(s.app.open.contains(&innen), "Ordner darüber müssen aufklappen");
        s.time += 2.0;
        s.click(s.on_map("gross"), 2);
        assert!(s.app.anim.is_some() || s.app.root == s.id("gross"));
        s.settle();
        assert_eq!(s.app.root, s.id("gross"));
        s.key(K::Backspace);
        s.settle();
        assert_eq!(s.app.root, top);
        // Doppelklick auf eine Datei öffnet ihren Ordner
        s.time += 2.0;
        s.click(s.on_map("film.mp4"), 2);
        s.settle();
        assert_eq!(s.app.root, innen);
    }

    #[test]
    fn zurueck_und_vor_auf_der_karte() {
        let mut s = Stage::new("reise");
        let (top, gross, innen) = (s.app.root, s.id("gross"), s.id("innen"));
        let press = |s: &mut Stage, button| {
            for pressed in [true, false] {
                s.step(vec![Event::PointerButton { pos: pos2(700.0, 500.0), button, pressed, modifiers: Modifiers::NONE }]);
            }
            s.settle();
        };
        let ctx = s.ctx.clone();
        s.app.act(&ctx, Act::Zoom(gross));
        s.settle();
        s.app.act(&ctx, Act::Zoom(innen));
        s.settle();
        press(&mut s, PointerButton::Extra1);
        assert_eq!(s.app.root, gross);
        press(&mut s, PointerButton::Extra1);
        assert_eq!(s.app.root, top);
        press(&mut s, PointerButton::Extra1); // weiter zurück geht es nicht
        assert_eq!(s.app.root, top);
        press(&mut s, PointerButton::Extra2);
        assert_eq!(s.app.root, gross);
        // nach einem Rescan geht es weiter, wo es aufgehört hat
        s.key(K::F5);
        s.settle();
        press(&mut s, PointerButton::Extra2);
        assert_eq!(s.app.root, s.id("innen"));
        // was gelöscht ist, wird übersprungen
        s.app.act(&ctx, Act::Zoom(top));
        s.settle();
        std::fs::remove_dir_all(s.dir.join("gross/innen")).unwrap();
        s.key(K::F5);
        s.settle();
        press(&mut s, PointerButton::Extra1);
        assert_eq!(s.app.root, s.id("gross"));
    }

    #[test]
    fn farben_nach_alter() {
        let mut s = Stage::new("alter");
        let old = std::time::SystemTime::now() - Duration::from_secs(1000 * 86_400);
        std::fs::File::options().write(true).open(s.dir.join("gross/innen/film.mp4")).unwrap().set_modified(old).unwrap();
        s.key(K::F5);
        s.settle();
        let ctx = s.ctx.clone();
        s.app.act(&ctx, Act::Focus(Focus::Kind(0)));
        s.app.act(&ctx, Act::Aged(true));
        s.settle();
        assert_eq!(s.app.focus, Focus::All, "der Filter gehört zur anderen Ansicht");
        let d = s.app.data.clone().unwrap();
        let film = s.id("film.mp4");
        let (ages, kinds) = (d.ages(), d.sums());
        assert_eq!(ages.iter().sum::<u64>(), kinds.iter().sum::<u64>());
        assert_eq!((ages[3], ages[0]), (d.tree.weight(film), ages.iter().sum::<u64>() - d.tree.weight(film)));
        assert_eq!((s.app.color(&d, film), s.app.color(&d, s.id("ton.mp3"))), (AGES[3].1, AGES[0].1));
        s.app.turn(Tab::Files);
        s.app.act(&ctx, Act::Focus(Focus::Age(3)));
        drop(d);
        s.settle();
        assert_eq!(s.app.hits.as_ref().unwrap().ids, [film]);
    }

    /// Direkt nach „Stoppen“ hält der alte Scan den Baum noch kurz fest.
    #[test]
    fn gestoppter_scan_stoert_nicht() {
        let mut s = Stage::new("gestoppt");
        let hold = |s: &Stage| {
            let d = s.app.data.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(300));
                drop(d);
            })
        };
        let held = hold(&s);
        std::fs::write(s.dir.join("dazu.txt"), "neu").unwrap();
        s.key(K::F5);
        s.settle();
        s.id("dazu.txt");
        let t = &s.app.data.as_ref().unwrap().tree;
        assert!(t.trail.is_none() || t.method.starts_with("Änderungen"), "{}", t.method);
        held.join().unwrap();
        let (held, gone) = (hold(&s), s.id("dazu.txt"));
        s.app.forget(gone);
        assert!(!s.app.data.as_ref().unwrap().tree.exists(gone));
        held.join().unwrap();
    }

    fn texts(out: &egui::FullOutput) -> String {
        fn walk(s: &egui::Shape, all: &mut String) {
            match s {
                egui::Shape::Text(t) => *all += &format!("{}\n", t.galley.text()),
                egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, all)),
                _ => {}
            }
        }
        let mut all = String::new();
        out.shapes.iter().for_each(|s| walk(&s.shape, &mut all));
        all
    }

    /// Lange Scans: schon beim Lesen etwas sehen, vorzeitig aufhören, und nichts Falsches glauben.
    #[test]
    fn bisheriges_zeigen() {
        let mut s = Stage::new("bisher");
        let big = s.dir.join("viele");
        for i in 0..1200 {
            let x = big.join(format!("{}/{}/{i}", i % 4, i % 40));
            std::fs::create_dir_all(&x).unwrap();
            std::fs::write(x.join("datei"), vec![1u8; 5000]).unwrap();
        }
        let ctx = s.ctx.clone();
        // auf einem ausgelasteten Rechner kommt das Beenden auch mal zu spät
        for _ in 0..50 {
            s.app.act(&ctx, Act::Full(big.display().to_string()));
            let prog = s.app.run.as_ref().unwrap().prog.clone();
            assert!(s.app.run.as_ref().unwrap().other == (s.app.data.as_ref().unwrap().path != big.display().to_string()));
            while prog.done.load(Relaxed) < 100 {
                std::hint::spin_loop();
            }
            s.app.act(&ctx, Act::Enough);
            s.settle();
            if s.app.data.as_ref().unwrap().tree.missing > 0 {
                break;
            }
        }
        let d = s.app.data.clone().unwrap();
        let t = &d.tree;
        assert!(t.missing > 0 && t.partly(t.root) && s.app.before.is_none());
        let all = texts(&s.step(vec![]));
        assert!(all.contains("vorzeitig beendet") && all.contains(&format!("> {}", bytes(t.alloc(t.root)))), "{all}");
        // vor dem Löschen steht dabei, dass mehr darin liegen kann
        let half = *t.kids(t.root).iter().find(|&&k| t.partly(k)).unwrap();
        s.app.act(&ctx, Ask::one(half, false));
        s.step(vec![]);
        assert!(texts(&s.step(vec![])).contains(MORE));
        s.key(K::Escape);
        drop(d);
        // F5 holt den Rest
        s.key(K::F5);
        s.settle();
        let t = &s.app.data.as_ref().unwrap().tree;
        assert_eq!((t.missing, t.size(t.root)), (0, 6_000_000));
        assert!(!texts(&s.step(vec![])).contains("vorzeitig beendet"));

        // beim Lesen: die Anzeige mit den obersten Ordnern
        let (tx, rx) = channel();
        let prog = Arc::new(Progress::default());
        prog.tops.get_or_init(|| [("Nichts", 0), ("Musik", 7 << 20), ("Videos", 9 << 30)].map(|x| (x.0.to_string(), x.1.into())).into());
        prog.done.store(5000, Relaxed);
        s.app.run = Some(Running { path: "D:\\".into(), prog: prog.clone(), rx, since: Instant::now(), other: true });
        assert!(!texts(&s.step(vec![])).contains("wird gescannt"), "kurze Scans flackern nicht");
        s.app.run.as_mut().unwrap().since -= Duration::from_secs(3);
        let all = texts(&s.step(vec![]));
        let place = |what: &str| all.find(what).unwrap_or_else(|| panic!("{what} fehlt in {all}"));
        assert!(place("D:\\ wird gescannt") < place("Videos") && place("Videos") < place("Musik") && !all.contains("Nichts"));
        place("Bisheriges zeigen");
        assert!(!all.contains("film.mp4"), "der alte Ordner ist nicht mehr zu sehen");
        // eine Frage zum alten Stand bleibt stehen, bis sie beantwortet ist, sonst wären alle Tasten tot
        s.app.ask = Some(Ask { ids: vec![s.app.data.as_ref().unwrap().tree.kids(0)[0]], forever: false, tidy: false });
        s.step(vec![]);
        assert!(texts(&s.step(vec![])).contains("in den Papierkorb legen"));
        s.key(K::Escape);
        assert!(s.app.ask.is_none() && s.app.run.is_some());
        // gestoppt: wieder der Stand davor
        s.key(K::Escape);
        assert!(prog.stop.load(Relaxed) && texts(&s.step(vec![])).contains("viele"));
        drop(tx);
    }

    #[test]
    fn taskleiste() {
        let mut s = Stage::new("leiste");
        let look = |s: &mut Stage, focused: bool| {
            let mut raw = egui::RawInput { time: Some(s.time), ..Default::default() };
            raw.viewports.entry(egui::ViewportId::ROOT).or_default().focused = Some(focused);
            let out = s.ctx.run_ui(raw, |ui| s.app.announce(ui.ctx()));
            let all: Vec<_> = out.viewport_output.values().flat_map(|v| v.commands.clone()).collect();
            let flash = all.iter().any(|c| matches!(c, egui::ViewportCommand::RequestUserAttention(_)));
            (all.into_iter().find_map(|c| if let egui::ViewportCommand::Title(t) = c { Some(t) } else { None }), flash)
        };
        let path = s.app.data.as_ref().unwrap().path.clone();
        assert_eq!(look(&mut s, false), (Some(format!("{path} – wiz")), false));
        assert_eq!(look(&mut s, false), (None, false), "nur bei einer Änderung");
        let long = |s: &mut Stage, focused: bool| {
            let prog = Arc::new(Progress::default());
            (prog.done.store(427, Relaxed), prog.total.store(1000, Relaxed));
            s.app.run = Some(Running { path: "D:\\".into(), prog, rx: channel().1, since: Instant::now() - Duration::from_secs(9), other: true });
            assert_eq!(look(s, focused), (Some("42 % – D:\\ – wiz".into()), false));
            s.app.busy = Some(Instant::now() - Duration::from_secs(9));
            s.app.run = None;
        };
        long(&mut s, false);
        assert_eq!(look(&mut s, false), (Some(format!("{path} – wiz")), true));
        assert!(!look(&mut s, false).1, "nur einmal");
        long(&mut s, true); // wer zusieht, braucht kein Blinken
        assert!(!look(&mut s, true).1);
    }

    /// Im Explorer etwas gelöscht und zurück zu wiz: Der neue Stand ist da, ohne dass jemand F5 drückt.
    #[cfg(windows)]
    #[test]
    fn von_selbst_aktuell() {
        let mut s = Stage::set("zurueck", |d| std::fs::write(d.join("gross/weg.zip"), vec![1u8; 3 << 20]).unwrap());
        if s.app.data.as_ref().unwrap().tree.trail.is_none() {
            return; // Laufwerk ohne Änderungsjournal: Da geht es nur mit F5
        }
        let look = |s: &mut Stage, focused: bool| {
            let mut raw = egui::RawInput { time: Some(s.time), ..Default::default() };
            raw.viewports.entry(egui::ViewportId::ROOT).or_default().focused = Some(focused);
            s.ctx.run_ui(raw, |ui| s.app.returned(ui.ctx())).textures_delta.clear();
        };
        let wait = |s: &mut Stage| {
            for _ in 0..3000 {
                look(s, true);
                if s.app.quiet.is_none() {
                    return s.settle();
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("wird nicht fertig");
        };
        let long_ago = Instant::now() - Duration::from_secs(9);
        let secs = |s: &Stage| s.app.data.as_ref().unwrap().tree.secs;
        let (gone, stay, took, version) = (s.id("weg.zip"), s.id("ton.mp3"), secs(&s), s.app.version);
        look(&mut s, true);
        assert!(s.app.quiet.is_none(), "war gar nicht weg");
        s.app.pick(Some(stay));
        s.app.input = "D:\\halb getippt".into();
        std::fs::remove_file(s.dir.join("gross/weg.zip")).unwrap();
        look(&mut s, false);
        look(&mut s, true);
        assert!(s.app.quiet.is_none(), "nur kurz weg");
        s.app.away = Some(long_ago);
        look(&mut s, true);
        assert!(s.app.quiet.is_some() && s.app.run.is_none());
        wait(&mut s);
        let t = &s.app.data.as_ref().unwrap().tree;
        assert!(!t.exists(gone) && t.exists(stay) && s.app.version == version + 1);
        assert_eq!((s.app.sel, secs(&s), s.app.input.as_str()), (Some(stay), took, "D:\\halb getippt"));
        s.app.input = s.app.data.as_ref().unwrap().path.clone();
        let before = s.app.before;
        assert!(before.is_some());
        // Kleinkram ändert die Anzeige „weniger als vorher“ nicht
        std::fs::write(s.dir.join("gross/neu.txt"), b"x").unwrap();
        s.app.away = Some(long_ago);
        look(&mut s, true);
        wait(&mut s);
        assert_eq!(s.app.before, before);
        s.id("neu.txt");
        // Eine offene Frage wartet auf ihre Antwort, das Ergebnis wird verworfen und kommt später mit
        std::fs::remove_file(s.dir.join("gross/neu.txt")).unwrap();
        s.app.away = Some(long_ago);
        look(&mut s, true);
        s.key(K::Delete);
        assert!(s.app.ask.is_some());
        let version = s.app.version;
        wait(&mut s);
        assert!(s.app.ask.is_some() && s.app.version == version);
        s.key(K::Escape);
        // F5 geht vor
        s.app.away = Some(long_ago);
        look(&mut s, true);
        s.key(K::F5);
        assert!(s.app.quiet.is_none() && s.app.run.is_some());
        s.settle();
        assert!(s.app.version == version + 1 && s.app.data.as_ref().unwrap().tree.name(stay) == "ton.mp3");
    }

    /// Unten steht, was ein Fund ist, auch für alles, was darin liegt.
    #[test]
    fn was_ist_das() {
        let mut s = Stage::set("was", |d| {
            std::fs::create_dir_all(d.join("rust/target/tief")).unwrap();
            std::fs::create_dir_all(d.join("docker/overlay2/a1")).unwrap();
            for (f, n) in [("rust/Cargo.toml", 1), ("rust/target/CACHEDIR.TAG", 1), ("rust/target/tief/x.rlib", 2 << 20), ("docker/overlay2/a1/schicht", 9000)] {
                std::fs::write(d.join(f), vec![1u8; n]).unwrap();
            }
        });
        let d = s.app.data.clone().unwrap();
        for (name, group) in [("target", true), ("x.rlib", true), ("rust", false), ("film.mp4", false)] {
            assert_eq!(s.app.tidy.group(&d.tree, s.id(name)), group.then_some("Bauergebnisse in Projekten"), "{name}");
        }
        let about = |name: &str| wiz::known::about(&d.tree, s.id(name));
        assert!(about("overlay2").unwrap().starts_with("Images und Container"));
        assert!(about("schicht").unwrap().starts_with("overlay2: Images"));
        assert_eq!((about("docker"), about("film.mp4")), (None, None));
        assert!(wiz::known::itself(&d.tree, s.id("overlay2")).is_some() && wiz::known::itself(&d.tree, s.id("schicht")).is_none());
    }

    /// Jede Raste am Mausrad zählt, auch einzeln und auch, während die Karte noch gleitet.
    #[test]
    fn mausrad_auf_der_karte() {
        let mut s = Stage::new("rad");
        s.settle();
        let (top, gross, innen) = (s.app.root, s.id("gross"), s.id("innen"));
        let roll = |s: &mut Stage, lines: f32| {
            s.step(vec![Event::MouseWheel { source: egui::MouseWheelSource::Wheel, unit: egui::MouseWheelUnit::Line, delta: vec2(0.0, lines), phase: egui::TouchPhase::Move, modifiers: Modifiers::NONE }]);
        };
        let rest = |s: &mut Stage| {
            for _ in 0..12 {
                s.step(vec![]);
            }
            s.settle();
        };
        let at = s.on_map("innen");
        s.step(vec![Event::PointerMoved(at)]);
        // eine Raste, eine Ebene
        roll(&mut s, 1.0);
        rest(&mut s);
        assert_eq!(s.app.root, gross);
        let at = s.on_map("innen");
        s.step(vec![Event::PointerMoved(at)]);
        roll(&mut s, 1.0);
        rest(&mut s);
        assert_eq!(s.app.root, innen);
        // zwei schnell nacheinander: die zweite kommt an, während die Karte noch gleitet
        roll(&mut s, -1.0);
        roll(&mut s, -1.0);
        rest(&mut s);
        assert_eq!(s.app.root, top);
        // ganz oben ist Schluss, und nichts bleibt übrig
        roll(&mut s, -5.0);
        rest(&mut s);
        assert_eq!(s.app.root, top);
        let at = s.on_map("innen");
        s.step(vec![Event::PointerMoved(at)]);
        roll(&mut s, 1.0);
        rest(&mut s);
        assert_eq!(s.app.root, gross);
        // ein frei drehendes Rad fährt nicht durch alles hindurch
        roll(&mut s, -1.0);
        rest(&mut s);
        // ein Touchpad schickt kleine Stücke
        let at = s.on_map("innen");
        s.step(vec![Event::PointerMoved(at)]);
        for _ in 0..3 {
            roll(&mut s, 0.25);
        }
        rest(&mut s);
        assert_eq!(s.app.root, top);
        roll(&mut s, 0.25);
        rest(&mut s);
        assert_eq!(s.app.root, gross);
        // über der Liste rollt nur die Liste
        s.step(vec![Event::PointerMoved(pos2(200.0, 500.0))]);
        roll(&mut s, -3.0);
        rest(&mut s);
        assert_eq!(s.app.root, gross);
    }

    /// Auf kleinen Bildschirmen darf beim Start nichts hinter der Taskleiste liegen.
    #[test]
    fn fenster_passt_auf_den_bildschirm() {
        let at = |room| place(Default::default(), room);
        let big = at(Some([0.0, 0.0, 2560.0, 1392.0]));
        assert_eq!((big.inner_size, big.maximized), (Some(vec2(1440.0, 900.0)), None));
        assert_eq!(big.position, Some(pos2(552.0, 226.0)));
        // Full HD mit 150 %, 3K mit 200 %, alter Laptop
        for (w, h) in [(1280.0, 672.0), (1440.0, 852.0), (1366.0, 728.0)] {
            let v = at(Some([0.0, 0.0, w, h]));
            let size = v.inner_size.unwrap();
            assert!(v.maximized == Some(true) && size.x <= w && size.x >= SMALL.x && size.y >= SMALL.y, "{w} {h} {size}");
        }
        // Taskleiste links
        assert_eq!(at(Some([80.0, 0.0, 1840.0, 1080.0])).position, Some(pos2(272.0, 70.0)));
        assert_eq!(at(None).position, None);
        if cfg!(windows) {
            let [_, _, w, h] = sys::work_area().unwrap();
            assert!(w > 500.0 && h > 300.0, "{w} {h}");
        }
    }

    /// Was sich nicht löschen lässt, sagt im Menü auch warum. Vor bekannten Ordnern wird gewarnt.
    #[test]
    fn gesperrtes_nennt_den_grund() {
        let mut s = Stage::set("grund", |d| std::fs::create_dir_all(d.join("docker/volumes/a1")).unwrap());
        let d = s.app.data.clone().unwrap();
        let text = |out: egui::FullOutput| -> String {
            out.shapes.iter().filter_map(|x| if let egui::Shape::Text(t) = &x.shape { Some(t.galley.text().to_owned() + "\n") } else { None }).collect()
        };
        assert_eq!(fixed(&d.tree, d.tree.root), "Den gescannten Ordner selbst löscht wiz nicht");
        s.app.act(&s.ctx.clone(), Ask::one(s.id("volumes"), false));
        s.step(vec![]);
        let out = s.step(vec![]);
        assert!(text(out).contains("Daten der Container von Docker. Nicht löschen"));
        s.key(K::Escape);
        assert!(s.app.ask.is_none());
        s.app.sel = Some(d.tree.root);
        s.key(K::Delete);
        assert!(s.app.ask.is_none() && s.app.note.as_ref().unwrap().0.starts_with("Den gescannten Ordner"));
    }

    #[test]
    fn hilfe() {
        let mut s = Stage::new("hilfe");
        s.app.query = "ton".into();
        s.key(K::F1);
        assert!(s.app.help);
        s.step(vec![]);
        // alles passt in seine Zeile und auch in das kleinste Fenster
        let out = s.step(vec![]);
        let texts: Vec<_> = out.shapes.iter().filter_map(|x| if let egui::Shape::Text(t) = &x.shape { Some(t) } else { None }).collect();
        for want in ["Umschalt+Entf", "Daumentasten", EXAMPLES[7].2, "Schließen"] {
            assert!(texts.iter().any(|t| t.galley.text() == want), "{want}");
        }
        let area = s.ctx.memory(|m| m.area_rect(egui::Id::unique("hilfe"))).unwrap();
        let cut: Vec<&str> = texts.iter().filter(|t| t.galley.elided && area.contains(t.pos)).map(|t| t.galley.text()).collect();
        assert!(cut.is_empty() && area.width() < 1100.0 && area.height() < 600.0, "{cut:?} {area:?}");
        // Ein Update-Fenster, das noch wartet, sperrt die Tasten nicht
        updates::offer(&mut s.app.updates, wiz::update::Release { version: "9.9.9".into(), notes: String::new(), msi: None, sig: None });
        s.key(K::F1);
        assert!(!s.app.help);
        s.step(vec![]);
        s.key(K::F1);
        assert!(!s.app.help, "jetzt ist es zu sehen");
        s.app.updates = updates::Updater::idle();
        s.key(K::F1);
        assert!(s.app.help);
        // Tasten gelten so lange nur für die Hilfe, und Esc macht erst sie zu
        s.key(K::F5);
        assert!(s.app.run.is_none());
        s.key(K::Escape);
        assert!(!s.app.help && s.app.query == "ton");
        s.key(K::F1);
        s.key(K::F1);
        assert!(!s.app.help);
        s.key(K::F1);
        s.step(vec![]);
        s.key(K::Enter); // der Knopf ist schon gewählt
        assert!(!s.app.help && s.app.run.is_none());
    }

    /// Stürzt der Scan ab, bleibt der alte Stand stehen, und es geht weiter.
    /// „Als Pfad kopieren“ im Explorer liefert auch Dateien, mit Anführungszeichen. Gemeint ist der Ordner.
    #[test]
    fn datei_im_pfadfeld() {
        let mut s = Stage::new("datei");
        let ctx = s.ctx.clone();
        s.app.act(&ctx, Act::Scan(format!("\"{}\"", s.dir.join("gross/innen/film.mp4").display())));
        s.settle();
        let d = s.app.data.as_ref().unwrap();
        assert_eq!((&d.tree.root_path, &s.app.input), (&s.dir.join("gross/innen"), &d.path));
    }

    #[test]
    fn scan_abgestuerzt() {
        let mut s = Stage::new("absturz");
        s.app.run = Some(Running { path: "D:\\".into(), prog: Default::default(), rx: channel().1, since: Instant::now(), other: true });
        s.step(vec![]);
        assert!(s.app.run.is_none() && s.app.note.as_ref().is_some_and(|n| n.1 && n.0.contains("schiefgegangen")));
        let version = s.app.version;
        s.key(K::F5);
        s.settle();
        assert_eq!(s.app.version, version + 1);
    }

    /// Ausschneiden, im Explorer einfügen, zurück zu wiz: Der neue Stand kommt von selbst.
    #[cfg(windows)]
    #[test]
    fn ausschneiden() {
        let mut s = Stage::new("schere");
        let front = |s: &mut Stage, focused: bool| {
            let mut raw = egui::RawInput { time: Some(s.time), ..Default::default() };
            raw.viewports.entry(egui::ViewportId::ROOT).or_default().focused = Some(focused);
            s.ctx.run_ui(raw, |ui| s.app.returned(ui.ctx())).textures_delta.clear();
        };
        front(&mut s, true);
        s.step(vec![Event::Cut]);
        assert!(s.app.cut.1.is_empty(), "nichts ausgewählt");
        let klein = s.id("klein");
        s.app.pick(Some(klein));
        s.step(vec![Event::Cut]);
        let from = s.dir.join("klein");
        assert_eq!(s.app.cut.1, [from.display().to_string()]);
        assert!(s.app.ask.is_none() && from.exists());
        // noch nicht eingefügt
        front(&mut s, false);
        front(&mut s, true);
        assert!(s.app.run.is_none());
        front(&mut s, false);
        std::fs::remove_dir_all(&from).unwrap();
        assert!(s.app.run.is_none());
        front(&mut s, true);
        assert!(s.app.run.is_some() && s.app.cut.1.is_empty());
        s.settle();
        let t = &s.app.data.as_ref().unwrap().tree;
        assert!(t.kids(t.root).iter().all(|&i| t.name(i) != "klein"));
        // Umschalt+Entf kommt als dasselbe Ereignis an und bleibt eine Rückfrage
        let gross = s.id("gross");
        s.app.pick(Some(gross));
        s.step(vec![Event::ModifiersChanged(Modifiers::SHIFT), Event::Cut]);
        assert!(s.app.ask.as_ref().is_some_and(|a| a.forever) && s.app.cut.1.is_empty());
    }

    #[test]
    fn lange_pfade() {
        let ctx = egui::Context::default();
        theme::fonts(&ctx);
        ctx.run_ui(Default::default(), |ui| {
            let wide = |s: &str| fit(ui, s, font(13.0), Color32::WHITE, 9999.0).size().x;
            let cut = |s: &str, like: &str| shorten(ui, s, font(13.0), wide(like) + 1.0);
            assert_eq!(cut(r"C:\Users\ich\Videos\alt", r"C:\Users\ich\Videos\alt"), r"C:\Users\ich\Videos\alt");
            assert_eq!(cut(r"C:\Users\ich\Videos\alt", r"C:\…\Videos\alt"), r"C:\…\Videos\alt");
            assert_eq!(cut(r"C:\Users\ich\Videos\alt", "C"), r"C:\…\alt");
            assert_eq!(cut("/home/ich/Videos/alt", "/…/Videos/alt"), "/…/Videos/alt");
            assert_eq!(cut(r"\\nas\daten\Videos\alt", r"…\Videos\alt"), r"…\Videos\alt");
            for s in ["", "C:", r"C:\", "/", "nas:/", r"\\nas"] {
                assert_eq!(cut(s, ""), s);
            }
        })
        .textures_delta
        .clear();
    }

    #[test]
    fn nur_mit_der_tastatur() {
        let mut s = Stage::new("tasten");
        assert_eq!(s.app.sel, None);
        s.key(K::ArrowDown); // nichts ausgewählt: oben anfangen
        assert_eq!(s.app.sel, Some(s.app.data.as_ref().unwrap().tree.root));
        s.key(K::ArrowDown);
        assert_eq!(s.app.sel, Some(s.id("gross")));
        // einfach lostippen
        s.step(vec![Event::Text("t".into())]);
        s.step(vec![Event::Text("on".into())]);
        s.settle();
        assert_eq!((s.app.query.as_str(), s.app.tab), ("ton", Tab::Files));
        assert_eq!(s.app.hits.as_ref().unwrap().ids, vec![s.id("ton.mp3")]);
        s.key(K::Escape);
        s.ctx.memory_mut(|m| m.surrender_focus(egui::Id::unique("suche")));
        s.step(vec![Event::ModifiersChanged(Modifiers::CTRL | Modifiers::COMMAND)]);
        for (key, tab) in [(K::Num3, Tab::Types), (K::Num4, Tab::Tidy), (K::Num1, Tab::Folders), (K::Num2, Tab::Files)] {
            s.step(vec![Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::COMMAND }]);
            assert_eq!(s.app.tab, tab);
        }
        // so schnell, dass Strg im selben Bild schon wieder losgelassen ist
        let fast = |key| vec![Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::COMMAND }, Event::ModifiersChanged(Modifiers::NONE)];
        s.step(fast(K::Num1));
        assert_eq!(s.app.tab, Tab::Folders);
        s.step(fast(K::Num2));
        assert_eq!(s.app.tab, Tab::Files);
        s.step(vec![Event::ModifiersChanged(Modifiers::CTRL | Modifiers::COMMAND)]);
        // Strg+A geht auch, bevor etwas ausgewählt ist
        s.settle();
        s.app.pick(None);
        s.step(vec![Event::Key { key: K::A, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::COMMAND }]);
        let t = &s.app.data.as_ref().unwrap().tree;
        assert_eq!(s.app.picked(t).len(), t.all_files().len());
    }

    #[test]
    fn suche_filter_rescan() {
        let mut s = Stage::new("suche");
        s.ctx.memory_mut(|m| m.request_focus(egui::Id::unique("suche")));
        s.step(vec![]);
        s.step(vec![Event::Text("*.mp".into())]);
        s.step(vec![Event::Text("3".into())]);
        s.settle();
        assert!(s.app.tab == Tab::Files);
        assert_eq!(s.app.hits.as_ref().unwrap().ids, vec![s.id("ton.mp3")]);
        s.key(K::Escape);
        assert!(s.app.query.is_empty());
        // Größe und Alter
        let all = s.app.data.as_ref().unwrap().tree.all_files().len();
        for (q, n) in [("<1 Tag", all), (">1 Tag", 0), (">1 TB", 0), ("*.mp? <1 TB", 2)] {
            s.app.query = q.into();
            s.app.hits = None;
            s.settle();
            assert_eq!(s.app.hits.as_ref().unwrap().count, n, "{q}");
        }
        s.key(K::Escape);
        s.app.act(&s.ctx.clone(), Act::Focus(Focus::Kind(0)));
        s.settle();
        assert_eq!(s.app.hits.as_ref().unwrap().ids, vec![s.id("film.mp4")]);

        // F5 liest wirklich neu: neue Datei taucht auf
        std::fs::write(s.dir.join("klein/neu.zip"), vec![1u8; 500_000]).unwrap();
        s.key(K::F5);
        s.settle();
        let t = &s.app.data.as_ref().unwrap().tree;
        assert_eq!(t.dir(t.root).unwrap().files, 4);
        assert!(s.id("neu.zip") > 0);
        assert!(s.app.before.is_some());
    }

    #[test]
    fn mehrere_auswaehlen() {
        let mut s = Stage::set("mehrere", |d| std::fs::write(d.join("drei.txt"), vec![1u8; 100_000]).unwrap());
        let rows = |s: &Stage| s.app.rows.iter().flatten().map(|r| r.0).collect::<Vec<_>>();
        s.step(vec![]);
        let ctx = s.ctx.clone();
        let root = s.app.data.as_ref().unwrap().tree.root;
        let click = |s: &mut Stage, id: u32, m: Modifiers| {
            s.step(vec![Event::ModifiersChanged(m)]);
            s.app.act(&ctx, Act::Pick(id));
            s.step(vec![Event::ModifiersChanged(Modifiers::NONE)]);
        };
        let (none, ctrl, shift) = (Modifiers::NONE, Modifiers::CTRL | Modifiers::COMMAND, Modifiers::SHIFT);
        let all = rows(&s);
        assert!(all.len() > 3, "{all:?}");
        let (a, b, c) = (all[1], all[2], all[3]);
        let on = |s: &Stage| all.iter().copied().filter(|&i| s.app.is_on(i)).collect::<Vec<_>>();
        click(&mut s, a, none);
        click(&mut s, c, ctrl);
        assert_eq!(on(&s), [a, c]);
        click(&mut s, c, ctrl);
        assert_eq!(on(&s), [a]);
        click(&mut s, a, none);
        click(&mut s, c, shift);
        assert_eq!(on(&s), [a, b, c]);
        // von derselben Stelle aus neu gezogen
        click(&mut s, b, shift);
        assert_eq!(on(&s), [a, b]);
        // die Wurzel deckt alles darunter ab
        click(&mut s, root, ctrl);
        assert_eq!(s.app.picked(&s.app.data.as_ref().unwrap().tree), [root]);
        click(&mut s, b, none);
        assert_eq!(on(&s), [b]);
        s.key(K::ArrowUp);
        assert_eq!(on(&s), [a]);
        // Umschalt und Pfeile ziehen weiter, Strg+C kopiert alle Pfade
        s.step(vec![Event::ModifiersChanged(shift)]);
        s.key(K::ArrowDown);
        s.key(K::ArrowDown);
        assert_eq!(on(&s), [a, b, c]);
        s.key(K::ArrowUp);
        s.step(vec![Event::ModifiersChanged(none)]);
        assert_eq!(on(&s), [a, b]);
        let out = s.step(vec![Event::Copy]);
        let text = out.platform_output.commands.iter().find_map(|c| if let egui::OutputCommand::CopyText(t) = c { Some(t.clone()) } else { None });
        assert_eq!(text.map(|t| t.lines().count()), Some(2));
        click(&mut s, a, none);
        // Entf fragt für alle zusammen
        click(&mut s, b, ctrl);
        s.key(K::Delete);
        assert_eq!(s.app.ask.as_ref().map(|x| (x.ids.len(), x.forever, x.tidy)), Some((2, false, false)));
        s.step(vec![]);
        assert!(s.ctx.memory(|m| m.top_modal_layer().is_some()));
        let ids = s.app.ask.take().unwrap().ids;
        s.app.act(&ctx, Act::Delete(Ask { ids, forever: true, tidy: false }));
        finish_delete(&mut s);
        let t = &s.app.data.as_ref().unwrap().tree;
        // die Nummern können danach andere sein, wenn alles neu gelesen wurde
        let left: Vec<&str> = t.kids(t.root).iter().map(|&i| t.name(i)).collect();
        assert_eq!((left, s.app.more.len()), (vec!["drei.txt"], 0));
        assert_eq!(["gross", "klein", "drei.txt"].map(|n| s.dir.join(n).exists()), [false, false, true]);
    }

    /// Auch wenn alles neu gelesen wird und neue Nummern bekommt: Ausschnitt, Auswahl und offene
    /// Ordner bleiben, wo es sie noch gibt.
    #[test]
    fn ansicht_bleibt_beim_neulesen() {
        let mut s = Stage::set("ansicht", |d| {
            for i in 0..40 {
                std::fs::create_dir_all(d.join(format!("a{i:02}/b"))).unwrap();
                std::fs::write(d.join(format!("a{i:02}/b/c.bin")), vec![1; 9000]).unwrap();
            }
        });
        let (gross, innen, film, klein) = (s.id("gross"), s.id("innen"), s.id("film.mp4"), s.id("klein"));
        s.app.go(gross);
        s.app.go(innen);
        s.app.pick(Some(film));
        s.app.open.extend([gross, innen, klein]);
        s.app.more = [s.id("ton.mp3")].into();
        s.app.focus = Focus::Ext(s.app.data.as_ref().unwrap().tree.nodes[film as usize].ext() as u32);
        s.settle();
        for i in 0..40 {
            std::fs::remove_dir_all(s.dir.join(format!("a{i:02}"))).unwrap();
        }
        std::fs::remove_dir_all(s.dir.join("klein")).unwrap();
        let path = s.app.data.as_ref().unwrap().path.clone();
        s.app.act(&s.ctx.clone(), Act::Full(path));
        s.settle();
        let (now, t) = ([s.id("gross"), s.id("innen"), s.id("film.mp4"), s.id("ton.mp3")], &s.app.data.as_ref().unwrap().tree);
        assert_eq!((s.app.root, s.app.sel, s.app.more.clone()), (now[1], Some(now[2]), [now[3]].into()));
        assert_eq!(s.app.open, [t.root, now[0], now[1]].into());
        assert_eq!(s.app.trip[0], [t.root, now[0]]);
        assert!(matches!(s.app.focus, Focus::Ext(e) if t.exts[e as usize].name == "mp4"));
        for i in [t.root, now[0], now[2]] {
            assert_eq!(t.find(&t.label(i)), Some(i));
        }
        let root = t.label(t.root);
        for no in ["", "x", &format!("{root}x"), &format!("{root}{}gibt es nicht", std::path::MAIN_SEPARATOR)] {
            assert_eq!(t.find(no), None, "{no}");
        }
        // der Ordner, den die Karte zeigt, ist weg
        std::fs::remove_dir_all(s.dir.join("gross/innen")).unwrap();
        let path = s.app.data.as_ref().unwrap().path.clone();
        s.app.act(&s.ctx.clone(), Act::Full(path));
        s.settle();
        assert_eq!((s.app.root, s.app.sel, s.app.more.len()), (s.app.data.as_ref().unwrap().tree.root, Some(s.id("ton.mp3")), 0), "die andere ausgewählte gibt es noch");
    }

    /// Tasten und Menüs treffen nur, was in der Liste zu sehen ist.
    #[test]
    fn nach_dem_loeschen_die_naechste_zeile() {
        let mut s = Stage::set("naechste", |d| std::fs::create_dir(d.join("$fest")).unwrap());
        s.app.turn(Tab::Files);
        s.step(vec![]);
        let [film, ton, text] = ["film.mp4", "ton.mp3", "text.txt"].map(|n| s.id(n));
        assert_eq!(s.app.hits.as_ref().unwrap().ids, [film, ton, text]);
        s.app.pick(Some(ton));
        s.app.forget(ton);
        assert_eq!(s.app.sel, Some(text), "nicht der Ordner darüber, der steht hier nicht");
        s.step(vec![]);
        s.app.forget(text);
        assert_eq!(s.app.sel, Some(film));
        s.step(vec![]);
        s.app.forget(film);
        assert_eq!(s.app.sel, None);

        // Geschütztes fällt gleich aus der Frage heraus, nicht erst stillschweigend beim Löschen
        if cfg!(windows) {
            let (fest, gross, klein, ctx) = (s.id("$fest"), s.id("gross"), s.id("klein"), s.ctx.clone());
            s.app.act(&ctx, Act::Ask(Ask { ids: vec![fest, gross, klein], forever: false, tidy: false }));
            assert_eq!(s.app.ask.as_ref().unwrap().ids, [gross, klein]);
            s.step(vec![]);
            assert!(texts(&s.step(vec![])).contains("$fest ist geschützt und bleibt."));
            s.app.ask = None;
            s.app.act(&ctx, Act::Ask(Ask { ids: vec![fest], forever: false, tidy: false }));
            assert!(s.app.ask.is_none() && s.app.note.as_ref().unwrap().0.starts_with("Geschützt"));
        }
    }

    /// Vor dem Löschen: Heikles wird auch unter mehreren genannt, und solange unklar ist, ob der Papierkorb reicht,
    /// geht nichts hinein.
    #[test]
    fn erst_wissen_dann_loeschen() {
        let mut s = Stage::set("heikel", |d| {
            for p in ["docker/volumes/a", "docker/overlay2/b"] {
                std::fs::create_dir_all(d.join(p)).unwrap();
            }
        });
        let ctx = s.ctx.clone();
        let mut ids = vec![s.id("gross"), s.id("volumes")];
        s.app.act(&ctx, Act::Ask(Ask { ids: ids.clone(), forever: false, tidy: false }));
        s.step(vec![]);
        assert!(texts(&s.step(vec![])).contains("Daten der Container von Docker. Nicht löschen"));
        ids.push(s.id("overlay2"));
        s.app.act(&ctx, Act::Ask(Ask { ids: ids.clone(), forever: false, tidy: false }));
        assert!(s.app.wary.ends_with("Dazu noch 1 mit so einem Hinweis"), "{}", s.app.wary);
        s.app.act(&ctx, Ask::one(ids[0], false));
        assert_eq!(s.app.wary, "");

        assert!(!s.app.bin_unknown(&ctx), "nicht gefragt");
        s.app.asking = Some(Instant::now());
        assert!(s.app.bin_unknown(&ctx));
        s.app.asking = Instant::now().checked_sub(Duration::from_secs(4));
        assert!(!s.app.bin_unknown(&ctx), "nicht ewig warten");
        s.app.asking = Some(Instant::now());
        s.app.room.set(None).unwrap();
        assert!(!s.app.bin_unknown(&ctx));
    }

    /// Ein offenes Menü gehört zu seiner Zeile. Rückt etwas anderes dorthin, geht es zu, und Esc gilt ihm allein.
    #[test]
    fn menue_und_neuer_stand() {
        let mut s = Stage::new("menue");
        s.app.ctx.set(s.ctx.clone()).unwrap();
        let menu = |s: &mut Stage| {
            s.time += 2.0;
            let pos = s.on_map("ton.mp3");
            s.step(vec![Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                s.step(vec![Event::PointerButton { pos, button: PointerButton::Secondary, pressed, modifiers: Modifiers::NONE }]);
            }
            s.step(vec![]);
            assert!(egui::Popup::is_any_open(&s.ctx));
        };
        menu(&mut s);
        s.app.query = "ton".into();
        s.key(K::Escape);
        assert!(!egui::Popup::is_any_open(&s.ctx) && s.app.query == "ton");
        s.key(K::Escape);
        assert!(s.app.query.is_empty());
        s.settle();
        menu(&mut s);
        let film = s.id("film.mp4");
        s.app.forget(film);
        s.step(vec![]);
        assert!(!egui::Popup::is_any_open(&s.ctx));
    }

    /// Nach dem Rescan darf eine freie Nummer nicht an der Auswahl hängen bleiben.
    #[test]
    fn auswahl_zeigt_nie_auf_etwas_anderes() {
        let mut s = Stage::set("nummern", |d| {
            for i in 0..20 {
                std::fs::write(d.join(format!("alt{i:02}.txt")), vec![1; 5000 + i]).unwrap();
            }
        });
        let ids: Vec<u32> = (0..20).map(|i| s.id(&format!("alt{i:02}.txt"))).collect();
        s.app.pick(Some(ids[0]));
        s.app.more = ids[1..15].iter().copied().collect();
        // 0 bis 9 verschwinden, dafür kommen neue dazu und bekommen ihre Nummern
        for i in 0..10 {
            std::fs::remove_file(s.dir.join(format!("alt{i:02}.txt"))).unwrap();
            std::fs::write(s.dir.join(format!("neu{i:02}.txt")), "wichtig").unwrap();
        }
        s.key(K::F5);
        s.settle();
        let t = &s.app.data.as_ref().unwrap().tree;
        let mut names: Vec<&str> = s.app.picked(t).iter().map(|&i| t.name(i)).collect();
        names.sort();
        let left: Vec<String> = (10..15).map(|i| format!("alt{i}.txt")).collect();
        assert_eq!(names, left);
        // wo Windows ein Änderungsjournal führt, muss es auch darüber gegangen sein
        assert!(t.trail.is_none() || t.follows);
        // zugeklappt oder in einem anderen Reiter ist nichts mehr heimlich ausgewählt
        let (dir, one, two) = (s.id("gross"), s.id("film.mp4"), s.id("ton.mp3"));
        s.app.pick(Some(one));
        s.app.more = [two].into();
        s.app.open.insert(dir);
        let ctx = s.ctx.clone();
        s.app.act(&ctx, Act::Toggle(dir));
        assert_eq!((s.app.sel, s.app.more.len()), (Some(dir), 0));
        s.app.more = [two].into();
        s.app.turn(Tab::Files);
        assert_eq!((s.app.sel, s.app.more.len()), (Some(dir), 0));
    }

    #[test]
    fn spaltenkopf_sortiert() {
        let mut s = Stage::new("sortieren");
        std::fs::write(s.dir.join("Äpfel.txt"), "x").unwrap();
        std::fs::File::options().append(true).open(s.dir.join("gross/ton.mp3")).unwrap().set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000)).unwrap();
        s.key(K::F5);
        s.settle();
        let head = |s: &mut Stage, name: &str| {
            s.time += 2.0;
            let at = s.ctx.read_response(egui::Id::unique("kopf").with(name)).unwrap_or_else(|| panic!("{name} fehlt")).rect.center();
            s.click(at, 1);
            s.step(vec![]);
        };
        let rows = |s: &Stage| -> Vec<String> {
            let t = &s.app.data.as_ref().unwrap().tree;
            s.app.rows.as_ref().unwrap()[1..].iter().map(|r| t.name(r.0).to_owned()).collect()
        };
        assert_eq!(rows(&s), ["gross", "klein", "Äpfel.txt"]);
        head(&mut s, "Größe");
        assert_eq!(rows(&s), ["Äpfel.txt", "klein", "gross"]);
        head(&mut s, "Name");
        assert_eq!(rows(&s), ["gross", "klein", "Äpfel.txt"]);
        head(&mut s, "Dateien");
        assert_eq!(rows(&s), ["gross", "klein", "Äpfel.txt"]);
        head(&mut s, "Dateien");
        assert_eq!(rows(&s), ["Äpfel.txt", "klein", "gross"]);

        let files = |s: &Stage| -> Vec<String> {
            let t = &s.app.data.as_ref().unwrap().tree;
            s.app.hits.as_ref().unwrap().ids.iter().map(|&i| t.name(i).to_owned()).collect()
        };
        s.app.tab = Tab::Files;
        s.settle();
        assert_eq!(files(&s)[0], "film.mp4");
        head(&mut s, "Name");
        assert_eq!(files(&s), ["film.mp4", "text.txt", "ton.mp3", "Äpfel.txt"]);
        head(&mut s, "Geändert");
        assert_eq!(files(&s)[3], "ton.mp3");
        head(&mut s, "Geändert");
        assert_eq!(files(&s)[0], "ton.mp3");

        s.app.tab = Tab::Types;
        s.settle();
        head(&mut s, "Name");
        let d = s.app.data.clone().unwrap();
        assert_eq!(s.app.exts.as_ref().unwrap().iter().map(|x| d.tree.exts[x.0 as usize].name.as_str()).collect::<Vec<_>>(), ["mp3", "mp4", "txt"]);
        // mit den Pfeiltasten hindurch, Eingabe listet die Dateien auf
        let ext = |s: &Stage| if let Focus::Ext(i) = s.app.focus { d.tree.exts[i as usize].name.clone() } else { "-".into() };
        assert_eq!(ext(&s), "-");
        for (key, want) in [(K::ArrowDown, "mp3"), (K::ArrowDown, "mp4"), (K::End, "txt"), (K::ArrowDown, "txt"), (K::ArrowUp, "mp4")] {
            s.key(key);
            assert_eq!(ext(&s), want);
        }
        s.key(K::Enter);
        s.settle();
        assert_eq!((s.app.tab, files(&s)), (Tab::Files, vec!["film.mp4".to_owned()]));
        // Doppelklick ebenso, auch wenn die Endung schon hervorgehoben war
        s.app.tab = Tab::Types;
        s.settle();
        let out = s.step(vec![]);
        let at = out.shapes.iter().find_map(|c| if let egui::Shape::Text(x) = &c.shape { (x.galley.text() == ".mp4").then(|| x.visual_bounding_rect().center()) } else { None }).unwrap();
        s.click(at, 2);
        s.settle();
        assert_eq!((s.app.tab, files(&s)), (Tab::Files, vec!["film.mp4".to_owned()]));
    }

    /// Listen nur für den Ordner, den die Karte zeigt.
    #[test]
    fn groesste_dateien_in_einem_ordner() {
        let mut s = Stage::new("darin");
        let ctx = s.ctx.clone();
        let names = |s: &Stage| -> Vec<String> {
            let t = &s.app.data.as_ref().unwrap().tree;
            s.app.hits.as_ref().unwrap().ids.iter().map(|&i| t.name(i).to_owned()).collect()
        };
        let dir = s.id("gross");
        s.app.query = "txt".into();
        s.app.act(&ctx, Act::Largest(dir));
        s.settle();
        assert_eq!((s.app.root, s.app.tab, s.app.query.as_str()), (dir, Tab::Files, ""));
        assert_eq!(names(&s), ["film.mp4", "ton.mp3"]);
        s.app.tab = Tab::Types;
        s.step(vec![]);
        let t = &s.app.data.as_ref().unwrap().tree;
        let list = s.app.exts.clone().unwrap();
        assert_eq!(list.iter().map(|x| (t.exts[x.0 as usize].name.as_str(), x.1, x.2)).collect::<Vec<_>>(), [("mp4", t.weight(s.id("film.mp4")), 1), ("mp3", t.weight(s.id("ton.mp3")), 1)]);
        // wieder heraus: alles
        s.app.act(&ctx, Act::Zoom(s.app.data.as_ref().unwrap().tree.root));
        s.app.tab = Tab::Files;
        s.settle();
        assert!(names(&s).len() > 2);
        // hinein, das Häkchen gilt noch
        s.app.act(&ctx, Act::Zoom(dir));
        s.settle();
        assert_eq!(names(&s).len(), 2);
        s.app.within = false;
        s.app.recount();
        s.step(vec![]);
        assert!(names(&s).len() > 2);
    }

    /// Eine Notiz im Papierkorb, wie Windows sie schreibt.
    #[cfg(windows)]
    fn note(path: &str) -> Vec<u8> {
        let wide: Vec<u8> = path.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
        [2u64.to_le_bytes().to_vec(), vec![0; 16], (path.encode_utf16().count() as u32 + 1).to_le_bytes().to_vec(), wide].concat()
    }

    /// Mit nachgebautem Papierkorb neben den Testdateien.
    #[test]
    #[cfg(windows)]
    fn rueckgaengig_und_wiederherstellen() {
        let mut s = Stage::set("strgz", |_| ());
        let since = SystemTime::now();
        let bin = s.dir.join("$Recycle.Bin").join("S-1-5-21");
        std::fs::create_dir_all(&bin).unwrap();
        let at = |s: &Stage, p: &str| s.dir.join(p).display().to_string().replace('/', "\\");
        let wait = |s: &mut Stage| {
            while s.app.moving() {
                s.step(vec![]);
                std::thread::sleep(Duration::from_millis(5));
            }
            s.settle();
        };
        let undo = |s: &mut Stage| {
            s.step(vec![Event::ModifiersChanged(Modifiers::CTRL | Modifiers::COMMAND)]);
            s.key(K::Z);
            s.step(vec![Event::ModifiersChanged(Modifiers::NONE)]);
        };
        undo(&mut s);
        assert!(!s.app.moving() && s.app.note.as_ref().unwrap().0.contains("noch nichts"));
        // so, als hätte wiz die beiden gerade in den Papierkorb gelegt
        for (id, p) in [("TON.mp3", "gross/ton.mp3"), ("TEXT.txt", "klein/text.txt")] {
            std::fs::rename(s.dir.join(p), bin.join(format!("$R{id}"))).unwrap();
            std::fs::write(bin.join(format!("$I{id}")), note(&at(&s, p))).unwrap();
            let paths = vec![at(&s, p)];
            s.app.gone.push(Gone { paths, since, until: SystemTime::now(), name: id.into() });
        }
        s.app.reload();
        s.settle();
        let t = &s.app.data.as_ref().unwrap().tree;
        assert!(!(0..t.nodes.len() as u32).any(|i| t.exists(i) && t.name(i) == "ton.mp3"));
        // Strg+Z holt das zuletzt Gelöschte
        undo(&mut s);
        wait(&mut s);
        assert_eq!(s.app.note.as_ref().unwrap().0, "TEXT.txt wieder am alten Ort");
        assert!(s.dir.join("klein/text.txt").exists() && !s.dir.join("gross/ton.mp3").exists() && s.app.gone.len() == 1);
        assert_eq!(s.app.sel, Some(s.id("text.txt")));
        // der Knopf neben der Meldung das andere
        s.app.say("ton.mp3 liegt im Papierkorb", false);
        s.app.note.as_mut().unwrap().3 = true;
        s.step(vec![]);
        s.click(pos2(1440.0 - 8.0 - 50.0, 900.0 - 16.0), 1);
        wait(&mut s);
        assert!(s.dir.join("gross/ton.mp3").exists() && s.app.gone.is_empty());
        // liegt dort inzwischen etwas anderes, bleibt es dabei, und ein zweiter Versuch ist möglich.
        // Ein laufender Scan hält nicht auf
        std::fs::write(bin.join("$RNEU.mp3"), "alt").unwrap();
        std::fs::write(bin.join("$INEU.mp3"), note(&at(&s, "gross/ton.mp3"))).unwrap();
        let paths = vec![at(&s, "gross/ton.mp3")];
        s.app.gone.push(Gone { paths, since, until: SystemTime::now(), name: "ton.mp3".into() });
        for left in [1, 0] {
            s.app.reload();
            assert!(s.app.run.is_some());
            s.app.act(&s.ctx.clone(), Act::Undo);
            assert!(s.app.run.is_none() && s.app.moving());
            wait(&mut s);
            assert_eq!(s.app.gone.len(), left, "{:?}", s.app.note);
            assert_eq!(std::fs::metadata(s.dir.join("gross/ton.mp3")).unwrap().len() == 3, left == 0);
            if left == 1 {
                std::fs::remove_file(s.dir.join("gross/ton.mp3")).unwrap();
            }
        }
        // aus dem Menü, für alles im Papierkorb
        std::fs::rename(s.dir.join("gross"), bin.join("$RGROSS")).unwrap();
        std::fs::write(bin.join("$IGROSS"), note(&at(&s, "gross"))).unwrap();
        s.app.reload();
        s.settle();
        let ids = vec![s.id("$RGROSS")];
        s.app.act(&s.ctx.clone(), Act::Restore(ids));
        wait(&mut s);
        assert!(s.dir.join("gross/innen/film.mp4").exists() && s.app.note.as_ref().unwrap().0.ends_with("gross wieder am alten Ort"));
        assert!(std::fs::read_dir(&bin).unwrap().next().is_none());
    }

    /// Gelöschtes heißt überall so wie früher.
    #[test]
    #[cfg(windows)]
    fn namen_im_papierkorb() {
        let s = Stage::set("altename", |d| {
            let bin = d.join("$Recycle.Bin/S-1-5-21");
            std::fs::create_dir_all(bin.join("$RORDNER")).unwrap();
            for (name, was) in [("FILM.mp4", "D:\\Urlaub\\Strand.mp4"), ("ORDNER", "D:\\Alte Bilder")] {
                std::fs::write(bin.join(format!("$I{name}")), note(was)).unwrap();
            }
            for name in ["$RFILM.mp4", "$ROHNE.txt", "$RORDNER/$Rest.txt"] {
                std::fs::write(bin.join(name), vec![1; 9_000_000]).unwrap();
            }
        });
        let t = &s.app.data.as_ref().unwrap().tree;
        for (name, want) in [("$RFILM.mp4", "Strand.mp4"), ("$RORDNER", "Alte Bilder"), ("$ROHNE.txt", "$ROHNE.txt"), ("$Rest.txt", "$Rest.txt"), ("$Recycle.Bin", "$Recycle.Bin"), ("film.mp4", "film.mp4")] {
            assert_eq!(s.app.title(t, s.id(name)), want);
        }
        let labels: Vec<&str> = s.app.map.as_ref().unwrap().labels.iter().map(|l| l.name.as_str()).collect();
        assert!(labels.contains(&"Strand.mp4") && labels.contains(&"Alte Bilder"), "{labels:?}");
    }

    #[test]
    fn beispiele_im_suchfeld() {
        let everything = Wanted::default();
        for (_, _, q) in EXAMPLES {
            let w = Wanted::read(q, 2_000_000_000);
            assert!((w.min, w.max, w.since, w.until, w.dirs) != (everything.min, everything.max, everything.since, everything.until, false), "{q}");
        }
        let mut s = Stage::new("beispiele");
        let arrow = egui::Id::unique("suche").with("beispiele");
        let at = s.ctx.read_response(arrow).unwrap().rect.center();
        s.click(at, 1);
        s.settle();
        let list = s.ctx.memory(|m| m.area_rect(arrow.with("popup"))).unwrap();
        assert!(list.width() > 200.0 && Rect::from_min_size(Pos2::ZERO, vec2(1440.0, 900.0)).contains_rect(list), "{list:?}");
        // die letzte Zeile
        s.click(list.center_bottom() - vec2(0.0, 16.0), 1);
        s.settle();
        assert_eq!((s.app.query.as_str(), s.app.tab), (EXAMPLES[EXAMPLES.len() - 1].2, Tab::Files));
        assert_eq!(s.app.hits.as_ref().unwrap().count, 0);
    }

    /// Viele Laufwerke im kleinsten Fenster: eine Liste statt Knöpfe, damit das Pfadfeld lesbar bleibt.
    #[test]
    fn laufwerke_als_liste() {
        let mut s = Stage::new("laufwerke");
        let field = |s: &Stage| s.ctx.read_response(egui::Id::unique("ziel")).unwrap().rect.width();
        for n in 0..11 {
            let root = s.dir.join(if n == 10 { "gross" } else { "klein" }).display().to_string();
            s.app.drives.push(DriveInfo { root, name: format!("{}:", (b'C' + n) as char), label: "Daten".into(), fs: "NTFS".into(), total: 9 << 30, free: 4 << 30 });
        }
        let shown = |out: &egui::FullOutput| out.shapes.iter().filter(|x| matches!(&x.shape, egui::Shape::Text(t) if t.galley.text().len() == 2 && t.galley.text().ends_with(':'))).count();
        s.step(vec![]);
        assert_eq!(shown(&s.step(vec![])), 11);
        s.size = vec2(960.0, 600.0);
        s.step(vec![]);
        let out = s.step(vec![]);
        assert_eq!(shown(&out), 0);
        assert!(field(&s) > 200.0, "{}", field(&s));
        let at = out.shapes.iter().find_map(|x| match &x.shape {
            egui::Shape::Text(t) if t.galley.text() == "Laufwerke" => Some(t.pos + t.galley.size() / 2.0),
            _ => None,
        });
        s.click(at.unwrap(), 1);
        s.step(vec![]);
        let list = s.step(vec![]);
        let last = list.shapes.iter().find_map(|x| match &x.shape {
            egui::Shape::Text(t) if t.galley.text() == "M:  Daten" => Some(t.pos + t.galley.size() / 2.0),
            _ => None,
        });
        s.click(last.expect("steht in der Liste"), 1);
        s.settle();
        assert_eq!(s.app.data.as_ref().unwrap().path, s.dir.join("gross").display().to_string());
        let out = s.step(vec![]);
        assert!(texts(&out).lines().any(|l| l == "M:"), "zeigt das gewählte Laufwerk: {}", texts(&out));
    }

    /// Alles größer gestellt, im kleinsten Fenster: In der Kopfzeile liegt trotzdem nichts übereinander.
    #[test]
    fn groesser_im_kleinsten_fenster() {
        let mut s = Stage::new("lupe");
        let place = |out: &egui::FullOutput, name: &str| {
            let hit = |x: &egui::epaint::ClippedShape| match &x.shape {
                egui::Shape::Text(t) if t.galley.text() == name => Some(Rect::from_min_size(t.pos, t.galley.size())),
                _ => None,
            };
            out.shapes.iter().find_map(hit).unwrap_or_else(|| panic!("{name} fehlt"))
        };
        for name in ["C:", "D:"] {
            let root = if name == "C:" { s.dir.ancestors().last().unwrap().display().to_string() } else { format!("{name}\\") };
            s.app.drives = vec![DriveInfo { root, name: name.into(), label: "Daten".into(), fs: "NTFS".into(), total: 9 << 30, free: 4 << 30 }; if name == "C:" { 1 } else { 11 }];
            for w in [680.0, 700.0, 740.0, 780.0, 860.0, 960.0] {
                s.size = vec2(w, 424.0);
                s.step(vec![]);
                let out = s.step(vec![]);
                // rechts vom Knopf „Dateigröße“: Updates, Farben und Hilfe, je 28 breit
                let (last, help) = (place(&out, "Dateigröße").max.x + 10.0, place(&out, "?").center().x - 14.0 - 2.0 * 30.0);
                assert!(last <= help, "{name} {w}: {last} > {help}");
            }
        }
        // Hilfe, Rückfrage und Update-Fenster ganz im Bild, samt der Knöpfe unten
        s.size = LEAST;
        let inside = |s: &mut Stage, names: &[&str]| {
            for _ in 0..3 {
                s.step(vec![]);
            }
            let out = s.step(vec![]);
            for name in names {
                let r = place(&out, name);
                assert!(Rect::from_min_size(Pos2::ZERO, LEAST).contains_rect(r), "{name} {r}");
            }
        };
        s.key(K::F1);
        inside(&mut s, &[concat!("Hilfe zu wiz ", env!("CARGO_PKG_VERSION")), "Schließen"]);
        s.key(K::Escape);
        s.app.sel = Some(s.id("ton.mp3"));
        s.key(K::Delete);
        inside(&mut s, &["Datei in den Papierkorb legen", "Abbrechen"]);
        s.key(K::Escape);
        updates::offer(&mut s.app.updates, wiz::update::Release { version: "9.9.9".into(), notes: "- neu\n".repeat(40), msi: None, sig: None });
        inside(&mut s, &["Neue Version von wiz", "Später"]);
        s.app.updates = updates::Updater::idle();
        // weiter lässt es sich nicht vergrößern
        s.size = SMALL;
        s.step(vec![]);
        s.ctx.set_zoom_factor(3.0);
        for _ in 0..4 {
            s.step(vec![]);
            s.size = SMALL / s.ctx.zoom_factor();
        }
        assert!((SMALL.x / s.ctx.zoom_factor() - LEAST.x).abs() < 1.0, "{}", s.ctx.zoom_factor());
        s.ctx.set_zoom_factor(1.0);
        s.step(vec![]);
        s.size = vec2(2560.0, 1400.0);
        s.step(vec![]);
        s.ctx.set_zoom_factor(2.0);
        s.step(vec![]);
        s.size /= 2.0;
        for _ in 0..3 {
            s.step(vec![]);
        }
        assert_eq!(s.ctx.zoom_factor(), 2.0, "auf einem großen Bildschirm geht mehr");
    }

    /// Bleibt für die Karte kein Platz, gibt es ein winziges Bild und kein riesiges.
    #[test]
    fn fenster_ohne_platz() {
        let mut s = Stage::new("winzig");
        let sizes = [900.0, 320.0, 120.0, 60.0, 20.0, 1.0, 0.0];
        for (w, h) in sizes.iter().flat_map(|&w| sizes.map(|h| (w, h))) {
            s.size = vec2(w, h);
            for _ in 0..2 {
                s.step(vec![]);
            }
            let [x, y] = s.app.map.as_ref().map_or([1, 1], |m| m.key.px);
            assert!(x <= 2048 && y <= 2048, "{w} x {h}: Bild {x} x {y}");
        }
        s.size = vec2(1440.0, 900.0);
        s.step(vec![]);
        s.step(vec![]);
        assert!(s.app.map.as_ref().unwrap().key.px[0] > 400);
    }

    /// Neuer Pfad im Feld: Eingabe und der Knopf daneben scannen ihn, F5 bleibt beim gezeigten Ordner.
    #[test]
    fn knopf_neben_dem_pfadfeld() {
        let mut s = Stage::new("pfadknopf");
        let button = |s: &mut Stage, name: &str| {
            let out = s.step(vec![]);
            out.shapes.iter().find_map(|x| match &x.shape {
                egui::Shape::Text(t) if t.galley.text() == name => Some(t.pos + t.galley.size() / 2.0),
                _ => None,
            })
        };
        assert!(button(&mut s, "Neu scannen").is_some());
        // Strg+L springt ins Feld und wählt alles aus
        let strg = Modifiers { ctrl: true, command: true, ..Default::default() };
        s.step(vec![Event::Key { key: K::L, physical_key: None, pressed: true, repeat: false, modifiers: strg }]);
        let inner = s.dir.join("gross").display().to_string();
        s.step(vec![Event::Text(inner.clone())]);
        assert_eq!(s.app.input, inner);
        assert!(s.app.query.is_empty());
        let at = button(&mut s, "Scannen").expect("Knopf meint den neuen Pfad");
        s.click(at, 1);
        s.settle();
        assert_eq!(s.app.data.as_ref().unwrap().path, inner);
        assert!(button(&mut s, "Neu scannen").is_some());
        // Strg+F ersetzt die alte Suche
        s.app.query = "alt".into();
        s.step(vec![Event::Key { key: K::F, physical_key: None, pressed: true, repeat: false, modifiers: strg }]);
        s.step(vec![Event::Text("ton".into())]);
        assert_eq!(s.app.query, "ton");
        s.app.input = "D:\\gibt es nicht".into();
        s.key(K::F5);
        s.settle();
        assert_eq!(s.app.data.as_ref().unwrap().path, inner);
    }

    #[test]
    fn scan_stoppen() {
        let mut s = Stage::new("stoppen");
        let (version, here) = (s.app.version, s.app.input.clone());
        let big = if cfg!(windows) { r"C:\Windows" } else { "/usr" };
        s.app.act(&s.ctx.clone(), Act::Scan(big.into()));
        let prog = s.app.run.as_ref().unwrap().prog.clone();
        s.key(K::Escape);
        assert!(s.app.run.is_none() && prog.stop.load(Relaxed));
        s.settle();
        // der alte Stand bleibt, und der nächste Scan läuft ganz normal
        assert_eq!((s.app.version, &s.app.input), (version, &here));
        s.key(K::F5);
        s.settle();
        assert_eq!(s.app.version, version + 1);

        // gleich nach dem Start gibt es noch nichts zu zeigen
        let run = start(big, Metric::Alloc, None, Arc::new(OnceLock::new()));
        let prog = run.prog.clone();
        s.app = App::blank(Arc::new(OnceLock::new()), theme::DARK, true, big.into(), run, channel().1);
        s.step(vec![]);
        s.key(K::Escape);
        s.settle();
        assert!(s.app.halted && s.app.data.is_none());
        std::thread::sleep(std::time::Duration::from_millis(300));
        let n = prog.done.load(Relaxed);
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert_eq!(prog.done.load(Relaxed), n, "im Hintergrund wird weitergelesen");
    }

    #[test]
    fn loeschen_fragt_erst_und_rechnet_um() {
        let mut s = Stage::new("loeschen");
        let gross = s.id("gross");
        s.app.sel = Some(gross);
        s.key(K::Delete);
        assert_eq!(s.app.ask, Some(Ask { ids: vec![gross], forever: false, tidy: false }));
        s.key(K::Escape);
        assert_eq!(s.app.ask, None);
        assert!(s.dir.join("gross").exists());
        // nur der Baum, der Papierkorb bleibt im Test außen vor
        s.app.forget(gross);
        s.settle();
        let t = &s.app.data.as_ref().unwrap().tree;
        assert_eq!((t.dir(t.root).unwrap().files, s.app.sel), (1, Some(t.root)));
        // die Wurzel selbst lässt sich nicht löschen
        s.key(K::Delete);
        assert_eq!(s.app.ask, None);
    }

    /// Löschen und danach wieder Ruhe abwarten.
    pub fn finish_delete(s: &mut Stage) {
        for _ in 0..3000 {
            s.step(vec![]);
            if s.app.bin.is_none() {
                return s.settle();
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("Löschen wird nicht fertig");
    }

    #[test]
    fn endgueltig_loeschen_mit_umschalt_entf() {
        let mut s = Stage::new("endgueltig");
        let gross = s.id("gross");
        s.app.sel = Some(gross);
        // Strg+X darf nichts auslösen, Umschalt+Entf kommt als dasselbe Ereignis an
        s.step(vec![Event::ModifiersChanged(Modifiers::COMMAND), Event::Cut]);
        assert_eq!(s.app.ask, None);
        s.step(vec![Event::ModifiersChanged(Modifiers::SHIFT), Event::Cut]);
        assert_eq!(s.app.ask, Some(Ask { ids: vec![gross], forever: true, tidy: false }));
        s.step(vec![Event::ModifiersChanged(Modifiers::NONE)]);
        s.key(K::Enter); // der Fokus liegt auf Abbrechen
        assert_eq!(s.app.ask, None);
        assert!(s.dir.join("gross").exists());

        s.app.act(&s.ctx.clone(), Act::Delete(Ask { ids: vec![gross], forever: true, tidy: false }));
        finish_delete(&mut s);
        assert!(!s.dir.join("gross").exists() && s.dir.join("klein/text.txt").exists());
        let t = &s.app.data.as_ref().unwrap().tree;
        assert_eq!(t.dir(t.root).unwrap().files, 1);
    }

    #[test]
    fn plugin_fenster_auch_ohne_scan() {
        let mut s = Stage::new("plugin");
        for leer in [false, true] {
            if leer {
                s.app.data = None;
            }
            s.app.plugin = Some("C:\\Plugin".into());
            s.step(vec![]);
            s.step(vec![]);
            assert!(s.app.plugin.is_some());
            s.key(K::Escape); // schließt nur, was auch zu sehen ist
            assert!(s.app.plugin.is_none(), "leer: {leer}");
        }
    }

    #[test]
    fn update_fenster_wartet_auf_den_scan() {
        let mut s = Stage::new("update");
        let r = wiz::update::Release { version: "9.9.9".into(), notes: "- neu".into(), msi: None, sig: None };
        updates::offer(&mut s.app.updates, r);
        // während eines Scans bleibt es zu
        let big = if cfg!(windows) { r"C:\Windows" } else { "/usr" };
        s.app.act(&s.ctx.clone(), Act::Scan(big.into()));
        s.step(vec![]);
        assert!(s.ctx.read_response(egui::Id::unique("neu")).is_none() && !s.ctx.memory(|m| m.top_modal_layer().is_some()));
        s.key(K::Escape);
        assert!(s.app.run.is_none(), "Esc stoppt den Scan, auch wenn das Fenster schon wartet");
        s.settle();
        s.step(vec![]);
        s.step(vec![]);
        assert!(s.ctx.memory(|m| m.top_modal_layer().is_some()), "nach dem Scan kommt das Fenster");
        assert!(updates::has_offer(&s.app.updates));
        s.key(K::Escape); // heißt „Später“
        assert!(!updates::has_offer(&s.app.updates));
    }

    /// Wo es keinen Papierkorb gibt, bleibt es liegen. Endgültig geht es nur nach einer neuen Frage.
    #[test]
    fn ohne_papierkorb_neu_fragen() {
        let mut s = Stage::new("ohnekorb");
        let id = s.id("gross");
        let target = Target { path: s.dir.join("gross").display().to_string(), files: 2, size: 1_200_000, inside: false, proof: None, note: None };
        let wish = |s: &Stage, list: Vec<Target>| Wish { ids: vec![id; list.len()], version: s.app.version, list, name: "gross".into(), dir: true, files: 2, size: 1_200_000, forever: false, tidy: false };
        let why = format!("{}, an diesem Ort gibt es keinen", remove::NO_BIN);
        let no = || Report { res: Err(Trouble { why: why.clone(), left: 1, ..Default::default() }), kept: 0, gone: 0, unfit: vec![], lost: 0, away: false };
        let w = wish(&s, vec![target.clone()]);
        s.app.removed(w, no(), 0);
        s.step(vec![]);
        let out = s.step(vec![]);
        let said = texts(&out);
        assert!(said.contains("Das geht nicht in den Papierkorb, an diesem Ort gibt es keinen. Es liegt noch an seinem Platz."), "{said}");
        assert!(!said.contains("Nochmal versuchen"));
        let at = out.shapes.iter().find_map(|x| match &x.shape {
            egui::Shape::Text(t) if t.galley.text() == "Endgültig löschen …" => Some(t.pos + t.galley.size() / 2.0),
            _ => None,
        });
        s.click(at.expect("Knopf fehlt"), 1);
        assert!(s.app.stuck.is_none() && s.app.ask.as_ref().is_some_and(|a| a.forever && a.ids == [id]));
        assert!(s.dir.join("gross").exists(), "noch ist nichts gelöscht");
        s.key(K::Escape);
        assert!(s.app.ask.is_none());
        // schon vorher bekannt: im Netz, zu groß, und wenn dafür Altes hinausfliegt
        let size = |id: u32| { let t = &s.app.data.as_ref().unwrap().tree; t.alloc(id).max(t.size(id)) };
        let (both, small, size) = (vec![id, s.id("klein")], size(s.id("klein")), size(id));
        for ids in [vec![id], both.clone()] {
            for (room, want, button) in [(None, "", true), (Some((0, 0)), "gibt es keinen Papierkorb", false), (Some((small, 0)), "fasst hier höchstens", false), (Some((size * 3, size * 2 + 1)), "das Älteste", true), (Some((size * 9, size)), "", true)] {
                s.app.act(&s.ctx.clone(), Act::Ask(Ask { ids: ids.clone(), forever: false, tidy: false }));
                if let Some(x) = room {
                    s.app.room.set(Some(x)).unwrap();
                }
                s.step(vec![]);
                let said = texts(&s.step(vec![]));
                assert!(said.contains(want) && said.contains("Endgültig löschen"), "{room:?}: {said}");
                assert_eq!(said.contains("\nIn den Papierkorb\n"), button, "{room:?}: {said}");
                assert_eq!(said.contains("endgültig weg.") || said.contains("nur endgültig"), !want.is_empty(), "{room:?}: {said}");
                s.key(K::Escape);
            }
        }
        // Wo der Papierkorb zur Wahl steht, muss auch jemand nachsehen, ob das passt
        let ask = |ids: &Vec<u32>, tidy| Ask { ids: ids.clone(), forever: true, tidy }.bin();
        assert!(ask(&both, false) && ask(&vec![id], true) && !ask(&vec![id], false));
        // jedes für sich passt hinein, zusammen nicht
        s.app.act(&s.ctx.clone(), Act::Ask(Ask { ids: both, forever: false, tidy: false }));
        s.app.room.set(Some((size + 1, 0))).unwrap();
        s.step(vec![]);
        let said = texts(&s.step(vec![]));
        assert!(said.contains("Zusammen ist das mehr") && said.contains("\nIn den Papierkorb\n"), "{said}");
        s.key(K::Escape);
        let w = wish(&s, vec![target.clone(), target]);
        let open = Err(Trouble { why: "wird gerade benutzt".into(), left: 3, ..Default::default() });
        s.app.removed(w, Report { res: open, kept: 0, gone: 1, unfit: vec![why], lost: 0, away: false }, 1);
        let note = &s.app.note.as_ref().unwrap().0;
        assert!(note.contains("1 Eintrag bleibt: geht nicht in den Papierkorb") && note.contains("3 Dateien sind in Benutzung"), "{note}");
    }

    /// Alte Downloads: Kam seit dem Scan etwas dazu, bleibt der Ordner.
    #[test]
    fn nur_solange_es_alt_ist() {
        let s = Stage::set("alt", |d| ["ruht/a", "ruht/tief/b", "neu/tief/a", "datei"].iter().for_each(|n| {
            std::fs::create_dir_all(d.join(n).parent().unwrap()).unwrap();
            std::fs::write(d.join(n), "1").unwrap();
        }));
        let ago = |days: u64| SystemTime::now() - Duration::from_secs(days * 86_400);
        let date = |n: &str, t: SystemTime| {
            let mut o = std::fs::OpenOptions::new();
            #[cfg(windows)]
            std::os::windows::fs::OpenOptionsExt::custom_flags(&mut o, 0x0200_0000); // auch für Ordner
            let f = if cfg!(windows) { o.write(true).open(s.dir.join(n)) } else { std::fs::File::open(s.dir.join(n)) };
            let times = std::fs::FileTimes::new().set_modified(t);
            #[cfg(windows)]
            let times = std::os::windows::fs::FileTimesExt::set_created(times, if t > ago(50) { t } else { SystemTime::now() });
            f.unwrap().set_times(times).unwrap();
        };
        for n in ["ruht/a", "ruht/tief/b", "neu/tief/a", "datei", "ruht/tief", "neu/tief", "ruht", "neu"] {
            date(n, ago(40));
        }
        let path = |n: &str| std::path::absolute(s.dir.join(n)).unwrap().display().to_string();
        let old = |n: &str, days| clean::rested(&path(n), days);
        assert_eq!([old("ruht", 30), old("ruht", 50), old("neu", 30), old("datei", 30), old("gibt es nicht", 30)], [true, false, true, true, true]);
        #[cfg(windows)]
        {
            // eben vom Stick kopiert
            date("datei", ago(400));
            assert!(!old("datei", 30));
            date("datei", ago(40));
        }
        date("neu/tief/a", ago(2));
        let list = ["ruht", "neu", "datei"].map(|n| Target { path: path(n), files: 1, size: 1, inside: false, proof: Some(Proof::Old(30)), note: None });
        let r = clear(&list, &std::path::absolute(&s.dir).unwrap(), true, &Job::default());
        assert!(r.res.is_ok() && (r.gone, r.kept, r.unfit.len()) == (2, 0, 1), "{:?}", r.unfit);
        assert!(!s.dir.join("ruht").exists() && !s.dir.join("datei").exists() && s.dir.join("neu/tief/a").exists());
    }

    /// Was nach dem Löschen und Zurücklegen da steht, muss stimmen.
    #[test]
    fn meldungen_danach() {
        let mut s = Stage::set("meldung", |d| ["a", "b"].iter().for_each(|n| std::fs::write(d.join(n), "1").unwrap()));
        let told = |s: &mut Stage, several: bool, res: Result<(), Trouble>, gone: usize| {
            let ids = if several { vec![s.id("a"), s.id("b")] } else { vec![s.id("a")] };
            let target = |n: &str| Target { path: s.dir.join(n).display().to_string(), files: 1, size: 1, inside: false, proof: None, note: None };
            let list = if several { vec![target("a"), target("b")] } else { vec![target("a")] };
            let w = Wish { ids, version: s.app.version, list, name: if several { "2 Dateien" } else { "a" }.into(), dir: false, files: 2, size: 2, forever: false, tidy: false };
            s.app.removed(w, Report { res, kept: 0, gone, unfit: vec![], lost: 0, away: false }, 0);
            let note = s.app.note.take().map(|n| n.0).unwrap_or_default();
            s.settle();
            note
        };
        let (stop, held) = (|| Trouble { stopped: true, ..Default::default() }, || Trouble { left: 1, ..Default::default() });
        assert_eq!(told(&mut s, true, Err(stop()), 0), "Löschen abgebrochen");
        assert_eq!(told(&mut s, true, Err(stop()), 1), "Löschen abgebrochen, 1 von 2 Einträgen im Papierkorb");
        // ein leerer Ordner zählt auch
        assert_eq!(told(&mut s, true, Err(held()), 1), "1 von 2 Einträgen im Papierkorb. 1 Datei ist in Benutzung oder gesperrt und bleibt");
        assert!(told(&mut s, true, Err(held()), 0).starts_with("Nichts gelöscht. 1 Datei"));
        // Ein anderes Programm war schneller. Der echte Papierkorb bleibt davon unberührt
        let missing = Target { path: s.dir.join("fehlt").display().to_string(), files: 1, size: 1, inside: false, proof: None, note: None };
        let (job, root) = (Job::default(), std::path::absolute(&s.dir).unwrap());
        let r = clear(&[missing], &root, false, &job);
        assert!(r.res.is_ok() && (r.gone, job.done.load(Relaxed)) == (1, 0));
        assert_eq!(told(&mut s, false, Err(Trouble { why: remove::MISSING.into(), left: 1, ..Default::default() }), 0), "a war schon weg");
        assert!(s.app.stuck.is_none());
        // nur halb zurückgelegt: Der Rest kommt noch einmal dran, nach allem anderen
        let gone = |name: &str| Gone { paths: vec![], since: SystemTime::now(), until: SystemTime::now(), name: name.into() };
        s.app.gone = vec![gone("älter")];
        let ctx = s.ctx.clone();
        s.app.put_back(&ctx, "2 Dateien".into(), String::new(), Some(gone("halb")), || (1, Some("belegt".into())));
        s.settle();
        while s.app.back.is_some() {
            s.step(vec![]);
        }
        assert_eq!(s.app.gone.iter().map(|g| &g.name[..]).collect::<Vec<_>>(), ["halb", "älter"]);
    }

    /// Vor dem Löschen einer großen doppelten Datei wird auf manchen Laufwerken noch einmal verglichen. Das dauert,
    /// also steht es da und lässt sich anhalten.
    #[test]
    fn noch_einmal_vergleichen() {
        let mut s = Stage::set("vergleich", |d| std::fs::write(d.join("film.mkv"), "1").unwrap());
        let ((_tx, rx), job, id) = (channel(), Arc::new(Job::default()), s.id("film.mkv"));
        let wish = Wish { ids: vec![id], version: s.app.version, list: vec![], name: "film.mkv".into(), dir: false, files: 1, size: 1, forever: true, tidy: true };
        s.app.bin = Some(Deleting { wish, since: SystemTime::now(), job: job.clone(), rx });
        let shown = |s: &mut Stage| texts(&s.step(vec![]));
        assert!(shown(&mut s).contains("film.mkv wird gelöscht"));
        job.look.done.store(1 << 30, Relaxed);
        job.look.total.store(4 << 30, Relaxed);
        let text = shown(&mut s);
        assert!(text.contains("film.mkv wird vorher noch einmal verglichen: 1,00 GB von 4,00 GB") && text.contains("Anhalten"), "{text}");
        let ctx = s.ctx.clone();
        s.app.act(&ctx, Act::Halt);
        assert!(job.stop.load(Relaxed) && job.look.go_on().is_err());
        s.app.bin = None;
    }

    /// Zwei gleiche Dateien, und beide verlassen sich auf die andere: Eine muss übrig bleiben.
    #[cfg(windows)]
    #[test]
    #[ignore = "benutzt den echten Papierkorb"]
    fn gemeinsam_in_den_papierkorb() {
        let s = Stage::set("gemeinsam", |d| ["a", "b", "c", "d", "e"].iter().for_each(|n| std::fs::write(d.join(n), vec![7; 5000]).unwrap()));
        let t = &s.app.data.as_ref().unwrap().tree;
        let (since, path) = (SystemTime::now(), |n: &str| t.label(s.id(n)));
        let twin = |n: &str| twins::Twin::new(s.id(n), &path(n), t.mtime(s.id(n)));
        let one = |n: &str, other: &str| Target { path: path(n), files: 1, size: 5000, inside: false, proof: (!other.is_empty()).then(|| Proof::Twin(5000, twin(n), path(other), twin(other))), note: None };
        let job = Job::default();
        let r = clear(&[one("a", "b"), one("b", "a"), one("c", "e"), one("d", "")], &t.root_path, false, &job);
        assert_eq!((r.gone, r.kept, r.lost, job.done.load(Relaxed)), (3, 1, 0, 3));
        let there = |n: &str| s.dir.join(n).exists();
        assert!(there("a") != there("b") && !there("c") && !there("d") && there("e"));
        let gone: Vec<String> = ["a", "b", "c", "d"].into_iter().filter(|n| !there(n)).map(path).collect();
        assert_eq!(remove::undo(&gone, since, SystemTime::now()), (3, None));
    }

    /// Was das Aufräumen insgesamt gebracht hat, steht beim freien Platz.
    #[test]
    fn mehr_frei_als_beim_start() {
        let mut s = Stage::new("frei");
        let drive = |free: u64| DriveInfo { root: "W:\\".into(), name: "W:".into(), label: String::new(), fs: "NTFS".into(), total: 100 << 30, free: free << 20 };
        let mut said = |free| {
            let d = own(&mut s.app.data).unwrap();
            (d.path, d.drive) = ("W:\\".into(), Some(drive(free)));
            let news = Arc::try_unwrap(s.app.data.take().unwrap()).ok().unwrap();
            s.app.arrive(Arrival::Whole(news), false);
            s.step(vec![]);
            texts(&s.step(vec![]))
        };
        let first = said(40_000);
        assert!(first.contains(" frei von ") && !first.contains("als beim Start"));
        assert!(!said(40_050).contains("als beim Start"), "Kleinkram");
        assert!(said(45_120).contains("5,00 GB mehr als beim Start"));
        assert!(said(38_976).contains("1,00 GB weniger als beim Start"));
    }

    /// Stick abgezogen oder NAS aus: Nichts ist gelöscht, auch wenn es niemand mehr findet.
    #[test]
    fn laufwerk_abgezogen() {
        let mut s = Stage::new("weg");
        let (gross, klein, away) = (s.id("gross"), s.id("klein"), s.dir.with_extension("abgezogen"));
        std::fs::rename(&s.dir, &away).unwrap();
        for ids in [vec![gross], vec![gross, klein]] {
            s.app.act(&s.ctx.clone(), Act::Delete(Ask { ids, forever: true, tidy: false }));
            finish_delete(&mut s);
            let note = &s.app.note.as_ref().unwrap().0;
            assert!(note.contains("nicht mehr erreichbar"), "{note}");
            assert_eq!(s.app.data.as_ref().unwrap().tree.dir(0).unwrap().files, 3);
            assert!(s.app.gone.is_empty() && s.app.stuck.is_none());
        }
        std::fs::rename(&away, &s.dir).unwrap();
        // unter demselben Namen ein anderes Laufwerk
        let volume = s.app.data.as_ref().unwrap().volume;
        let away = |v| clear(&[], &s.dir, true, &Job::default()).at(&s.dir, v).away;
        assert!(volume != 0 && !away(volume) && !away(0) && away(volume ^ 1));
        s.app.act(&s.ctx.clone(), Act::Delete(Ask { ids: vec![gross], forever: true, tidy: false }));
        finish_delete(&mut s);
        assert!(!s.dir.join("gross").exists() && s.dir.join("klein/text.txt").exists());
    }

    #[cfg(windows)]
    #[test]
    fn gesperrte_datei_erklaeren_und_wiederholen() {
        use std::os::windows::fs::OpenOptionsExt;
        let mut s = Stage::new("gesperrt");
        let film = s.dir.join("gross/innen/film.mp4");
        let hold = std::fs::OpenOptions::new().read(true).share_mode(1).open(&film).unwrap();
        let gross = s.id("gross");
        s.app.act(&s.ctx.clone(), Act::Delete(Ask { ids: vec![gross], forever: true, tidy: false }));
        finish_delete(&mut s);
        let t = &s.app.stuck.as_ref().expect("muss erklärt werden").trouble;
        assert!(t.path.ends_with("film.mp4") && !t.users.is_empty());
        // der Rest des Ordners ist weg, die Anzeige stimmt wieder
        let t = &s.app.data.as_ref().unwrap().tree;
        assert_eq!(t.dir(t.root).unwrap().files, 2);
        drop(hold);
        s.app.act(&s.ctx.clone(), Act::Again(false));
        finish_delete(&mut s);
        assert!(s.app.stuck.is_none() && !s.dir.join("gross").exists());
        let t = &s.app.data.as_ref().unwrap().tree;
        assert_eq!(t.dir(t.root).unwrap().files, 1);
    }
}

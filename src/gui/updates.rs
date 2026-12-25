//! Das große Fenster für neue Versionen. Installiert wird nur auf Klick.
use crate::parts::{progress, sunk, title_bar, Button};
use crate::signs::Sign;
use crate::theme::{bytes, font, strong, Theme};
use eframe::egui::{self, vec2, Align, Layout, Rect, Sense, Stroke, Ui};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use wiz::update::{self, Release, Settings};

enum State {
    /// GitHub wird im Hintergrund gefragt
    Asking(Receiver<Option<Release>>),
    Offer(Release),
    Loading { rel: Release, file: PathBuf, rx: Receiver<Result<(), String>>, stop: Arc<AtomicBool> },
    Failed(Release, String),
    /// wie das letzte Update ausgegangen ist; `true` = schiefgegangen. Unter Linux installiert wiz nicht selbst.
    #[cfg_attr(not(windows), allow(dead_code))]
    Done(String, bool),
}

pub struct Updater {
    pub settings: Settings,
    state: Option<State>,
    admin: bool,
    /// steht gerade auf dem Schirm
    shown: bool,
}

/// Jedes offene wiz lädt in seinen eigenen Ordner, sonst kämen sich zwei Fenster in die Quere.
const FOLDER: &str = "wiz-update";
fn folder() -> PathBuf {
    std::env::temp_dir().join(format!("{FOLDER}-{}", std::process::id()))
}

/// Was abgebrochene Updates im Ordner für Temporäres zurückgelassen haben. Einen Tag alt muss es
/// sein: Jüngeres lädt vielleicht gerade ein anderes wiz.
fn sweep(temp: &std::path::Path, age: std::time::Duration) {
    for e in std::fs::read_dir(temp).into_iter().flatten().flatten() {
        let name = e.file_name();
        let ours = name.to_str().and_then(|n| n.strip_prefix(FOLDER)).is_some_and(|r| r.is_empty() || r.strip_prefix('-').is_some_and(|r| !r.is_empty() && r.bytes().all(|b| b.is_ascii_digit())));
        // Verknüpfungen zählen hier nicht als Ordner
        if ours && e.file_type().is_ok_and(|t| t.is_dir()) && e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|t| t >= age)) {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

/// Lässt sich hier selbst installieren? Sonst gibt es den Weg über die Downloadseite.
fn can_install() -> bool {
    #[cfg(windows)]
    return update::installed();
    #[cfg(not(windows))]
    false
}

fn ask(ctx: &egui::Context) -> State {
    let ((tx, rx), c) = (channel(), ctx.clone());
    std::thread::spawn(move || {
        let _ = tx.send(update::check());
        c.request_repaint();
    });
    State::Asking(rx)
}

impl Updater {
    /// Beim Start: Ergebnis des letzten Updates zeigen, sonst bei GitHub fragen.
    pub fn start(ctx: &egui::Context, admin: bool) -> Self {
        let settings = Settings::load();
        std::thread::spawn(|| sweep(&std::env::temp_dir(), std::time::Duration::from_secs(86_400)));
        #[cfg(windows)]
        if let Some((text, bad)) = update::finish_note() {
            return Updater { settings, state: Some(State::Done(text, bad)), admin, shown: false };
        }
        let state = settings.on.then(|| ask(ctx));
        Updater { settings, state, admin, shown: false }
    }

    /// Ohne Netz und ohne Datei, für die Tests.
    pub fn idle() -> Self {
        Updater { settings: Settings::default(), state: None, admin: true, shown: false }
    }

    pub fn on(&self) -> bool {
        self.settings.on
    }

    /// Schalter oben rechts. Beim Einschalten wird gleich gefragt.
    pub fn toggle(&mut self, ctx: &egui::Context) {
        self.settings.on = !self.settings.on;
        self.settings.save();
        if self.settings.on && self.state.is_none() {
            self.settings.skip.clear();
            self.settings.save();
            self.state = Some(ask(ctx));
        }
    }

    /// Ist gerade ein Fenster offen?
    pub fn showing(&self) -> bool {
        self.shown
    }

    fn due(&self) -> bool {
        matches!(self.state, Some(State::Offer(_) | State::Loading { .. } | State::Failed(..) | State::Done(..)))
    }

    fn poll(&mut self, ctx: &egui::Context) {
        match &self.state {
            Some(State::Asking(rx)) => match rx.try_recv() {
                Ok(Some(r)) if r.version != self.settings.skip => self.state = Some(State::Offer(r)),
                Ok(_) | Err(std::sync::mpsc::TryRecvError::Disconnected) => self.state = None,
                Err(_) => {}
            },
            Some(State::Loading { rx, .. }) => {
                if let Ok(res) = rx.try_recv() {
                    let Some(State::Loading { rel, file, stop, .. }) = self.state.take() else { return };
                    self.state = Some(match res {
                        _ if stop.load(Relaxed) => State::Offer(rel),
                        Ok(()) => return self.launch(ctx, rel, file),
                        Err(why) => State::Failed(rel, why),
                    });
                }
            }
            _ => {}
        }
    }

    #[cfg(windows)]
    fn launch(&mut self, ctx: &egui::Context, rel: Release, file: PathBuf) {
        self.state = Some(match update::install(&file, &rel.version, self.admin) {
            // wizgui geht zu, der Helfer installiert und startet die neue Version
            Ok(()) => {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                State::Loading { rel, file, rx: channel().1, stop: Arc::default() }
            }
            Err(why) => {
                let _ = std::fs::remove_dir_all(folder());
                State::Failed(rel, why)
            }
        });
    }
    #[cfg(not(windows))]
    fn launch(&mut self, _: &egui::Context, rel: Release, _: PathBuf) {
        self.state = Some(State::Failed(rel, "Unter Linux geht das Update über das Paket".into()));
    }

    /// Installer und Unterschrift laden und prüfen, im Hintergrund.
    fn load(&mut self, ctx: &egui::Context, rel: Release) {
        let dir = folder();
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join(format!("wiz-{}.msi", rel.version));
        let stop = Arc::new(AtomicBool::new(false));
        let ((tx, rx), c, r, f, halt) = (channel(), ctx.clone(), rel.clone(), file.clone(), stop.clone());
        std::thread::spawn(move || {
            let res = (|| {
                let (Some((msi, _)), Some(sig)) = (&r.msi, &r.sig) else { return Err("Zu dieser Version fehlt der Installer".to_string()) };
                std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
                let sig_file = PathBuf::from(format!("{}.sig", f.display()));
                update::download(sig, &sig_file, &halt)?;
                update::download(msi, &f, &halt)?;
                let data = std::fs::read(&f).map_err(|e| e.to_string())?;
                if !update::verify(&r.version, &data, &std::fs::read_to_string(&sig_file).unwrap_or_default()) {
                    return Err("Die Unterschrift des Updates stimmt nicht. Es wurde nichts installiert".into());
                }
                Ok(())
            })();
            if res.is_err() || halt.load(Relaxed) {
                let _ = std::fs::remove_dir_all(&dir);
            }
            let _ = tx.send(res);
            c.request_repaint();
        });
        self.state = Some(State::Loading { rel, file, rx, stop });
    }

    /// Zeichnet das Fenster, wenn eins dran ist. `free`: sonst ist gerade nichts los.
    pub fn show(&mut self, ctx: &egui::Context, th: &Theme, free: bool) {
        self.poll(ctx);
        let loading = matches!(self.state, Some(State::Loading { .. }));
        self.shown = self.due() && (free || loading);
        if !self.shown {
            return;
        }
        let (th, mut next, mut start, mut skip, mut on) = (*th, None, None, false, self.settings.on);
        let frame = egui::Frame::new().fill(th.panel).stroke(Stroke::new(1.0, th.edge));
        let m = egui::Modal::new(egui::Id::unique("update")).frame(frame).show(ctx, |ui| {
            const W: f32 = 640.0;
            ui.set_width(W);
            ui.spacing_mut().item_spacing.y = 0.0;
            let (bar, _) = ui.allocate_exact_size(vec2(W, 28.0), Sense::hover());
            let title = match &self.state {
                Some(State::Done(_, false)) => "Update fertig",
                Some(State::Done(_, true)) => "Update ging nicht",
                _ => "Neue Version von wiz",
            };
            title_bar(ui, &th, bar, title);
            egui::Frame::new().inner_margin(20).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 8.0;
                let text = |ui: &mut Ui, s: &str, c| {
                    ui.add(egui::Label::new(egui::RichText::new(s).font(font(13.0)).color(c)).wrap_mode(egui::TextWrapMode::Wrap));
                };
                match &self.state {
                    Some(State::Offer(r) | State::Failed(r, _)) => {
                        ui.label(egui::RichText::new(format!("wiz {} ist da", r.version)).font(strong(20.0)).color(th.text));
                        text(ui, &format!("Du hast Version {}.", update::current()), th.soft);
                        ui.add_space(6.0);
                        ui.label(egui::RichText::new("Was ist neu").font(strong(13.0)).color(th.text));
                        // die Knöpfe darunter müssen auch im kleinsten Fenster zu sehen sein
                        let tall = (ctx.content_rect().height() - 300.0).clamp(80.0, 220.0);
                        let (area, _) = ui.allocate_exact_size(vec2(W - 40.0, tall), Sense::hover());
                        sunk(ui, &th, area, th.well);
                        let mut c = ui.new_child(egui::UiBuilder::new().max_rect(area.shrink(10.0)));
                        egui::ScrollArea::vertical().id_salt("neu").auto_shrink(false).show(&mut c, |ui| {
                            let notes = if r.notes.is_empty() { "Keine Beschreibung" } else { &r.notes };
                            ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
                            for (n, l) in notes.lines().filter(|l| !l.is_empty()).enumerate() {
                                if let Some(head) = l.strip_prefix("# ") {
                                    ui.add_space(if n > 0 { 8.0 } else { 0.0 });
                                    ui.label(egui::RichText::new(head).font(strong(13.0)).color(th.text));
                                } else if let Some(point) = l.strip_prefix("- ") {
                                    ui.horizontal_top(|ui| {
                                        text(ui, "•", th.soft);
                                        text(ui, point, th.text);
                                    });
                                } else {
                                    text(ui, l, th.text);
                                }
                            }
                        });
                        ui.add_space(4.0);
                        if let Some(State::Failed(_, why)) = &self.state {
                            text(ui, why, th.danger);
                        } else if !can_install() {
                            text(ui, "Zum Aktualisieren die neue Version herunterladen und wie beim ersten Mal installieren.", th.soft);
                        } else if wiz::remote::plugged() {
                            text(ui, "Danach musst du in Shellport das Plugin wiz einmal neu erlauben, weil sich die Programmdateien geändert haben.", th.soft);
                        }
                        ui.checkbox(&mut on, egui::RichText::new("Beim Start nach neuen Versionen suchen").font(font(13.0)));
                    }
                    Some(State::Loading { rel, file, .. }) => {
                        ui.label(egui::RichText::new(format!("wiz {} wird geladen", rel.version)).font(strong(20.0)).color(th.text));
                        let (got, all) = (std::fs::metadata(file).map_or(0, |m| m.len()), rel.msi.as_ref().map_or(0, |m| m.1));
                        let (r, _) = ui.allocate_exact_size(vec2(W - 40.0, 22.0), Sense::hover());
                        progress(ui, &th, r, (all > 0).then(|| got as f32 / all as f32));
                        let what = if all > 0 && got >= all { "Unterschrift wird geprüft".to_string() } else { format!("{} von {}", bytes(got), bytes(all)) };
                        text(ui, &what, th.soft);
                        if !self.admin {
                            text(ui, "Gleich fragt Windows nach Adminrechten. Danach geht wiz kurz zu und startet in der neuen Version.", th.soft);
                        } else {
                            text(ui, "Danach geht wiz kurz zu und startet in der neuen Version.", th.soft);
                        }
                        ctx.request_repaint_after(std::time::Duration::from_millis(100));
                    }
                    Some(State::Done(t, bad)) => {
                        text(ui, t, if *bad { th.danger } else { th.text });
                        if !*bad && wiz::remote::plugged() {
                            text(ui, "In Shellport das Plugin wiz einmal neu erlauben, sonst lassen sich Server nicht messen.", th.soft);
                        }
                    }
                    _ => {}
                }
                ui.add_space(8.0);
                let row = Rect::from_min_size(ui.cursor().min, vec2(W - 40.0, 26.0));
                ui.allocate_rect(row, Sense::hover());
                let mut c = ui.new_child(egui::UiBuilder::new().max_rect(row).layout(Layout::right_to_left(Align::Center)));
                c.spacing_mut().item_spacing.x = 8.0;
                let ui = &mut c;
                match &self.state {
                    Some(State::Offer(r) | State::Failed(r, _)) => {
                        let failed = matches!(self.state, Some(State::Failed(..)));
                        if (Button { text: "Später", min: 96.0, ..Default::default() }).show(ui, &th).clicked() {
                            next = Some(None);
                        }
                        if !failed && (Button { text: "Diese Version überspringen", ..Default::default() }).show(ui, &th).clicked() {
                            skip = true;
                        }
                        if can_install() {
                            if (Button { icon: Sign::Download, ink: Some(th.accent), text: if failed { "Nochmal versuchen" } else { "Jetzt aktualisieren" }, min: 150.0, ..Default::default() }).show(ui, &th).clicked() {
                                start = Some(r.clone());
                            }
                        } else if (Button { icon: Sign::Download, ink: Some(th.accent), text: "Downloadseite öffnen", min: 150.0, ..Default::default() }).show(ui, &th).clicked() {
                            wiz::sys::open(update::PAGE);
                            next = Some(None);
                        }
                    }
                    Some(State::Loading { stop, .. }) => {
                        if (Button { text: "Abbrechen", min: 96.0, ..Default::default() }).show(ui, &th).clicked() {
                            stop.store(true, Relaxed);
                        }
                    }
                    Some(State::Done(..)) => {
                        if (Button { text: "OK", min: 96.0, ..Default::default() }).show(ui, &th).clicked() {
                            next = Some(None);
                        }
                    }
                    _ => {}
                }
            });
        });
        if on != self.settings.on {
            self.settings.on = on;
            self.settings.save();
        }
        if skip {
            if let Some(State::Offer(r)) = &self.state {
                self.settings.skip = r.version.clone();
                self.settings.save();
            }
            next = Some(None);
        }
        if m.should_close() {
            match &self.state {
                Some(State::Loading { stop, .. }) => stop.store(true, Relaxed),
                _ => next = Some(None),
            }
        }
        if let Some(r) = start {
            return self.load(ctx, r);
        }
        if let Some(n) = next {
            self.state = n;
        }
    }
}

#[cfg(test)]
pub fn offer(u: &mut Updater, r: Release) {
    u.state = Some(State::Offer(r));
}
#[cfg(test)]
pub fn has_offer(u: &Updater) -> bool {
    matches!(u.state, Some(State::Offer(_)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(p: &std::path::Path) -> String {
        format!("file:///{}", p.display().to_string().replace('\\', "/").trim_start_matches('/'))
    }

    fn wait(u: &mut Updater, ctx: &egui::Context) {
        for _ in 0..3000 {
            u.poll(ctx);
            if !matches!(u.state, Some(State::Loading { .. })) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// Ein Installer mit falscher Unterschrift wird nicht genommen, der Grund steht im Fenster. Abbrechen führt zurück
    /// zum Angebot. Beides in einem Test, weil es denselben Ordner benutzt.
    #[test]
    fn falsch_unterschrieben_oder_abgebrochen() {
        let dir = std::env::temp_dir().join(format!("wiz-upd-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (msi, sig) = (dir.join("a.msi"), dir.join("a.msi.sig"));
        std::fs::write(&msi, b"kein echter installer").unwrap();
        std::fs::write(&sig, "00".repeat(64)).unwrap();
        let r = Release { version: "9.9.9".into(), notes: String::new(), msi: Some((url(&msi), 20)), sig: Some(url(&sig)) };
        let (ctx, mut u) = (egui::Context::default(), Updater::idle());
        u.load(&ctx, r);
        wait(&mut u, &ctx);
        match &u.state {
            Some(State::Failed(_, why)) => assert!(why.contains("Unterschrift"), "{why}"),
            _ => panic!("muss abgelehnt werden"),
        }
        assert!(!folder().exists(), "der falsche Installer liegt noch da");
        let _ = std::fs::remove_dir_all(&dir);

        // ein Server, der nie antwortet
        let quiet = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let slow = format!("http://{}/a", quiet.local_addr().unwrap());
        u.load(&ctx, Release { version: "9.9.9".into(), notes: String::new(), msi: Some((slow.clone(), 20)), sig: Some(slow) });
        let _held = quiet.accept().unwrap();
        let Some(State::Loading { stop, .. }) = &u.state else { panic!("lädt nicht") };
        stop.store(true, Relaxed);
        wait(&mut u, &ctx);
        assert!(has_offer(&u) && !folder().exists());
    }

    #[test]
    fn raeumt_nur_eigenes_weg() {
        let d = std::env::temp_dir().join(format!("wiz-upd-reste-{}", std::process::id()));
        for p in ["wiz-update", "wiz-update-123", "wiz-update-", "wiz-update-12a", "wiz-updates", "anderes"] {
            std::fs::create_dir_all(d.join(p)).unwrap();
            std::fs::write(d.join(p).join("a.msi"), "1").unwrap();
        }
        std::fs::write(d.join("wiz-update-9"), "eine Datei").unwrap();
        sweep(&d, std::time::Duration::from_secs(3600));
        assert!(d.join("wiz-update-123").exists(), "das lädt vielleicht gerade");
        sweep(&d, std::time::Duration::ZERO);
        let mut left: Vec<_> = std::fs::read_dir(&d).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        assert_eq!(left, ["anderes", "wiz-update-", "wiz-update-12a", "wiz-update-9", "wiz-updates"]);
        std::fs::remove_dir_all(d).unwrap();
    }

    /// Ohne Netz oder mit kaputter Antwort: still, kein Fenster.
    #[test]
    fn ohne_netz_still() {
        std::env::set_var("WIZ_UPDATE_FEED", "file:///C:/gibt/es/nicht.json");
        assert!(update::check().is_none());
        std::env::remove_var("WIZ_UPDATE_FEED");
    }
}

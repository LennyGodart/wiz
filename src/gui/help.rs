//! Die Hilfe auf F1: alle Tasten, was die Maus kann, wonach sich suchen lässt.
use crate::parts::{left, title_bar, Button};
use crate::theme::{font, strong, Theme};
use eframe::egui::{self, vec2, Align, Layout, Sense, Stroke, Ui};

const KEYS: &[(&str, &str)] = &[
    ("F5", "Änderungen holen"),
    ("Umschalt+F5", "alles neu lesen"),
    ("Strg+F oder lostippen", "suchen"),
    ("Strg+L", "Pfad oder Server eintippen"),
    ("Strg+1 bis Strg+4", "Reiter wechseln"),
    ("Pfeile, Bild auf/ab, Pos1, Ende", "durch die Liste"),
    ("dazu Umschalt", "mehrere auswählen"),
    ("Strg+A", "alles in der Dateiliste auswählen"),
    ("Strg+C", "Pfade kopieren"),
    #[cfg(windows)]
    ("Strg+X", "ausschneiden, dann im Explorer einfügen"),
    ("Eingabe", "aufklappen, öffnen oder zeigen"),
    ("Rücktaste", "Karte eine Ebene höher"),
    ("Alt+Links, Alt+Rechts", "Karte zurück und vor"),
    ("Entf", "in den Papierkorb"),
    ("Umschalt+Entf", "endgültig löschen"),
    ("Strg+Z", "zuletzt Gelöschtes aus dem Papierkorb holen"),
    ("Esc", "Scan stoppen, sonst Suche leeren"),
    ("Strg+Plus, Strg+Minus", "alles größer oder kleiner"),
    ("F1", "diese Hilfe"),
];
const MOUSE: &[(&str, &str)] = &[
    ("Rechte Taste", "Menü mit allem, was geht"),
    ("Strg oder Umschalt", "mehrere auswählen"),
    ("Doppelklick, Mausrad", "Karte: in den Ordner hinein"),
    ("Daumentasten", "Karte zurück und vor"),
    ("Spaltenkopf", "sortieren, noch einmal dreht um"),
    ("Ordner hereinziehen", "diesen Ordner scannen"),
];

const LINE: f32 = 21.0;
const WIDE: [f32; 2] = [470.0, 400.0];

fn list(ui: &mut Ui, th: &Theme, title: &str, first: f32, rows: impl Iterator<Item = (&'static str, &'static str)>) {
    let w = ui.available_width();
    let (r, _) = ui.allocate_exact_size(vec2(w, LINE + 3.0), Sense::hover());
    left(ui, r.min.x, r.center().y, title, strong(13.0), th.text, w);
    for (key, what) in rows {
        let (r, resp) = ui.allocate_exact_size(vec2(w, LINE), Sense::hover());
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, format!("{key}: {what}")));
        left(ui, r.min.x, r.center().y, key, font(13.0), th.text, first - 8.0);
        left(ui, r.min.x + first, r.center().y, what, font(13.0), th.soft, w - first);
    }
}

/// Wahr, wenn sie zugehen soll.
pub fn show(ctx: &egui::Context, th: &Theme) -> bool {
    let mut close = false;
    let frame = egui::Frame::new().fill(th.panel).stroke(Stroke::new(1.0, th.edge));
    let all = WIDE[0] + WIDE[1] + 32.0;
    let m = egui::Modal::new(egui::Id::unique("hilfe")).frame(frame).show(ctx, |ui| {
        ui.set_width(all);
        ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
        let (bar, _) = ui.allocate_exact_size(vec2(all, 28.0), Sense::hover());
        title_bar(ui, th, bar, concat!("Hilfe zu wiz ", env!("CARGO_PKG_VERSION")));
        egui::Frame::new().inner_margin(egui::Margin { left: 16, right: 16, top: 10, bottom: 16 }).show(ui, |ui| {
            ui.horizontal_top(|ui| {
                ui.allocate_ui_with_layout(vec2(WIDE[0], 0.0), Layout::top_down(Align::Min), |ui| list(ui, th, "Tasten", 200.0, KEYS.iter().copied()));
                ui.allocate_ui_with_layout(vec2(WIDE[1], 0.0), Layout::top_down(Align::Min), |ui| {
                    list(ui, th, "Maus", 180.0, MOUSE.iter().copied());
                    ui.add_space(8.0);
                    list(ui, th, "Suche", 180.0, crate::EXAMPLES.iter().map(|x| (x.2, x.1)));
                });
            });
            ui.add_space(14.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let b = Button { text: "Schließen", min: 96.0, ..Default::default() }.show(ui, th);
                if ui.memory(|m| m.focused().is_none()) {
                    b.request_focus();
                }
                close |= b.clicked();
            });
        });
    });
    close | m.should_close()
}

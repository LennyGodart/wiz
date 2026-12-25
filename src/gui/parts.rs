//! Bausteine der Oberfläche: eckig, mit Licht- und Schattenkante, wie klassische Windows-Programme.
use crate::map::mix;
use crate::signs::Sign;
use crate::theme::{font, strong, Theme};
use eframe::egui::{self, pos2, vec2, Align, Color32, FontId, Layout, Rect, Response, Sense, Stroke, StrokeKind, Ui};
use std::sync::Arc;

pub const BUTTON: f32 = 26.0;

pub fn fit(ui: &Ui, text: &str, f: FontId, c: Color32, width: f32) -> Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple_singleline(text.to_owned(), f, c);
    job.wrap = egui::text::TextWrapping::truncate_at_width(width.max(0.0));
    ui.painter().layout_job(job)
}

/// Ein langer Pfad verliert etwas in der Mitte, nicht hinten: „C:\…\schere\von“.
pub fn shorten(ui: &Ui, path: &str, f: FontId, width: f32) -> String {
    let fits = |s: &str| ui.painter().layout_no_wrap(s.to_owned(), f.clone(), Color32::PLACEHOLDER).size().x <= width;
    if fits(path) {
        return path.into();
    }
    let mut cuts = path.char_indices().filter(|x| matches!(x.1, '\\' | '/')).map(|x| x.0);
    // bei „\\nas\daten“ gibt es vorn nichts Kurzes, das man stehen lassen könnte
    let start = if path.starts_with("\\\\") { "" } else { cuts.next().map_or("", |i| &path[..=i]) };
    let mut last = path.to_owned();
    for i in cuts.filter(|&i| i > 1) {
        last = format!("{start}…{}", &path[i..]);
        if fits(&last) {
            break;
        }
    }
    last
}

/// Text links an `x`, senkrecht mittig auf `y`.
pub fn left(ui: &Ui, x: f32, y: f32, text: &str, f: FontId, c: Color32, width: f32) -> f32 {
    let g = fit(ui, text, f, c, width);
    let w = g.size().x;
    ui.painter().galley(pos2(x.round(), (y - g.size().y / 2.0).round()), g, c);
    w
}

pub fn right(ui: &Ui, x: f32, y: f32, text: &str, f: FontId, c: Color32) -> f32 {
    let g = ui.painter().layout_no_wrap(text.to_owned(), f, c);
    let w = g.size().x;
    ui.painter().galley(pos2((x - w).round(), (y - g.size().y / 2.0).round()), g, c);
    w
}

pub fn focus_ring(ui: &Ui, th: &Theme, r: &Response) {
    if r.has_focus() {
        ui.painter().rect_stroke(r.rect.shrink(3.0), 0, Stroke::new(1.0, th.text), StrokeKind::Inside);
    }
}

/// Rand von einem Punkt Breite, oben und links in `a`, unten und rechts in `b`.
fn rim(p: &egui::Painter, r: Rect, a: Color32, b: Color32) {
    let bar = |x0, y0, x1, y1, c| {
        p.rect_filled(Rect::from_min_max(pos2(x0, y0), pos2(x1, y1)), 0, c);
    };
    bar(r.min.x, r.max.y - 1.0, r.max.x, r.max.y, b);
    bar(r.max.x - 1.0, r.min.y, r.max.x, r.max.y, b);
    bar(r.min.x, r.min.y, r.max.x, r.min.y + 1.0, a);
    bar(r.min.x, r.min.y, r.min.x + 1.0, r.max.y, a);
}

/// Erhabene Fläche; gedrückt fällt das Licht von der anderen Seite.
pub fn bevel(ui: &Ui, th: &Theme, r: Rect, fill: Color32, down: bool) {
    let p = ui.painter();
    p.rect_filled(r, 0, if down { mix(fill, Color32::BLACK, if th.dark { 0.25 } else { 0.08 }) } else { fill });
    rim(p, r, th.edge, th.edge);
    let (hi, lo) = (mix(fill, Color32::WHITE, if th.dark { 0.20 } else { 0.85 }), mix(fill, Color32::BLACK, if th.dark { 0.28 } else { 0.16 }));
    if down { rim(p, r.shrink(1.0), lo, fill) } else { rim(p, r.shrink(1.0), hi, lo) }
}

/// Hier gilt gerade diese Auswahl: grüne Kante oben, wie beim Karteireiter.
pub fn chosen(ui: &Ui, th: &Theme, r: Rect) {
    ui.painter().rect_filled(Rect::from_min_size(r.min + vec2(1.0, 1.0), vec2(r.width() - 2.0, 2.0)), 0, th.accent);
}

/// Eingelassene Fläche für Listen, Karte und Felder.
pub fn sunk(ui: &Ui, th: &Theme, r: Rect, fill: Color32) {
    ui.painter().rect_filled(r, 0, fill);
    rim(ui.painter(), r, th.edge, th.line);
}

/// Auf ganze Punkte gelegt, damit die feinen Kanten scharf bleiben.
pub fn whole(r: Rect) -> Rect {
    Rect::from_min_max(r.min.round(), r.max.round())
}

/// Eingabefeld, `l` und `r` sind die Innenabstände für Zeichen im Feld.
pub fn field(ui: &mut Ui, text: &mut String, id: egui::Id, hint: &str, width: f32, l: i8, r: i8) -> Response {
    ui.add(egui::TextEdit::singleline(text).id(id).hint_text(hint).desired_width(width).margin(egui::Margin { left: l, right: r, top: 5, bottom: 5 }).font(font(13.0)))
}

pub fn title_bar(ui: &Ui, th: &Theme, r: Rect, title: &str) {
    ui.painter().rect_filled(r, 0, th.select);
    left(ui, r.min.x + 10.0, r.center().y, title, strong(13.0), th.on_select, r.width() - 20.0);
}

#[derive(Default)]
pub struct Button<'a> {
    pub icon: Sign,
    pub ink: Option<Color32>,
    pub text: &'a str,
    /// für Screenreader und den Hinweis beim Zeigen
    pub hint: &'a str,
    pub off: bool,
    /// bleibt gedrückt, solange die Auswahl gilt
    pub down: bool,
    pub min: f32,
    /// Grundfarbe und Schriftfarbe für das, was sich nicht zurücknehmen lässt
    pub fill: Option<(Color32, Color32)>,
}

impl Button<'_> {
    pub fn show(self, ui: &mut Ui, th: &Theme) -> Response {
        let (fill, ink) = self.fill.unwrap_or((th.raised, th.text));
        let ink = if self.off { mix(th.panel, th.mute, 0.6) } else { ink };
        let text = ui.painter().layout_no_wrap(self.text.into(), font(13.0), ink);
        let (iw, gap) = (if self.icon == Sign::None { 0.0 } else { 16.0 }, if self.icon == Sign::None || self.text.is_empty() { 0.0 } else { 6.0 });
        let inside = iw + gap + text.size().x;
        let w = (inside + if self.text.is_empty() { 12.0 } else { 20.0 }).max(self.min).ceil();
        let (r, resp) = ui.allocate_exact_size(vec2(w, BUTTON), if self.off { Sense::hover() } else { Sense::click() });
        let label = if self.text.is_empty() { self.hint } else { self.text };
        resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, !self.off, self.down, label));
        let down = self.down || resp.is_pointer_button_down_on();
        let c = if self.off { th.panel } else if resp.hovered() && !down { mix(fill, if th.dark { Color32::WHITE } else { th.accent }, 0.10) } else { fill };
        bevel(ui, th, r, c, down);
        if self.down {
            chosen(ui, th, r);
        }
        let push = if down { 1.0 } else { 0.0 };
        let mut x = (r.center().x - inside / 2.0 + push).round();
        let y = r.center().y + push;
        if iw > 0.0 {
            self.icon.paint(ui.painter(), pos2(x + 8.0, y), 14.0, if self.off { ink } else { self.ink.unwrap_or(ink) });
            x += iw + gap;
        }
        ui.painter().galley(pos2(x, (y - text.size().y / 2.0).round()), text, ink);
        focus_ring(ui, th, &resp);
        if self.hint.is_empty() { resp } else { resp.on_hover_text(self.hint) }
    }
}

/// Senkrechter Strich zwischen Knopfgruppen.
pub fn gap(ui: &mut Ui, th: &Theme) {
    let (r, _) = ui.allocate_exact_size(vec2(9.0, BUTTON), Sense::hover());
    let x = r.center().x.round();
    ui.painter().rect_filled(Rect::from_min_max(pos2(x, r.min.y + 2.0), pos2(x + 1.0, r.max.y - 2.0)), 0, th.line);
}

/// Karteireiter auf der Oberkante von `pane`. Der gewählte geht ohne Strich in die Fläche über.
pub fn tabs<T: Copy + PartialEq>(ui: &mut Ui, th: &Theme, row: Rect, now: T, items: &[(T, &str)]) -> (Option<T>, f32) {
    let (mut x, mut out) = (row.min.x, None);
    for &(v, label) in items {
        let on = v == now;
        let g = ui.painter().layout_no_wrap(label.into(), font(13.0), if on { th.text } else { th.soft });
        let r = Rect::from_min_max(pos2(x, row.min.y + if on { 0.0 } else { 3.0 }), pos2((x + g.size().x + 24.0).ceil(), row.max.y + if on { 1.0 } else { 0.0 }));
        x = r.max.x - 1.0;
        let resp = ui.interact(r, ui.scope_id().with(("reiter", label)), Sense::click());
        resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, true, on, label));
        ui.painter().rect_filled(r, 0, th.edge);
        let body = Rect::from_min_max(r.min + vec2(1.0, 1.0), pos2(r.max.x - 1.0, r.max.y));
        ui.painter().rect_filled(body, 0, if on { th.raised } else if resp.hovered() { mix(th.panel, th.raised, 0.6) } else { th.panel });
        if on {
            ui.painter().rect_filled(Rect::from_min_size(body.min, vec2(body.width(), 2.0)), 0, th.accent);
        }
        ui.painter().galley((r.center() - g.size() / 2.0).round(), g, th.text);
        focus_ring(ui, th, &resp);
        if resp.clicked() {
            out = Some(v);
        }
    }
    (out, x)
}

/// Eine Zeile im Menü: Zeichen, Name, rechts die Taste.
pub fn entry(ui: &mut Ui, th: &Theme, icon: (Sign, Color32), label: &str, key: &str, on: bool) -> bool {
    let (r, resp) = ui.allocate_exact_size(vec2(264.0, 24.0), if on { Sense::click() } else { Sense::hover() });
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, on, label));
    let hot = on && (resp.hovered() || resp.has_focus());
    if hot {
        ui.painter().rect_filled(r, 0, th.select);
    }
    let c = if hot { th.on_select } else if on { th.text } else { mix(th.panel, th.mute, 0.6) };
    icon.0.paint(ui.painter(), pos2(r.min.x + 15.0, r.center().y), 14.0, if hot || !on { c } else { icon.1 });
    let used = right(ui, r.max.x - 10.0, r.center().y, key, font(12.0), if hot || !on { c } else { th.mute });
    left(ui, r.min.x + 32.0, r.center().y, label, font(13.0), c, r.width() - 52.0 - used);
    if resp.clicked() {
        ui.close();
        return true;
    }
    false
}

pub fn rule(ui: &mut Ui, th: &Theme) {
    let (r, _) = ui.allocate_exact_size(vec2(264.0, 7.0), Sense::hover());
    ui.painter().rect_filled(Rect::from_min_size(pos2(r.min.x + 4.0, r.center().y.round()), vec2(r.width() - 8.0, 1.0)), 0, th.line);
}

/// Fortschritt in einzelnen Blöcken. Ohne bekanntes Ende wandert ein kurzer Zug durch.
pub fn progress(ui: &Ui, th: &Theme, r: Rect, share: Option<f32>) {
    sunk(ui, th, r, th.well);
    let inner = r.shrink(3.0);
    let (w, step) = (8.0, 10.0);
    let n = (inner.width() / step).floor() as usize;
    let range = match share {
        Some(s) => 0..(n as f32 * s.clamp(0.0, 1.0)).ceil() as usize,
        None => {
            let at = (ui.input(|i| i.time) * 24.0) as usize % (n + 5);
            at.saturating_sub(5)..at.min(n)
        }
    };
    for i in range {
        ui.painter().rect_filled(Rect::from_min_size(pos2(inner.min.x + i as f32 * step, inner.min.y), vec2(w, inner.height())), 0, th.accent);
    }
}

/// Anteil als kleiner Balken im Rahmen.
pub fn meter(ui: &Ui, r: Rect, share: f32, c: Color32, rim_color: Color32, back: Color32) {
    ui.painter().rect_filled(r, 0, back);
    let inner = r.shrink(1.0);
    ui.painter().rect_filled(Rect::from_min_size(inner.min, vec2(inner.width() * share.clamp(0.0, 1.0), inner.height())), 0, c);
    rim(ui.painter(), r, rim_color, rim_color);
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Tick {
    Off,
    /// nur ein Teil davon
    Some,
    On,
}

/// Kästchen zum Ankreuzen.
pub fn tick(ui: &Ui, th: &Theme, at: egui::Pos2, state: Tick) {
    let r = Rect::from_center_size(at.round(), vec2(14.0, 14.0));
    ui.painter().rect_filled(r, 0, th.mute);
    ui.painter().rect_filled(r.shrink(1.0), 0, th.well);
    match state {
        Tick::Off => {}
        Tick::Some => _ = ui.painter().rect_filled(r.shrink(4.0), 0, th.accent),
        Tick::On => Sign::Check.paint(ui.painter(), r.center(), 13.0, th.text),
    }
}

/// Farbfeld einer Dateiart.
pub fn chip(ui: &Ui, x: f32, y: f32, c: Color32) {
    let r = Rect::from_center_size(pos2(x.round(), y.round()), vec2(11.0, 11.0));
    ui.painter().rect_filled(r, 0, mix(c, Color32::BLACK, 0.45));
    ui.painter().rect_filled(r.shrink(1.0), 0, c);
}

/// Meldungsfenster mit Titelzeile. Wahr, wenn es zugehen soll.
pub fn dialog(ctx: &egui::Context, th: &Theme, title: &str, body: impl FnOnce(&mut Ui), buttons: impl FnOnce(&mut Ui, &mut bool)) -> bool {
    dialog_as(ctx, th, (Sign::Warn, th.notice), title, body, buttons)
}

/// Dasselbe mit einem anderen Bild links.
pub fn dialog_as(ctx: &egui::Context, th: &Theme, sign: (Sign, Color32), title: &str, body: impl FnOnce(&mut Ui), buttons: impl FnOnce(&mut Ui, &mut bool)) -> bool {
    let mut close = false;
    let frame = egui::Frame::new().fill(th.panel).stroke(Stroke::new(1.0, th.edge));
    let m = egui::Modal::new(egui::Id::unique("loeschen")).frame(frame).show(ctx, |ui| {
        ui.set_width(500.0);
        ui.spacing_mut().item_spacing.y = 0.0;
        let (bar, _) = ui.allocate_exact_size(vec2(500.0, 28.0), Sense::hover());
        title_bar(ui, th, bar, title);
        egui::Frame::new().inner_margin(egui::Margin { left: 16, right: 16, top: 16, bottom: 16 }).show(ui, |ui| {
            ui.horizontal_top(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(40.0, 40.0), Sense::hover());
                sign.0.paint(ui.painter(), r.center(), 30.0, sign.1);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 6.0;
                    body(ui);
                });
            });
            ui.add_space(16.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let no = Button { text: "Abbrechen", min: 96.0, ..Default::default() }.show(ui, th);
                if ui.memory(|m| m.focused().is_none()) {
                    no.request_focus(); // Enter löscht nicht aus Versehen
                }
                close |= no.clicked();
                buttons(ui, &mut close);
            });
        });
    });
    close | m.should_close()
}

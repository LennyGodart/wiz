//! Farben, Schrift, Dateiarten, Zahlenformat.
use eframe::egui::{self, Color32, FontFamily, FontId};

pub const fn hex(c: u32) -> Color32 {
    Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

/// Eine neutrale Reihe mit Hauch Grün, drei Textstufen, ein Akzent.
#[derive(Clone, Copy)]
pub struct Theme {
    pub dark: bool,
    pub back: Color32,
    pub panel: Color32,
    pub raised: Color32,
    pub line: Color32,
    pub text: Color32,
    pub soft: Color32,
    pub mute: Color32,
    pub accent: Color32,
    pub on_accent: Color32,
    pub select: Color32,
    pub danger: Color32,
}

pub const DARK: Theme = Theme {
    dark: true,
    back: hex(0x141715),
    panel: hex(0x1A1E1B),
    raised: hex(0x252A26),
    line: hex(0x2E342F),
    text: hex(0xE9ECE8),
    soft: hex(0xAEB6AF),
    mute: hex(0x838C85),
    accent: hex(0x7FC08F),
    on_accent: hex(0x0F1A12),
    select: hex(0x2A3A2E),
    danger: hex(0xE58373),
};
pub const LIGHT: Theme = Theme {
    dark: false,
    back: hex(0xE6E9E4),
    panel: hex(0xF6F8F4),
    raised: hex(0xE9EDE7),
    line: hex(0xD2D8D0),
    text: hex(0x1A201B),
    soft: hex(0x4C564E),
    mute: hex(0x6A746C),
    accent: hex(0x2C7544),
    on_accent: hex(0xFFFFFF),
    select: hex(0xD3E3D6),
    danger: hex(0xB23A2A),
};

impl Theme {
    pub fn apply(&self, ctx: &egui::Context) {
        let mut v = if self.dark { egui::Visuals::dark() } else { egui::Visuals::light() };
        let r = egui::CornerRadius::same(6);
        v.panel_fill = self.panel;
        v.window_fill = self.panel;
        v.window_stroke = egui::Stroke::new(1.0, self.line);
        v.window_corner_radius = egui::CornerRadius::same(10);
        v.menu_corner_radius = egui::CornerRadius::same(8);
        v.extreme_bg_color = self.raised;
        v.override_text_color = Some(self.text);
        v.selection.bg_fill = self.select;
        v.selection.stroke = egui::Stroke::new(1.0, self.accent);
        v.popup_shadow = egui::Shadow { offset: [0, 4], blur: 16, spread: 0, color: Color32::from_black_alpha(if self.dark { 90 } else { 36 }) };
        v.window_shadow = v.popup_shadow;
        for (w, fill) in [
            (&mut v.widgets.noninteractive, self.panel),
            (&mut v.widgets.inactive, self.raised),
            (&mut v.widgets.hovered, self.select),
            (&mut v.widgets.active, self.select),
            (&mut v.widgets.open, self.raised),
        ] {
            w.bg_fill = fill;
            w.weak_bg_fill = fill;
            w.bg_stroke = egui::Stroke::new(1.0, self.line);
            w.fg_stroke = egui::Stroke::new(1.0, self.text);
            w.corner_radius = r;
            w.expansion = 0.0;
        }
        v.widgets.inactive.bg_stroke = egui::Stroke::NONE;
        ctx.set_visuals(v);
        ctx.all_styles_mut(|s| {
            s.spacing.item_spacing = egui::vec2(8.0, 4.0);
            s.spacing.button_padding = egui::vec2(12.0, 6.0);
            s.spacing.scroll = egui::style::ScrollStyle::solid();
            s.spacing.scroll.bar_width = 8.0;
            s.interaction.tooltip_delay = 0.35;
            s.interaction.selectable_labels = false;
            for f in s.text_styles.values_mut() {
                f.size = 14.0;
            }
        });
    }
}

pub fn font(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}
pub fn strong(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("fest".into()))
}
pub fn icons(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("zeichen".into()))
}

/// Zeichen aus der Symbolschrift von Windows.
pub mod ic {
    pub const FOLDER: &str = "\u{E8B7}";
    pub const OPEN: &str = "\u{E8A7}";
    pub const SEARCH: &str = "\u{E721}";
    pub const COPY: &str = "\u{E8C8}";
    pub const TRASH: &str = "\u{E74D}";
    pub const CLOSE: &str = "\u{E711}";
    pub const RIGHT: &str = "\u{E76C}";
    pub const DOWN: &str = "\u{E70D}";
    pub const UP: &str = "\u{E74A}";
    pub const SUN: &str = "\u{E706}";
    pub const MOON: &str = "\u{E708}";
}

/// Bahnschrift (DIN 1451, liegt jedem Windows ab 10 bei), zur Not Segoe UI.
pub fn fonts(ctx: &egui::Context) {
    let dir = std::path::PathBuf::from(std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into())).join("Fonts");
    let mut f = egui::FontDefinitions::default();
    let mut add = |key: &str, files: &[&str], weight: Option<f32>| -> bool {
        let Some(bytes) = files.iter().find_map(|n| std::fs::read(dir.join(n)).ok()) else { return false };
        let mut d = egui::FontData::from_owned(bytes);
        if let Some(w) = weight {
            d.tweak.y_offset_factor = 0.06; // Bahnschrift sitzt sonst sichtbar zu hoch
            d.tweak.coords = egui::epaint::text::VariationCoords::new([(b"wght", w)]);
        }
        f.font_data.insert(key.into(), d.into());
        true
    };
    let base = add("din", &["bahnschrift.ttf", "segoeui.ttf"], Some(400.0));
    let bold = add("din-fest", &["bahnschrift.ttf", "segoeuib.ttf"], Some(600.0));
    let wide = add("segoe", &["segoeui.ttf"], None);
    let sym = add("symbole", &["SegoeIcons.ttf", "segmdl2.ttf"], None);
    let rest = f.families.get(&FontFamily::Proportional).cloned().unwrap_or_default();
    let chain = |first: &str, ok: bool| {
        let mut v: Vec<String> = Vec::new();
        if ok {
            v.push(first.into());
        }
        if wide {
            v.push("segoe".into());
        }
        v.extend(rest.clone());
        v
    };
    let (normal, fest, zeichen) = (chain("din", base), chain("din-fest", bold), chain("symbole", sym));
    f.families.insert(FontFamily::Proportional, normal);
    f.families.insert(FontFamily::Name("fest".into()), fest);
    f.families.insert(FontFamily::Name("zeichen".into()), zeichen);
    ctx.set_fonts(f);
}

// ---------- Dateiarten ----------

/// Feste Reihenfolge und Farbe je Art (geprüft auf Unterscheidbarkeit, auch bei Farbfehlsichtigkeit).
pub const KINDS: [(&str, Color32); 9] = [
    ("Video", hex(0xCB5140)),
    ("Bilder & 3D", hex(0x3F88C9)),
    ("Archive", hex(0xC8912B)),
    ("Ton", hex(0xB561A0)),
    ("Spieldaten", hex(0x55944A)),
    ("Text & Code", hex(0x8A78D0)),
    ("Daten & KI", hex(0x0FA194)),
    ("Programme", hex(0xCF7438)),
    ("Sonstiges", hex(0x7D857F)),
];
pub const OTHER: u8 = 8;

pub fn kind_of(ext: &str) -> u8 {
    const LISTS: [&str; 8] = [
        "mp4 mkv avi mov wmv webm m4v mpg mpeg ts m2ts flv vob 3gp mts bik bk2 braw r3d mxf",
        "jpg jpeg png gif webp bmp tif tiff heic heif raw cr2 cr3 nef arw dng psd psb xcf svg ico blend blend1 glb gltf fbx stl obj 3mf gcode dds tga exr hdr kra ai avif max c4d step stp ply usd usdz",
        "zip rar 7z gz tgz bz2 xz zst tar iso img vhd vhdx vmdk vdi ova qcow2 cab wim esd apk msix appx whl nupkg dmg lz4 br mrpack bak kopia deb rpm crate",
        "mp3 wav flac ogg opus m4a aac wma aif aiff mid midi flp sample oggvorbisstr als aup3",
        "rpf pck pak ucas utoc vpk upk uasset umap ubulk assets ress resource unity3d bundle tfc yft ytd ydr ybn ymap ytyp bnk wem ewem ctex scn res mca mcr forge bsa ba2 esm esp wad gcf cas cat hoi4 xnb pkg nsp xci gob rpgmvp dat_old sav oodle archive bdt bhd fsb rws big",
        "txt md pdf doc docx xls xlsx ppt pptx odt ods odp rtf epub csv html htm css scss js mjs cjs ts tsx jsx vue svelte py pyi rs go c h hpp cpp cc cs java kt swift php lua gd rb sh ps1 bat cmd xml yml yaml toml ini cfg conf tex ipynb sql map tres tscn uid import shader hlsl glsl lock rst po mo",
        "db sqlite sqlite3 mdb accdb json jsonl ndjson log parquet arrow bin dat data safetensors gguf ggml pt pth ckpt onnx tflite pkl npy npz h5 hdf5 cache idx index ldb sst wal ibd frm myd pst ost edb etl evtx tracy blob",
        "exe dll msi msp com scr ocx cpl drv so dylib a lib o rlib rmeta pdb pyd pyc pyo jar war class node asar efi mui nls winmd wasm ilk exp idb ipdb iobj x86_64",
    ];
    static TABLE: std::sync::OnceLock<std::collections::HashMap<&str, u8>> = std::sync::OnceLock::new();
    let t = TABLE.get_or_init(|| LISTS.iter().enumerate().flat_map(|(i, l)| l.split(' ').map(move |e| (e, i as u8))).collect());
    t.get(ext).copied().unwrap_or(OTHER)
}

// ---------- Zahlen ----------

/// 4873568 -> „4.873.568“
pub fn num(n: u64) -> String {
    let s = n.to_string();
    let mut o = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            o.push('.');
        }
        o.push(c);
    }
    o
}

/// Drei Stellen, deutsches Komma: „1,64 TB“, „24,4 GB“, „742 GB“.
pub fn bytes(b: u64) -> String {
    const U: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    let (mut v, mut i) = (b as f64, 0);
    while v >= 999.5 && i < 5 {
        v /= 1024.0;
        i += 1;
    }
    let d = if i == 0 || v >= 99.95 { 0 } else if v >= 9.995 { 1 } else { 2 };
    format!("{v:.d$} {}", U[i]).replace('.', ",")
}

pub fn secs(s: f64) -> String {
    format!("{s:.2}").replace('.', ",")
}

pub fn percent(part: u64, all: u64) -> String {
    let p = if all == 0 { 0.0 } else { part as f64 * 100.0 / all as f64 };
    if p > 0.0 && p < 0.05 {
        return "< 0,1 %".into();
    }
    if p >= 9.95 { format!("{p:.0} %") } else { format!("{p:.1} %").replace('.', ",") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zahlen() {
        assert_eq!(num(4873568), "4.873.568");
        assert_eq!(num(999), "999");
        assert_eq!(bytes(0), "0 B");
        assert_eq!(bytes(1023), "1,00 KB");
        assert_eq!(bytes(1536), "1,50 KB");
        assert_eq!(bytes(26_200_000_000), "24,4 GB");
        assert_eq!(bytes(796_716_000_000), "742 GB");
        assert_eq!(percent(1, 3), "33 %");
        assert_eq!(percent(1, 30), "3,3 %");
        assert_eq!(percent(1, 9999), "< 0,1 %");
        assert_eq!(percent(0, 0), "0,0 %");
    }

    #[test]
    fn arten() {
        assert_eq!(KINDS[kind_of("mkv") as usize].0, "Video");
        assert_eq!(KINDS[kind_of("rpf") as usize].0, "Spieldaten");
        assert_eq!(KINDS[kind_of("safetensors") as usize].0, "Daten & KI");
        assert_eq!(kind_of(""), OTHER);
        assert_eq!(kind_of("sys"), OTHER);
    }
}

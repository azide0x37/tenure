//! Colour, depth and type. Every value the interface paints with comes from here.
//!
//! Depth is built from solid layers — window, surface, raised, overlay — each a step lighter,
//! with a one-pixel top highlight where light would catch the edge and a soft shadow under
//! anything that floats. Nothing is translucent: text never sits on a blurred, changing
//! background, so contrast holds everywhere.
//!
//! Type is Segoe UI. On Windows 11 the variable font is used with its optical-size axis, so
//! captions get the open, sturdy cut and titles the tight, refined one; Windows 10 falls back
//! to the static weights. Tracking is set per size: large text is tightened, small text opened.

use std::sync::Arc;

use egui::epaint::text::VariationCoords;
use egui::text::{LayoutJob, TextFormat};
use egui::{Color32, FontData, FontDefinitions, FontFamily, FontId, Galley, Stroke};
use tenure_core::DumpKind;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Palette {
    pub dark: bool,
    /// The window itself: sidebar and chrome. The heaviest layer.
    pub window: Color32,
    /// Where content is read.
    pub surface: Color32,
    /// Cards and controls sitting on the surface.
    pub raised: Color32,
    /// Sheets, menus and toasts floating over everything.
    pub overlay: Color32,
    pub hairline: Color32,
    /// The top edge of a raised layer.
    pub highlight: Color32,
    pub shadow: Color32,
    pub text: Color32,
    pub text_secondary: Color32,
    pub text_tertiary: Color32,
    pub accent: Color32,
    pub on_accent: Color32,
    /// Accent as a background tint (selection, focus).
    pub accent_soft: Color32,
    pub hover: Color32,
    pub pressed: Color32,
    pub good: Color32,
    pub warn: Color32,
    pub bad: Color32,
    pub scrim: Color32,
}

const fn rgb(hex: u32) -> Color32 {
    Color32::from_rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

impl Palette {
    pub const LIGHT: Palette = Palette {
        dark: false,
        window: rgb(0xECECF1),
        surface: rgb(0xF8F8FA),
        raised: rgb(0xFFFFFF),
        overlay: rgb(0xFFFFFF),
        hairline: Color32::from_rgba_premultiplied(0, 0, 0, 26),
        highlight: Color32::from_rgba_premultiplied(255, 255, 255, 230),
        shadow: Color32::from_rgba_premultiplied(0, 0, 0, 38),
        text: rgb(0x1B1B20),
        text_secondary: rgb(0x5B5B66),
        text_tertiary: rgb(0x8A8A96),
        accent: rgb(0x4B48D6),
        on_accent: rgb(0xFFFFFF),
        accent_soft: Color32::from_rgba_premultiplied(11, 10, 30, 36),
        hover: Color32::from_rgba_premultiplied(0, 0, 0, 13),
        pressed: Color32::from_rgba_premultiplied(0, 0, 0, 28),
        good: rgb(0x1F8A4C),
        warn: rgb(0xA86400),
        bad: rgb(0xC9342B),
        scrim: Color32::from_rgba_premultiplied(0, 0, 0, 64),
    };

    pub const DARK: Palette = Palette {
        dark: true,
        window: rgb(0x151518),
        surface: rgb(0x1C1C20),
        raised: rgb(0x25252A),
        overlay: rgb(0x2C2C32),
        hairline: Color32::from_rgba_premultiplied(26, 26, 26, 26),
        highlight: Color32::from_rgba_premultiplied(20, 20, 20, 20),
        shadow: Color32::from_rgba_premultiplied(0, 0, 0, 110),
        text: rgb(0xF2F2F5),
        text_secondary: rgb(0xA9A9B4),
        text_tertiary: rgb(0x74747F),
        accent: rgb(0x8583F2),
        on_accent: rgb(0x0E0E18),
        accent_soft: Color32::from_rgba_premultiplied(29, 29, 53, 56),
        hover: Color32::from_rgba_premultiplied(15, 15, 15, 15),
        pressed: Color32::from_rgba_premultiplied(30, 30, 30, 30),
        good: rgb(0x4CC38A),
        warn: rgb(0xE5A53A),
        bad: rgb(0xFF6B61),
        scrim: Color32::from_rgba_premultiplied(0, 0, 0, 128),
    };

    pub fn of(dark: bool) -> Palette {
        if dark {
            Palette::DARK
        } else {
            Palette::LIGHT
        }
    }

    /// Each kind of dump keeps one hue everywhere it appears.
    pub fn kind(&self, kind: DumpKind) -> Color32 {
        match (kind, self.dark) {
            (DumpKind::Phd | DumpKind::Hprof, false) => rgb(0x4B48D6),
            (DumpKind::Phd | DumpKind::Hprof, true) => rgb(0x8583F2),
            (DumpKind::Javacore, false) => rgb(0x0E8A9C),
            (DumpKind::Javacore, true) => rgb(0x45C2D4),
            (DumpKind::Snap, false) => rgb(0xC75B12),
            (DumpKind::Snap, true) => rgb(0xF2924D),
            (DumpKind::Core, false) => rgb(0xA83A8C),
            (DumpKind::Core, true) => rgb(0xDD7CC4),
        }
    }

    pub fn hairline_stroke(&self) -> Stroke {
        Stroke::new(1.0, self.hairline)
    }

    /// `a` over `b`, for tints that must end up opaque.
    pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
        let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
        Color32::from_rgba_premultiplied(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()), l(a.a(), b.a()))
    }

    pub fn fade(color: Color32, opacity: f32) -> Color32 {
        color.gamma_multiply(opacity.clamp(0.0, 1.0))
    }
}

/// The type scale. Size, line height and tracking travel together.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Type {
    /// The one large thing on a screen.
    Display,
    Title,
    /// Big numbers in stat tiles.
    Figure,
    Headline,
    Body,
    BodyStrong,
    Callout,
    CalloutStrong,
    Caption,
    /// Small capitals over a group.
    Overline,
    Mono,
    MonoSmall,
}

struct Spec {
    family: &'static str,
    size: f32,
    line: f32,
    tracking: f32,
}

pub const UI: &str = "ui";
pub const UI_SEMIBOLD: &str = "ui-semibold";
pub const DISPLAY: &str = "display";
pub const SMALL: &str = "small";
pub const SMALL_SEMIBOLD: &str = "small-semibold";
pub const MONO: &str = "mono";
const FAMILIES: [&str; 6] = [UI, UI_SEMIBOLD, DISPLAY, SMALL, SMALL_SEMIBOLD, MONO];

impl Type {
    fn spec(self) -> Spec {
        let s = |family, size, line, tracking| Spec { family, size, line, tracking };
        match self {
            Type::Display => s(DISPLAY, 26.0, 32.0, -0.45),
            Type::Title => s(DISPLAY, 19.0, 25.0, -0.25),
            Type::Figure => s(DISPLAY, 23.0, 28.0, -0.35),
            Type::Headline => s(UI_SEMIBOLD, 14.5, 20.0, -0.08),
            Type::Body => s(UI, 13.5, 19.0, 0.0),
            Type::BodyStrong => s(UI_SEMIBOLD, 13.5, 19.0, 0.0),
            Type::Callout => s(UI, 12.5, 17.0, 0.02),
            Type::CalloutStrong => s(UI_SEMIBOLD, 12.5, 17.0, 0.02),
            Type::Caption => s(SMALL, 11.5, 15.0, 0.1),
            Type::Overline => s(SMALL_SEMIBOLD, 10.5, 14.0, 0.55),
            Type::Mono => s(MONO, 12.5, 18.0, 0.0),
            Type::MonoSmall => s(MONO, 11.5, 16.0, 0.0),
        }
    }

    pub fn size(self) -> f32 {
        self.spec().size
    }

    pub fn line_height(self) -> f32 {
        self.spec().line
    }

    pub fn font(self) -> FontId {
        let s = self.spec();
        FontId::new(s.size, FontFamily::Name(s.family.into()))
    }

    pub fn format(self, color: Color32) -> TextFormat {
        let s = self.spec();
        TextFormat { font_id: self.font(), extra_letter_spacing: s.tracking, line_height: Some(s.line), color, ..Default::default() }
    }

    /// One run of text. `width` wraps; pass `f32::INFINITY` for a single line.
    pub fn job(self, text: &str, color: Color32, width: f32) -> LayoutJob {
        let text = if self == Type::Overline { text.to_uppercase() } else { text.to_owned() };
        let mut job = LayoutJob::single_section(text, self.format(color));
        job.wrap.max_width = width;
        job
    }

    /// One line, cut with an ellipsis if it does not fit.
    pub fn job_elided(self, text: &str, color: Color32, width: f32) -> LayoutJob {
        let mut job = self.job(text, color, width);
        job.wrap.max_rows = 1;
        job.wrap.break_anywhere = true;
        job.wrap.overflow_character = Some('…');
        job
    }

    pub fn galley(self, painter: &egui::Painter, text: &str, color: Color32, width: f32) -> Arc<Galley> {
        painter.layout_job(self.job(text, color, width))
    }

    pub fn galley_elided(self, painter: &egui::Painter, text: &str, color: Color32, width: f32) -> Arc<Galley> {
        painter.layout_job(self.job_elided(text, color, width))
    }
}

struct Face {
    file: &'static str,
    index: u32,
    /// Variable-font axes, when the file has them.
    coords: &'static [(&'static [u8; 4], f32)],
}

const fn face(file: &'static str) -> Face {
    Face { file, index: 0, coords: &[] }
}

/// Candidates per family, best first. The first file that exists wins.
fn candidates(family: &str) -> Vec<Face> {
    let var = |coords| Face { file: "SegUIVar.ttf", index: 0, coords };
    let mac = |index| Face { file: "/System/Library/Fonts/HelveticaNeue.ttc", index, coords: &[] };
    match family {
        UI => vec![var(&[(b"wght", 400.0), (b"opsz", 10.5)]), face("segoeui.ttf"), mac(0)],
        UI_SEMIBOLD => vec![var(&[(b"wght", 600.0), (b"opsz", 10.5)]), face("seguisb.ttf"), mac(10)],
        DISPLAY => vec![var(&[(b"wght", 600.0), (b"opsz", 36.0)]), face("seguisb.ttf"), mac(10)],
        SMALL => vec![var(&[(b"wght", 400.0), (b"opsz", 8.0)]), face("segoeui.ttf"), mac(0)],
        SMALL_SEMIBOLD => vec![var(&[(b"wght", 600.0), (b"opsz", 8.0)]), face("seguisb.ttf"), mac(10)],
        _ => vec![face("CascadiaMono.ttf"), face("consola.ttf"), Face { file: "/System/Library/Fonts/Menlo.ttc", index: 0, coords: &[] }],
    }
}

fn font_dir() -> std::path::PathBuf {
    std::env::var_os("WINDIR").or_else(|| std::env::var_os("SystemRoot")).map(std::path::PathBuf::from).unwrap_or_else(|| "C:\\Windows".into()).join("Fonts")
}

/// Register the six families. A family whose system font is missing falls back to the built-in
/// fonts, so the application always starts.
pub fn install_fonts(ctx: &egui::Context) {
    let defaults = FontDefinitions::default();
    let fallback = |mono: bool| defaults.families.get(if mono { &FontFamily::Monospace } else { &FontFamily::Proportional }).cloned().unwrap_or_default();
    let mut fonts = defaults.clone();
    let mut loaded: std::collections::HashMap<String, Vec<u8>> = Default::default();
    for family in FAMILIES {
        let mut names = Vec::new();
        for candidate in candidates(family) {
            let path = if candidate.file.starts_with('/') { candidate.file.into() } else { font_dir().join(candidate.file) };
            let key = path.to_string_lossy().into_owned();
            let bytes = match loaded.get(&key) {
                Some(bytes) => bytes.clone(),
                None => match std::fs::read(&path) {
                    Ok(bytes) => {
                        loaded.insert(key, bytes.clone());
                        bytes
                    }
                    Err(_) => continue,
                },
            };
            let mut data = FontData::from_owned(bytes);
            data.index = candidate.index;
            if !candidate.coords.is_empty() {
                data.tweak.coords = VariationCoords::new(candidate.coords.iter().map(|(tag, value)| (*tag, *value)));
            }
            let name = format!("tenure-{family}");
            fonts.font_data.insert(name.clone(), Arc::new(data));
            names.push(name);
            break;
        }
        names.extend(fallback(family == MONO));
        fonts.families.insert(FontFamily::Name(family.into()), names);
    }
    // egui's own widgets (text fields, tooltips) use the standard families: point them at ours.
    for (standard, ours) in [(FontFamily::Proportional, UI), (FontFamily::Monospace, MONO)] {
        if let Some(list) = fonts.families.get(&FontFamily::Name(ours.into())).cloned() {
            fonts.families.insert(standard, list);
        }
    }
    ctx.set_fonts(fonts);
}

/// Push the palette into egui's own style, for the few stock widgets in use (scroll bars, text
/// fields, tooltips).
pub fn apply(ctx: &egui::Context, pal: &Palette) {
    use egui::{CornerRadius, Margin, TextStyle};
    ctx.set_theme(if pal.dark { egui::Theme::Dark } else { egui::Theme::Light });
    ctx.global_style_mut(|style| {
        let v = &mut style.visuals;
        *v = if pal.dark { egui::Visuals::dark() } else { egui::Visuals::light() };
        v.panel_fill = pal.surface;
        v.window_fill = pal.overlay;
        v.extreme_bg_color = pal.raised;
        v.faint_bg_color = pal.hover;
        v.override_text_color = Some(pal.text);
        v.selection.bg_fill = pal.accent_soft;
        v.selection.stroke = Stroke::new(1.0, pal.accent);
        v.hyperlink_color = pal.accent;
        v.window_corner_radius = CornerRadius::same(12);
        v.menu_corner_radius = CornerRadius::same(10);
        v.window_stroke = pal.hairline_stroke();
        for w in [&mut v.widgets.noninteractive, &mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open] {
            w.corner_radius = CornerRadius::same(7);
            w.bg_stroke = pal.hairline_stroke();
            w.fg_stroke = Stroke::new(1.0, pal.text);
        }
        v.widgets.inactive.bg_fill = pal.raised;
        v.widgets.inactive.weak_bg_fill = pal.raised;
        v.widgets.hovered.bg_fill = Palette::mix(pal.raised, pal.text, 0.06);
        v.widgets.hovered.weak_bg_fill = v.widgets.hovered.bg_fill;
        v.widgets.active.bg_fill = Palette::mix(pal.raised, pal.text, 0.12);
        v.widgets.active.weak_bg_fill = v.widgets.active.bg_fill;
        style.spacing.item_spacing = egui::vec2(8.0, 8.0);
        style.spacing.button_padding = egui::vec2(12.0, 6.0);
        style.spacing.window_margin = Margin::same(14);
        style.spacing.scroll.bar_width = 8.0;
        style.spacing.scroll.floating = true;
        style.text_styles.insert(TextStyle::Body, Type::Body.font());
        style.text_styles.insert(TextStyle::Button, Type::BodyStrong.font());
        style.text_styles.insert(TextStyle::Small, Type::Caption.font());
        style.text_styles.insert(TextStyle::Heading, Type::Title.font());
        style.text_styles.insert(TextStyle::Monospace, Type::Mono.font());
        style.animation_time = 0.0; // motion comes from springs, not egui's timed easing
    });
}

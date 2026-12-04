//! The controls Tenure is built from. All painted here, so that press, hover and selection can
//! be driven by springs and respond on the press rather than the release.

use std::f32::consts::TAU;
use std::hash::Hash;

use egui::epaint::{PathShape, PathStroke, Shadow};
use egui::{pos2, vec2, Align2, Color32, CornerRadius, Id, Painter, Pos2, Rect, Response, Sense, Shape, Stroke, StrokeKind, Ui, UiBuilder, Vec2};
use tenure_core::DumpKind;

use crate::motion::{Motion, SpringParams, FADE, SNAPPY};
use crate::session::Action;
use crate::theme::{Palette, Type};

/// What every piece of interface needs while drawing: colours, springs, and somewhere to put
/// the things the user asked for. Drawing never changes application state directly.
pub struct Cx<'a> {
    pub pal: Palette,
    pub motion: &'a mut Motion,
    pub actions: &'a mut Vec<Action>,
}

/// Feedback on the way down must be immediate; the release can take its time.
const PRESS_DOWN: SpringParams = SpringParams::fade(0.09);

/// Hover and press amounts (0..1) for a response, sprung.
pub fn feedback(cx: &mut Cx, resp: &Response) -> (f32, f32) {
    let down = resp.is_pointer_button_down_on();
    let hover = cx.motion.to((resp.id, "hover"), (resp.hovered() || down) as u8 as f32, FADE);
    let press = cx.motion.to((resp.id, "press"), down as u8 as f32, if down { PRESS_DOWN } else { SNAPPY });
    (hover, press)
}

// ---------------------------------------------------------------------------------- text

pub fn label(ui: &mut Ui, text: &str, ty: Type, color: Color32) -> Response {
    let galley = ty.galley(ui.painter(), text, color, ui.available_width());
    let (rect, resp) = ui.allocate_exact_size(galley.size(), Sense::hover());
    ui.painter().galley(rect.min, galley, color);
    resp
}

/// One line, cut with an ellipsis; the full text is in the tooltip when it was cut.
pub fn label_elided(ui: &mut Ui, text: &str, ty: Type, color: Color32) -> Response {
    let galley = ty.galley_elided(ui.painter(), text, color, ui.available_width());
    let elided = galley.elided;
    let (rect, resp) = ui.allocate_exact_size(galley.size(), Sense::hover());
    ui.painter().galley(rect.min, galley, color);
    if elided {
        resp.on_hover_text(text)
    } else {
        resp
    }
}

/// Paint one line of text anchored at `pos`. Returns where it landed.
pub fn text(painter: &Painter, pos: Pos2, anchor: Align2, text: &str, ty: Type, color: Color32) -> Rect {
    text_in(painter, pos, anchor, text, ty, color, f32::INFINITY)
}

/// As [`text`], cut to `width` with an ellipsis.
pub fn text_in(painter: &Painter, pos: Pos2, anchor: Align2, text: &str, ty: Type, color: Color32, width: f32) -> Rect {
    let galley = if width.is_finite() { ty.galley_elided(painter, text, color, width) } else { ty.galley(painter, text, color, width) };
    let rect = anchor.anchor_size(pos, galley.size());
    painter.galley(rect.min, galley, color);
    rect
}

// ------------------------------------------------------------------------------- buttons

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonKind {
    /// The one thing to do next. At most one per region.
    Primary,
    Secondary,
    /// Text only; for actions that are available but not suggested.
    Quiet,
}

pub fn button(ui: &mut Ui, cx: &mut Cx, label: &str, kind: ButtonKind) -> Response {
    let pal = cx.pal;
    let galley = Type::BodyStrong.galley(ui.painter(), label, Color32::PLACEHOLDER, f32::INFINITY);
    let pad = if kind == ButtonKind::Quiet { vec2(8.0, 6.0) } else { vec2(14.0, 6.5) };
    let size = vec2(galley.size().x + pad.x * 2.0, (galley.size().y + pad.y * 2.0).max(30.0));
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), label));
    let (hover, press) = feedback(cx, &resp);
    if ui.is_rect_visible(rect) {
        let body = rect.scale_from_center(1.0 - 0.025 * press);
        let p = ui.painter();
        let radius = CornerRadius::same(8);
        let ink = match kind {
            ButtonKind::Primary => {
                let fill = Palette::mix(Palette::mix(pal.accent, Color32::WHITE, 0.08 * hover), Color32::BLACK, 0.16 * press);
                p.add(Shadow { offset: [0, 1], blur: 4, spread: 0, color: Palette::fade(pal.shadow, 0.6 * (1.0 - press)) }.as_shape(body, radius));
                p.rect_filled(body, radius, fill);
                p.hline(body.x_range().shrink(7.0), body.top() + 0.5, Stroke::new(1.0, Color32::from_white_alpha(46)));
                pal.on_accent
            }
            ButtonKind::Secondary => {
                let fill = Palette::mix(pal.raised, pal.text, 0.04 * hover + 0.07 * press);
                p.rect_filled(body, radius, fill);
                p.rect_stroke(body, radius, pal.hairline_stroke(), StrokeKind::Inside);
                pal.text
            }
            ButtonKind::Quiet => {
                p.rect_filled(body, radius, Palette::fade(pal.accent_soft, hover * 0.8 + press * 0.6));
                pal.accent
            }
        };
        if resp.has_focus() {
            p.rect_stroke(rect.expand(2.0), CornerRadius::same(10), Stroke::new(2.0, pal.accent), StrokeKind::Outside);
        }
        let at = body.center() - galley.size() / 2.0;
        p.galley_with_override_text_color(at, galley, ink);
    }
    resp
}

/// A switch. Flips on release; the knob travels on a spring.
pub fn toggle(ui: &mut Ui, cx: &mut Cx, label: &str, on: bool) -> Response {
    let pal = cx.pal;
    let (rect, resp) = ui.allocate_exact_size(vec2(36.0, 20.0), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Switch, ui.is_enabled(), on, label));
    let (hover, press) = feedback(cx, &resp);
    let t = cx.motion.to((resp.id, "on"), on as u8 as f32, SNAPPY);
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let off = Palette::mix(pal.raised, pal.text, 0.22 + 0.05 * hover);
        p.rect_filled(rect, CornerRadius::same(10), Palette::mix(off, pal.accent, t.clamp(0.0, 1.0)));
        // The knob widens while held, the way a physical switch gives before it flips.
        let knob_w = 16.0 + 4.0 * press;
        let x = egui::lerp(rect.left() + 2.0..=rect.right() - 2.0 - knob_w, t);
        let knob = Rect::from_min_size(pos2(x, rect.top() + 2.0), vec2(knob_w, 16.0));
        p.add(Shadow { offset: [0, 1], blur: 3, spread: 0, color: Color32::from_black_alpha(60) }.as_shape(knob, CornerRadius::same(8)));
        p.rect_filled(knob, CornerRadius::same(8), Color32::WHITE);
        if resp.has_focus() {
            p.rect_stroke(rect.expand(2.0), CornerRadius::same(12), Stroke::new(2.0, pal.accent), StrokeKind::Outside);
        }
    }
    resp
}

/// A segmented control. The selection is a raised pill that slides between segments; sending it
/// somewhere else while it is moving bends its path instead of restarting it.
pub fn segmented(ui: &mut Ui, cx: &mut Cx, salt: impl Hash + std::fmt::Debug, labels: &[&str], selected: &mut usize) -> bool {
    let pal = cx.pal;
    let id = Id::unique(salt);
    let galleys: Vec<_> = labels.iter().map(|l| Type::CalloutStrong.galley(ui.painter(), l, Color32::PLACEHOLDER, f32::INFINITY)).collect();
    let widths: Vec<f32> = galleys.iter().map(|g| g.size().x + 26.0).collect();
    let height = 30.0;
    let (rect, _) = ui.allocate_exact_size(vec2(widths.iter().sum::<f32>() + 4.0, height), Sense::hover());
    let mut changed = false;
    let mut cells = Vec::with_capacity(labels.len());
    let mut x = rect.left() + 2.0;
    for (i, w) in widths.iter().enumerate() {
        let cell = Rect::from_min_size(pos2(x, rect.top() + 2.0), vec2(*w, height - 4.0));
        let resp = ui.interact(cell, id.with(i), Sense::click());
        resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Tab, true, *selected == i, labels[i]));
        if resp.clicked() && *selected != i {
            *selected = i;
            changed = true;
        }
        cells.push((cell, resp));
        x += w;
    }
    if !ui.is_rect_visible(rect) {
        return changed;
    }
    let p = ui.painter().clone();
    p.rect_filled(rect, CornerRadius::same(9), Palette::mix(pal.surface, pal.text, if pal.dark { 0.10 } else { 0.07 }));
    let target = cells[(*selected).min(cells.len() - 1)].0;
    let first = !cx.motion.known((id, "x"));
    if first {
        cx.motion.set((id, "x"), target.left() - rect.left());
        cx.motion.set((id, "w"), target.width());
    }
    let px = cx.motion.to((id, "x"), target.left() - rect.left(), SNAPPY);
    let pw = cx.motion.to((id, "w"), target.width(), SNAPPY);
    let pill = Rect::from_min_size(pos2(rect.left() + px, target.top()), vec2(pw, target.height()));
    p.add(Shadow { offset: [0, 1], blur: 4, spread: 0, color: Palette::fade(pal.shadow, 0.7) }.as_shape(pill, CornerRadius::same(7)));
    p.rect_filled(pill, CornerRadius::same(7), if pal.dark { Palette::mix(pal.raised, pal.text, 0.10) } else { pal.raised });
    p.hline(pill.x_range().shrink(6.0), pill.top() + 0.5, Stroke::new(1.0, pal.highlight));
    for (i, ((cell, resp), galley)) in cells.iter().zip(galleys).enumerate() {
        let (hover, press) = feedback(cx, resp);
        let is = cx.motion.to((id, "ink", i), (*selected == i) as u8 as f32, FADE);
        let ink = Palette::mix(Palette::mix(pal.text_secondary, pal.text, hover.max(is)), pal.text_tertiary, press * (1.0 - is) * 0.6);
        if resp.has_focus() {
            p.rect_stroke(*cell, CornerRadius::same(7), Stroke::new(2.0, pal.accent), StrokeKind::Inside);
        }
        p.galley_with_override_text_color(cell.center() - galley.size() / 2.0, galley, ink);
    }
    changed
}

// --------------------------------------------------------------------------------- layers

/// A raised layer: solid fill, hairline, a highlight along the top edge, a soft shadow below.
pub fn card<R>(ui: &mut Ui, pal: &Palette, add: impl FnOnce(&mut Ui) -> R) -> R {
    let frame = egui::Frame::new()
        .fill(pal.raised)
        .corner_radius(CornerRadius::same(12))
        .stroke(pal.hairline_stroke())
        .shadow(Shadow { offset: [0, 2], blur: 10, spread: 0, color: Palette::fade(pal.shadow, if pal.dark { 0.5 } else { 0.35 }) })
        .inner_margin(egui::Margin::same(16));
    let out = frame.show(ui, add);
    let r = out.response.rect;
    ui.painter().hline(r.x_range().shrink(11.0), r.top() + 1.0, Stroke::new(1.0, pal.highlight));
    out.inner
}

pub fn hairline(ui: &mut Ui, pal: &Palette) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().hline(rect.x_range(), rect.center().y, pal.hairline_stroke());
}

/// A small coloured pill with a word in it.
pub fn badge(ui: &mut Ui, text: &str, color: Color32) -> Response {
    let galley = Type::Caption.galley(ui.painter(), text, color, f32::INFINITY);
    let (rect, resp) = ui.allocate_exact_size(galley.size() + vec2(14.0, 5.0), Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(9), Palette::fade(color, 0.14));
    ui.painter().galley(rect.center() - galley.size() / 2.0, galley, color);
    resp
}

// ---------------------------------------------------------------------------------- marks

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    /// Part of this event, and the evidence says so.
    Present,
    /// Probably part of this event; shown hollow until confirmed.
    Tentative,
    Missing,
}

pub fn kind_letter(kind: DumpKind) -> &'static str {
    match kind {
        DumpKind::Phd | DumpKind::Hprof => "H",
        DumpKind::Javacore => "J",
        DumpKind::Snap => "S",
        DumpKind::Core => "C",
    }
}

/// The four-up signature of a dump instance: which of heap, javacore, Snap and core it has.
pub fn kind_mark(p: &Painter, center: Pos2, size: f32, kind: DumpKind, mark: Mark, pal: &Palette, opacity: f32) {
    let rect = Rect::from_center_size(center, Vec2::splat(size));
    let radius = CornerRadius::same((size * 0.28).round() as u8);
    let hue = pal.kind(kind);
    let ink = match mark {
        Mark::Present => {
            p.rect_filled(rect, radius, Palette::fade(hue, opacity));
            if pal.dark {
                pal.window
            } else {
                Color32::WHITE
            }
        }
        Mark::Tentative => {
            p.rect_filled(rect, radius, Palette::fade(hue, 0.12 * opacity));
            p.rect_stroke(rect, radius, Stroke::new(1.5, Palette::fade(hue, opacity)), StrokeKind::Inside);
            hue
        }
        Mark::Missing => {
            p.rect_stroke(rect, radius, Stroke::new(1.0, Palette::fade(pal.text_tertiary, 0.45 * opacity)), StrokeKind::Inside);
            Palette::fade(pal.text_tertiary, 0.7)
        }
    };
    let font = egui::FontId::new(size * 0.6, egui::FontFamily::Name(crate::theme::SMALL_SEMIBOLD.into()));
    p.text(center + vec2(0.0, -0.5), Align2::CENTER_CENTER, kind_letter(kind), font, Palette::fade(ink, opacity));
}

fn arc(center: Pos2, radius: f32, from: f32, to: f32) -> Vec<Pos2> {
    let steps = (((to - from).abs() / TAU) * 64.0).ceil().max(2.0) as usize;
    (0..=steps).map(|i| from + (to - from) * i as f32 / steps as f32).map(|a| center + radius * vec2(a.cos(), a.sin())).collect()
}

/// A progress ring. `fraction` runs clockwise from twelve o'clock.
pub fn ring(p: &Painter, center: Pos2, radius: f32, width: f32, fraction: f32, color: Color32, track: Color32) {
    p.circle_stroke(center, radius, Stroke::new(width, track));
    let f = fraction.clamp(0.0, 1.0);
    if f > 0.001 {
        p.add(Shape::Path(PathShape::line(arc(center, radius, -TAU / 4.0, -TAU / 4.0 + TAU * f), PathStroke::new(width, color))));
    }
}

/// A ring segment that turns, for work whose length is not known.
pub fn spinner(p: &Painter, center: Pos2, radius: f32, width: f32, time: f64, color: Color32, track: Color32) {
    p.circle_stroke(center, radius, Stroke::new(width, track));
    let a = (time * 4.4) as f32 % TAU;
    p.add(Shape::Path(PathShape::line(arc(center, radius, a, a + TAU * 0.28), PathStroke::new(width, color))));
}

pub fn bar(p: &Painter, rect: Rect, fraction: f32, color: Color32, track: Color32) {
    let r = CornerRadius::same((rect.height() / 2.0).round() as u8);
    p.rect_filled(rect, r, track);
    let w = (rect.width() * fraction.clamp(0.0, 1.0)).max(rect.height().min(rect.width() * fraction.signum().max(0.0)));
    if fraction > 0.0 {
        p.rect_filled(Rect::from_min_size(rect.min, vec2(w, rect.height())), r, color);
    }
}

// ---------------------------------------------------------------------------------- icons

/// Line icons drawn on a 16-unit grid, so they stay crisp at any scale.
pub mod icon {
    use super::*;

    fn stroke(p: &Painter, c: Pos2, s: f32, color: Color32, pts: &[(f32, f32)], closed: bool) {
        let pts: Vec<Pos2> = pts.iter().map(|(x, y)| c + vec2(x - 8.0, y - 8.0) * (s / 16.0)).collect();
        let st = PathStroke::new((s / 16.0 * 1.5).max(1.2), color);
        p.add(Shape::Path(if closed { PathShape::closed_line(pts, st) } else { PathShape::line(pts, st) }));
    }

    pub fn folder(p: &Painter, c: Pos2, s: f32, color: Color32) {
        stroke(p, c, s, color, &[(1.5, 4.0), (1.5, 12.5), (14.5, 12.5), (14.5, 5.5), (8.0, 5.5), (6.5, 3.5), (1.5, 3.5)], true);
    }

    pub fn chevron(p: &Painter, c: Pos2, s: f32, color: Color32, open: f32) {
        // Rotates from pointing right (0) to pointing down (1).
        let a = open * TAU / 4.0;
        let rot = |x: f32, y: f32| (8.0 + (x - 8.0) * a.cos() - (y - 8.0) * a.sin(), 8.0 + (x - 8.0) * a.sin() + (y - 8.0) * a.cos());
        stroke(p, c, s, color, &[rot(6.0, 4.0), rot(10.0, 8.0), rot(6.0, 12.0)], false);
    }

    pub fn check(p: &Painter, c: Pos2, s: f32, color: Color32) {
        stroke(p, c, s, color, &[(3.5, 8.5), (6.5, 11.5), (12.5, 4.5)], false);
    }

    pub fn alert(p: &Painter, c: Pos2, s: f32, color: Color32) {
        stroke(p, c, s, color, &[(8.0, 2.0), (14.5, 13.5), (1.5, 13.5)], true);
        stroke(p, c, s, color, &[(8.0, 6.5), (8.0, 9.5)], false);
        p.circle_filled(c + vec2(0.0, 3.6) * (s / 16.0), s / 16.0, color);
    }

    pub fn cross(p: &Painter, c: Pos2, s: f32, color: Color32) {
        stroke(p, c, s, color, &[(4.0, 4.0), (12.0, 12.0)], false);
        stroke(p, c, s, color, &[(12.0, 4.0), (4.0, 12.0)], false);
    }

    pub fn arrow_down(p: &Painter, c: Pos2, s: f32, color: Color32) {
        stroke(p, c, s, color, &[(8.0, 2.5), (8.0, 12.5)], false);
        stroke(p, c, s, color, &[(4.0, 8.5), (8.0, 12.5), (12.0, 8.5)], false);
    }

    /// Points left: "back".
    pub fn back(p: &Painter, c: Pos2, s: f32, color: Color32) {
        stroke(p, c, s, color, &[(10.0, 3.5), (5.5, 8.0), (10.0, 12.5)], false);
    }

    pub fn search(p: &Painter, c: Pos2, s: f32, color: Color32) {
        let k = s / 16.0;
        p.circle_stroke(c + vec2(-1.0, -1.0) * k, 4.5 * k, Stroke::new((1.5 * k).max(1.2), color));
        stroke(p, c, s, color, &[(10.4, 10.4), (13.5, 13.5)], false);
    }

    /// Three sliders: settings.
    pub fn sliders(p: &Painter, c: Pos2, s: f32, color: Color32) {
        let k = s / 16.0;
        for (y, knob) in [(4.0, 10.5), (8.0, 5.0), (12.0, 9.0)] {
            stroke(p, c, s, color, &[(2.0, y), (14.0, y)], false);
            p.circle_filled(c + vec2(knob - 8.0, y - 8.0) * k, 2.2 * k, color);
        }
    }
}

/// The ring a focused control wears, so keyboard users always know where they are.
pub fn focus_ring(p: &Painter, rect: Rect, radius: u8, pal: &Palette) {
    p.rect_stroke(rect, CornerRadius::same(radius), Stroke::new(2.0, pal.accent), StrokeKind::Inside);
}

/// Content scrolling under a sticky header fades out at the edge instead of meeting a divider.
/// `color` is the layer behind; `down` fades from opaque at the top to clear at the bottom.
pub fn edge_fade(p: &Painter, rect: Rect, color: Color32, down: bool) {
    let mut mesh = egui::Mesh::default();
    let (a, b) = if down { (color, Color32::TRANSPARENT) } else { (Color32::TRANSPARENT, color) };
    mesh.colored_vertex(rect.left_top(), a);
    mesh.colored_vertex(rect.right_top(), a);
    mesh.colored_vertex(rect.left_bottom(), b);
    mesh.colored_vertex(rect.right_bottom(), b);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(1, 2, 3);
    p.add(Shape::mesh(mesh));
}

/// A one-line text field on a raised layer, with an icon and a clear button. Returns whether
/// the text changed.
pub fn search_field(ui: &mut Ui, cx: &mut Cx, salt: impl Hash + std::fmt::Debug, text: &mut String, hint: &str, width: f32) -> bool {
    let pal = cx.pal;
    let id = Id::unique(("search", salt));
    let (rect, _) = ui.allocate_exact_size(vec2(width, 32.0), Sense::hover());
    let focused = ui.memory(|m| m.has_focus(id.with("edit")));
    let focus = cx.motion.to((id, "focus"), focused as u8 as f32, FADE);
    let p = ui.painter().clone();
    p.rect_filled(rect, CornerRadius::same(8), pal.raised);
    p.rect_stroke(rect, CornerRadius::same(8), Stroke::new(1.0, Palette::mix(pal.hairline, pal.accent, focus)), StrokeKind::Inside);
    if focus > 0.01 {
        p.rect_stroke(rect.expand(2.0), CornerRadius::same(10), Stroke::new(2.0, Palette::fade(pal.accent, 0.35 * focus)), StrokeKind::Outside);
    }
    icon::search(&p, pos2(rect.left() + 16.0, rect.center().y), 14.0, pal.text_tertiary);
    let clear_w = if text.is_empty() { 0.0 } else { 28.0 };
    let field = Rect::from_min_max(pos2(rect.left() + 30.0, rect.top()), pos2(rect.right() - 6.0 - clear_w, rect.bottom()));
    let mut changed = false;
    ui.scope_builder(UiBuilder::new().max_rect(field).layout(egui::Layout::left_to_right(egui::Align::Center)), |ui| {
        let edit = egui::TextEdit::singleline(text)
            .id(id.with("edit"))
            .hint_text(egui::RichText::new(hint).color(pal.text_tertiary))
            .font(Type::Body.font())
            .text_color(pal.text)
            .frame(egui::Frame::NONE)
            .margin(egui::Margin::symmetric(0, 0))
            .desired_width(field.width());
        changed = ui.add(edit).changed();
    });
    if !text.is_empty() {
        let c = Rect::from_center_size(pos2(rect.right() - 18.0, rect.center().y), Vec2::splat(22.0));
        let resp = ui.interact(c, id.with("clear"), Sense::click());
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Clear"));
        let (hover, press) = feedback(cx, &resp);
        p.circle_filled(c.center(), 8.0, Palette::mix(Palette::fade(pal.text_tertiary, 0.35), pal.text_tertiary, hover * 0.5 + press * 0.5));
        icon::cross(&p, c.center(), 9.0, pal.raised);
        if resp.has_focus() {
            focus_ring(&p, c, 11, &pal);
        }
        if resp.clicked() {
            text.clear();
            changed = true;
        }
    }
    changed
}

/// A small inline busy mark with words beside it, for one region that is still loading.
pub fn loading(ui: &mut Ui, cx: &Cx, words: &str) {
    let pal = cx.pal;
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(vec2(16.0, 19.0), Sense::hover());
        spinner(ui.painter(), r.center(), 6.0, 1.8, ui.input(|i| i.time), pal.text_tertiary, Palette::fade(pal.text_tertiary, 0.25));
        label(ui, words, Type::Callout, pal.text_secondary);
    });
    ui.ctx().request_repaint_after(std::time::Duration::from_millis(33));
}

/// A square, quiet button holding one icon.
pub fn icon_button(ui: &mut Ui, cx: &mut Cx, label: &str, draw: impl FnOnce(&Painter, Pos2, f32, Color32)) -> Response {
    let pal = cx.pal;
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(28.0), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), label));
    let (hover, press) = feedback(cx, &resp);
    ui.painter().rect_filled(rect.scale_from_center(1.0 - 0.04 * press), CornerRadius::same(7), Palette::fade(pal.hover, hover + press));
    draw(ui.painter(), rect.center(), 15.0, Palette::mix(pal.text_secondary, pal.text, hover));
    if resp.has_focus() {
        ui.painter().rect_stroke(rect, CornerRadius::same(7), Stroke::new(2.0, pal.accent), StrokeKind::Inside);
    }
    resp.on_hover_text(label)
}

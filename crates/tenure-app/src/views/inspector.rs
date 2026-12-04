//! The inspector: one object, in a sheet along the right edge. It sits beside the view rather
//! than over it, so the list it was opened from stays usable. Following a reference retargets
//! the same sheet and remembers where it came from, so Back retraces the path.

use egui::{pos2, vec2, Align2, Rect, ScrollArea, Sense, Ui};
use tenure_core::report::ObjectRow;
use tenure_core::JobId;
use tenure_engine::{Answer, Query};

use super::{address, ViewState};
use crate::fmt;
use crate::session::{Action, Lookup, Session};
use crate::theme::{Palette, Type};
use crate::widgets::{self, icon, icon_button, label, label_elided, text, text_in, Cx};

pub const WIDTH: f32 = 384.0;

/// Paint the sheet into `rect` (already placed by the caller's spring).
pub fn show(ui: &mut Ui, cx: &mut Cx, session: &Session, state: &mut ViewState, rect: Rect, opacity: f32) {
    let pal = cx.pal;
    let Some((job, object)) = state.inspector.or(state.inspector_last) else { return };
    let p = ui.painter();
    // A floating layer: overlay fill, hairline, highlight on the top edge, soft shadow.
    p.add(egui::epaint::Shadow { offset: [0, 8], blur: 28, spread: 0, color: Palette::fade(pal.shadow, opacity * if pal.dark { 1.0 } else { 0.8 }) }.as_shape(rect, egui::CornerRadius::same(14)));
    p.rect_filled(rect, 14, pal.overlay);
    p.rect_stroke(rect, 14, pal.hairline_stroke(), egui::StrokeKind::Inside);
    p.hline(rect.x_range().shrink(13.0), rect.top() + 1.0, egui::Stroke::new(1.0, pal.highlight));

    let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(vec2(16.0, 14.0))).id_salt("inspector"));
    ui.set_clip_rect(rect.intersect(ui.clip_rect()));
    let ui = &mut ui;
    ui.spacing_mut().item_spacing = vec2(8.0, 6.0);

    let detail = ask(cx, session, job, Query::Inspect { object });
    // Header: back, what this is, close.
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        if !state.inspector_back.is_empty() && icon_button(ui, cx, "Back", icon::back).clicked() {
            if let Some(previous) = state.inspector_back.pop() {
                state.inspector = Some((job, previous));
                state.inspector_last = state.inspector;
            }
        }
        let close_w = 32.0;
        ui.allocate_ui_with_layout(vec2(ui.available_width() - close_w, 40.0), egui::Layout::top_down(egui::Align::Min), |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            match detail {
                Some(Answer::Detail(d)) => {
                    let (name, package) = fmt::class_parts(&d.row.class_name);
                    label_elided(ui, &name, Type::Headline, pal.text).on_hover_text(fmt::class(&d.row.class_name));
                    label_elided(ui, &if package.is_empty() { address(object) } else { format!("{} · {package}", address(object)) }, Type::Caption, pal.text_tertiary);
                }
                _ => {
                    label(ui, "Object", Type::Headline, pal.text);
                    label(ui, &address(object), Type::Caption, pal.text_tertiary);
                }
            }
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
            if icon_button(ui, cx, "Close", icon::cross).clicked() {
                cx.actions.push(Action::CloseInspector);
            }
        });
    });
    ui.add_space(2.0);
    widgets::hairline(ui, &pal);

    let top = ui.cursor().top();
    let mut follow = None;
    ScrollArea::vertical().id_salt(("inspector-body", object)).auto_shrink([false, false]).show(ui, |ui| {
        ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
        ui.add_space(8.0);
        let Some(answer) = detail else {
            widgets::loading(ui, cx, "Reading the object…");
            return;
        };
        let d = match answer {
            Answer::Detail(d) => d,
            Answer::Error(e) => {
                label(ui, e, Type::Callout, pal.bad);
                return;
            }
            _ => return,
        };
        // The two sizes that matter, side by side.
        ui.columns(2, |cols| {
            for (col, (name, value)) in cols.iter_mut().zip([("Keeps alive", d.row.retained), ("Its own size", d.row.shallow)]) {
                col.spacing_mut().item_spacing.y = 0.0;
                label(col, name, Type::Overline, pal.text_tertiary);
                label(col, &fmt::bytes(value), Type::Figure, pal.text);
            }
        });
        if let Some(text) = &d.text {
            section(ui, cx, "Text");
            let shown = if text.chars().count() > 400 { format!("{}…", text.chars().take(400).collect::<String>()) } else { text.clone() };
            egui::Frame::new().fill(Palette::mix(pal.overlay, pal.text, 0.04)).corner_radius(8).inner_margin(egui::Margin::same(10)).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                label(ui, &shown, Type::Mono, pal.text);
            });
        }
        if d.core_fields_read == Some(false) {
            note(ui, cx, "Field values are estimated: the system core did not cover this object.");
        }
        if let Some(source) = &d.array_source {
            note(ui, cx, source);
        }

        if !d.fields.is_empty() {
            // Arrays and classes list their outgoing references (#1, #2, …) rather than fields.
            let outgoing = d.fields.iter().all(|f| f.name.starts_with('#'));
            section(ui, cx, if outgoing { "References" } else if d.row.node_type == "Array" { "Elements" } else { "Fields" });
            for f in &d.fields {
                let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 38.0), if f.reference.is_some() { Sense::click() } else { Sense::hover() });
                resp.widget_info(|| egui::WidgetInfo::labeled(if f.reference.is_some() { egui::Role::Link } else { egui::Role::Label }, true, format!("{} = {}", f.name, f.value)));
                if !ui.is_rect_visible(rect) {
                    continue;
                }
                let p = ui.painter().clone();
                if f.reference.is_some() {
                    super::row_feedback(&p, cx, &resp, rect.expand2(vec2(6.0, 0.0)));
                }
                let value_w = (rect.width() * 0.5).min(200.0);
                let n = text_in(&p, pos2(rect.left(), rect.top() + 3.0), Align2::LEFT_TOP, &f.name, Type::Callout, pal.text, rect.width() - value_w - 10.0);
                text_in(&p, pos2(rect.left(), rect.top() + 21.0), Align2::LEFT_TOP, &short_type(&f.type_name), Type::Caption, pal.text_tertiary, rect.width() - value_w - 10.0);
                let ink = if f.reference.is_some() { pal.accent } else { pal.text_secondary };
                let vr = text_in(&p, pos2(rect.right(), rect.top() + 3.0), Align2::RIGHT_TOP, &f.value, Type::Mono, ink, value_w);
                if f.reference.is_some() {
                    text(&p, pos2(rect.right(), rect.top() + 21.0), Align2::RIGHT_TOP, "Open", Type::Caption, Palette::fade(pal.accent, 0.8));
                }
                if (vr.width() >= value_w - 1.0 || n.width() >= rect.width() - value_w - 11.0) && resp.hovered() {
                    resp.clone().on_hover_text(format!("{}: {}", f.name, f.value));
                }
                if resp.clicked() {
                    follow = f.reference;
                }
            }
            if d.fields.len() >= super::FIELD_CAP {
                note(ui, cx, &format!("Showing the first {}; this object has more.", fmt::count(super::FIELD_CAP as u64)));
            }
        }

        section(ui, cx, "Path from a GC root");
        match ask(cx, session, job, Query::RootPath { object }) {
            None => widgets::loading(ui, cx, "Finding the shortest path…"),
            Some(Answer::Objects(path)) if path.is_empty() => note(ui, cx, "No GC root reaches this object. It would be collected at the next garbage collection."),
            Some(Answer::Objects(path)) => {
                for (i, o) in path.iter().enumerate() {
                    if let Some(id) = path_row(ui, cx, o, i, i + 1 == path.len(), o.id == object) {
                        follow = Some(id);
                    }
                }
            }
            Some(Answer::Error(e)) => note(ui, cx, e),
            Some(_) => {}
        }

        section(ui, cx, "Referred to by");
        match ask(cx, session, job, Query::Referrers { object }) {
            None => widgets::loading(ui, cx, "Looking for referrers…"),
            Some(Answer::Objects(list)) if list.is_empty() => note(ui, cx, "Nothing in the heap refers to this object."),
            Some(Answer::Objects(list)) => {
                for o in list {
                    if let Some(id) = object_row(ui, cx, o) {
                        follow = Some(id);
                    }
                }
                if list.len() >= super::LIST_CAP {
                    note(ui, cx, &format!("Showing the first {}; more objects refer to this one.", fmt::count(super::LIST_CAP as u64)));
                }
            }
            Some(Answer::Error(e)) => note(ui, cx, e),
            Some(_) => {}
        }
        ui.add_space(12.0);
    });
    widgets::edge_fade(ui.painter(), Rect::from_min_size(pos2(rect.left() + 1.0, top), vec2(rect.width() - 2.0, 8.0)), pal.overlay, true);

    if let Some(id) = follow.filter(|id| *id != object) {
        state.inspector_back.push(object);
        state.inspector = Some((job, id));
        state.inspector_last = state.inspector;
    }
}

fn ask<'a>(cx: &mut Cx, session: &'a Session, job: JobId, query: Query) -> Option<&'a Answer> {
    match session.answers.get(job, &query) {
        Lookup::Ready(a) => Some(a),
        Lookup::Pending => None,
        Lookup::Unasked => {
            cx.actions.push(Action::Ask(job, query));
            None
        }
    }
}

fn section(ui: &mut Ui, cx: &Cx, title: &str) {
    ui.add_space(10.0);
    label(ui, title, Type::Overline, cx.pal.text_tertiary);
}

fn note(ui: &mut Ui, cx: &Cx, words: &str) {
    label(ui, words, Type::Callout, cx.pal.text_secondary);
}

/// `java/util/concurrent/ConcurrentHashMap` is long; in a field list the simple name says enough.
fn short_type(type_name: &str) -> String {
    let (name, _) = fmt::class_parts(type_name);
    name
}

/// One object in a list: class, how it is reached, what it keeps alive. Returns its id when
/// the user follows it.
fn object_row(ui: &mut Ui, cx: &mut Cx, o: &ObjectRow) -> Option<u64> {
    let pal = cx.pal;
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 38.0), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Link, true, format!("Open {}", fmt::class(&o.class_name))));
    let p = ui.painter().clone();
    super::row_feedback(&p, cx, &resp, rect.expand2(vec2(6.0, 0.0)));
    let size = text(&p, pos2(rect.right(), rect.top() + 3.0), Align2::RIGHT_TOP, &fmt::bytes(o.retained), Type::Callout, pal.text_secondary);
    let (name, _) = fmt::class_parts(&o.class_name);
    text_in(&p, pos2(rect.left(), rect.top() + 3.0), Align2::LEFT_TOP, &name, Type::Callout, pal.text, rect.width() - size.width() - 10.0);
    let how = match &o.via {
        Some(via) => format!("{} · through {via}", address(o.id)),
        None => address(o.id),
    };
    text_in(&p, pos2(rect.left(), rect.top() + 21.0), Align2::LEFT_TOP, &how, Type::Caption, pal.text_tertiary, rect.width());
    resp.clicked().then_some(o.id)
}

/// A step of the root path, drawn as a chain: a dot per object joined by a line.
fn path_row(ui: &mut Ui, cx: &mut Cx, o: &ObjectRow, index: usize, last: bool, here: bool) -> Option<u64> {
    let pal = cx.pal;
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 38.0), if here { Sense::hover() } else { Sense::click() });
    let p = ui.painter().clone();
    if !here {
        super::row_feedback(&p, cx, &resp, rect.expand2(vec2(6.0, 0.0)));
    }
    let x = rect.left() + 6.0;
    let dot = pos2(x, rect.top() + 11.0);
    if index > 0 {
        p.vline(x, rect.top()..=dot.y, egui::Stroke::new(1.5, Palette::fade(pal.text_tertiary, 0.5)));
    }
    if !last {
        p.vline(x, dot.y..=rect.bottom(), egui::Stroke::new(1.5, Palette::fade(pal.text_tertiary, 0.5)));
    }
    let color = if o.node_type == "Root" { pal.good } else if here { pal.accent } else { pal.text_tertiary };
    p.circle_filled(dot, if here { 4.5 } else { 3.5 }, color);
    let left = rect.left() + 20.0;
    let (name, _) = fmt::class_parts(&o.class_name);
    let title = if o.node_type == "Root" { format!("Root · {name}") } else { name };
    text_in(&p, pos2(left, rect.top() + 3.0), Align2::LEFT_TOP, &title, if here { Type::CalloutStrong } else { Type::Callout }, pal.text, rect.right() - left);
    let how = match &o.via {
        Some(via) => format!("{} · {via}", address(o.id)),
        None => address(o.id),
    };
    text_in(&p, pos2(left, rect.top() + 21.0), Align2::LEFT_TOP, &how, Type::Caption, pal.text_tertiary, rect.right() - left);
    (!here && resp.clicked()).then_some(o.id)
}

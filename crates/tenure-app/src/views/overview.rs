//! Overview: the size of the heap, what holds most of it, and which files this reading rests on.

use egui::{pos2, vec2, Align2, Rect, Sense, Ui};
use tenure_core::associate::{Grade, Role};
use tenure_core::report::Tone;
use tenure_core::DumpKind;

use super::ViewCx;
use crate::fmt;
use crate::motion::LAYOUT;
use crate::session::Action;
use crate::theme::{Palette, Type};
use crate::widgets::{self, badge, button, card, label, label_elided, text, text_in, ButtonKind, Cx, Mark};

pub fn show(ui: &mut Ui, cx: &mut Cx, v: &ViewCx) {
    let pal = cx.pal;
    ui.spacing_mut().item_spacing = vec2(14.0, 14.0);
    let totals = v.report.and_then(|r| r.totals.as_ref());
    let dash = "—".to_string();
    let tiles = [
        ("Heap", totals.map(|t| fmt::bytes(t.total_heap_size)).unwrap_or(dash.clone()), totals.and_then(|t| t.reachable_heap_size).map(|r| format!("{} reachable", fmt::bytes(r)))),
        ("Objects", totals.map(|t| fmt::count(t.instances + t.arrays)).unwrap_or(dash.clone()), totals.map(|t| format!("{} arrays", fmt::compact(t.arrays)))),
        ("Classes", totals.map(|t| fmt::count(t.classes)).unwrap_or(dash.clone()), None),
        ("GC roots", totals.map(|t| fmt::count(t.gc_roots)).unwrap_or(dash), v.report.and_then(|r| r.roots.as_ref()).map(|r| format!("{} thread roots", fmt::count(r.thread_roots)))),
    ];
    ui.columns(4, |cols| {
        for (col, (name, value, note)) in cols.iter_mut().zip(tiles) {
            card(col, &pal, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.set_min_width(ui.available_width());
                label(ui, name, Type::Overline, pal.text_tertiary);
                label_elided(ui, &value, Type::Figure, pal.text);
                label_elided(ui, note.as_deref().unwrap_or(" "), Type::Caption, pal.text_secondary);
            });
        }
    });

    let wide = ui.available_width() >= 780.0;
    if wide {
        ui.columns(2, |cols| {
            retainers(&mut cols[0], cx, v);
            inputs(&mut cols[1], cx, v);
        });
    } else {
        retainers(ui, cx, v);
        inputs(ui, cx, v);
    }

    if let Some(report) = v.report.filter(|r| !r.evidence.is_empty()) {
        card(ui, &pal, |ui| {
            ui.set_min_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 10.0;
            label(ui, "What the companions added", Type::Headline, pal.text);
            for e in &report.evidence {
                let color = match e.tone {
                    Tone::Good => pal.good,
                    Tone::Warning => pal.warn,
                    Tone::Error => pal.bad,
                    _ => pal.text_tertiary,
                };
                ui.horizontal_top(|ui| {
                    let (dot, _) = ui.allocate_exact_size(vec2(10.0, 19.0), Sense::hover());
                    ui.painter().circle_filled(dot.center(), 3.5, color);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 1.0;
                        label(ui, &e.title, Type::BodyStrong, pal.text);
                        label(ui, &e.detail, Type::Callout, pal.text_secondary);
                    });
                });
            }
        });
    }
}

/// The classes that hold the most memory, as bars that grow in when the numbers arrive.
fn retainers(ui: &mut Ui, cx: &mut Cx, v: &ViewCx) {
    let pal = cx.pal;
    card(ui, &pal, |ui| {
        ui.set_min_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 10.0;
        let Some(report) = v.report.filter(|r| !r.histogram.is_empty()) else {
            label(ui, "Holding the most memory", Type::Headline, pal.text);
            let msg = if v.run.is_some_and(|r| r.active()) { "Appears when the heap has been indexed." } else if v.run.is_some_and(|r| r.state == crate::session::RunState::Failed) { "The last analysis stopped before the heap was read, so there is nothing to show yet." } else { "Analyze this instance to see what holds its memory." };
            label(ui, msg, Type::Callout, pal.text_secondary);
            return;
        };
        let retained = report.retained_ready;
        let title = match (retained, v.stopped().is_some()) {
            (true, _) => "Holding the most memory",
            (false, false) => "Largest classes so far",
            (false, true) => "Largest classes by their own size",
        };
        label(ui, title, Type::Headline, pal.text);
        let size = |c: &tenure_core::report::ClassRow| if retained { c.retained.unwrap_or(c.shallow) } else { c.shallow };
        let mut rows: Vec<_> = report.histogram.iter().collect();
        rows.sort_by_key(|c| std::cmp::Reverse(size(c)));
        let top = rows.first().map(|c| size(c)).unwrap_or(1).max(1);
        let whole = report.totals.as_ref().map(|t| t.total_heap_size).unwrap_or(top);
        for (i, row) in rows.iter().take(6).enumerate() {
            let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::hover());
            let p = ui.painter();
            let (name, package) = fmt::class_parts(&row.class_name);
            let amount = fmt::bytes(size(row));
            let amount_rect = text(p, rect.right_top(), Align2::RIGHT_TOP, &amount, Type::BodyStrong, pal.text);
            let share = text(p, pos2(rect.right(), rect.top() + 20.0), Align2::RIGHT_TOP, &fmt::percent(size(row), whole), Type::Caption, pal.text_tertiary);
            let room = rect.width() - amount_rect.width().max(share.width()) - 14.0;
            text_in(p, rect.left_top(), Align2::LEFT_TOP, &name, Type::BodyStrong, pal.text, room);
            text_in(p, pos2(rect.left(), rect.top() + 20.0), Align2::LEFT_TOP, &package, Type::Caption, pal.text_tertiary, room);
            let grown = cx.motion.from(("retainer", v.view.id, retained, i), 0.0, size(row) as f32 / top as f32, LAYOUT);
            let track = Rect::from_min_size(pos2(rect.left(), rect.bottom() - 3.0), vec2(rect.width(), 3.0));
            widgets::bar(p, track, grown, pal.accent, Palette::mix(pal.raised, pal.text, 0.08));
        }
    });
}

/// The files this instance is made of, and why Tenure believes they belong together.
fn inputs(ui: &mut Ui, cx: &mut Cx, v: &ViewCx) {
    let pal = cx.pal;
    card(ui, &pal, |ui| {
        ui.set_min_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 10.0;
        label(ui, "Files from this event", Type::Headline, pal.text);
        let heap = v.view.grouping.heap.clone();
        for kind in [DumpKind::Phd, DumpKind::Javacore, DumpKind::Snap, DumpKind::Core] {
            let member = if kind.is_heap() {
                v.view.grouping.members.iter().find(|m| m.kind.is_heap() && m.role != Role::Alternate)
            } else {
                v.view.grouping.member(kind).filter(|m| m.role != Role::Alternate)
            };
            ui.horizontal_top(|ui| {
                let (slot, _) = ui.allocate_exact_size(vec2(22.0, 38.0), Sense::hover());
                let mark = match member {
                    Some(m) if m.grade == Grade::Confirmed => Mark::Present,
                    Some(_) => Mark::Tentative,
                    None => Mark::Missing,
                };
                widgets::kind_mark(ui.painter(), pos2(slot.left() + 10.0, slot.top() + 11.0), 20.0, member.map_or(kind, |m| m.kind), mark, &pal, 1.0);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    match member {
                        Some(m) => {
                            let name = m.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                            label_elided(ui, &name, Type::Mono, pal.text).on_hover_text(m.path.display().to_string());
                            label(ui, &m.reason, Type::Caption, pal.text_secondary);
                            if m.grade == Grade::Tentative {
                                if let Some(heap) = heap.clone().filter(|h| *h != m.path) {
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 4.0;
                                        badge(ui, "Probably the same event", pal.warn);
                                        if button(ui, cx, "Confirm", ButtonKind::Quiet).clicked() {
                                            cx.actions.push(Action::ConfirmSame { heap: heap.clone(), companion: m.path.clone() });
                                        }
                                        if button(ui, cx, "Not this event", ButtonKind::Quiet).clicked() {
                                            cx.actions.push(Action::SetApart { heap, companion: m.path.clone() });
                                        }
                                    });
                                }
                            }
                        }
                        None => {
                            label(ui, &format!("No {}", kind.noun()), Type::Body, pal.text_tertiary);
                            label(ui, missing_cost(kind), Type::Caption, pal.text_tertiary);
                        }
                    }
                });
            });
        }
    });
}

/// What the analysis goes without when a kind of file is missing.
fn missing_cost(kind: DumpKind) -> &'static str {
    match kind {
        DumpKind::Phd | DumpKind::Hprof => "Nothing can be analyzed until one arrives.",
        DumpKind::Javacore => "Without it there are no thread names, stacks or class loader names.",
        DumpKind::Snap => "Without it there is no trace of the moments before the dump.",
        DumpKind::Core => "Without it field names, array contents and exact roots are estimated.",
    }
}

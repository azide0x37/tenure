//! Suspects: the few things most likely to explain why the heap filled up, each said in plain
//! words with a way to look closer, followed by memory spent on nothing useful (duplicate
//! strings, empty collections, boxed numbers).

use egui::{pos2, vec2, Sense, Ui};
use tenure_core::report::{Suspect, WasteRow};

use super::{ViewCx, ViewState, DOMINATORS, HISTOGRAM};
use crate::fmt;
use crate::motion::LAYOUT;
use crate::session::Action;
use crate::theme::{Palette, Type};
use crate::widgets::{self, button, card, label, label_elided, ButtonKind, Cx};

pub fn show(ui: &mut Ui, cx: &mut Cx, v: &ViewCx, state: &mut ViewState) {
    let pal = cx.pal;
    if super::gate(ui, cx, v, "Suspects") {
        return;
    }
    let report = v.report.expect("gated");
    if !report.retained_ready {
        match v.stopped() {
            Some((title, why)) => super::waiting(ui, cx, title, &why),
            None => super::pending(
                ui,
                cx,
                "Looking for suspects",
                "Suspects are found once Tenure knows what each object keeps alive. The Histogram already lists every class by the memory its objects take up themselves.",
            ),
        }
        ui.vertical_centered(|ui| {
            if button(ui, cx, "Open Histogram", ButtonKind::Quiet).clicked() {
                cx.actions.push(Action::ShowTab(HISTOGRAM));
            }
        });
        return;
    }
    ui.spacing_mut().item_spacing = vec2(14.0, 14.0);
    let heap = v.heap_size();
    if report.suspects.is_empty() {
        super::waiting(ui, cx, "Nothing stands out", "No single object or class keeps an unusual share of the heap alive. If memory still ran out, the heap may simply be too small for the load; the Histogram shows where it went.");
    } else {
        // Suspects overlap (a list, the array inside it and the class that holds the list all
        // keep the same bytes alive), so their shares are never added up.
        let largest = report.suspects.iter().map(|s| s.retained).max().unwrap_or(0);
        let lead = if report.suspects.len() == 1 {
            format!("One suspect keeps {} of the heap alive.", fmt::percent(largest, heap))
        } else {
            format!("{} suspects. The largest keeps {} of the heap alive.", report.suspects.len(), fmt::percent(largest, heap))
        };
        label(ui, &lead, Type::Title, pal.text);
        for (i, s) in report.suspects.iter().enumerate() {
            suspect(ui, cx, v, state, i, s, heap);
        }
    }

    if let Some(waste) = &report.waste {
        ui.add_space(10.0);
        label(ui, "Memory spent on nothing useful", Type::Title, pal.text);
        if waste.total_wasted == 0 {
            label(ui, "No duplicate strings, empty collections or boxed numbers worth mentioning.", Type::Callout, pal.text_secondary);
            return;
        }
        label(
            ui,
            &format!("About {} ({} of the heap) could be saved without changing what the application does.", fmt::bytes(waste.total_wasted), fmt::percent(waste.total_wasted, heap)),
            Type::Callout,
            pal.text_secondary,
        );
        let groups: [(&str, &str, &str, &Vec<WasteRow>); 4] = [
            ("Duplicate strings", "The same text stored many times over. Interning or caching it keeps one copy.", "copies", &waste.duplicate_strings),
            ("Empty collections", "Collections created and never filled still carry their backing storage.", "empty", &waste.empty_collections),
            ("Over-allocated collections", "Backing arrays much larger than what they hold.", "collections", &waste.over_allocated),
            ("Boxed numbers", "Numbers wrapped in objects; a primitive would take a fraction of the space.", "objects", &waste.boxed_primitives),
        ];
        let present: Vec<_> = groups.iter().filter(|g| !g.3.is_empty()).collect();
        let wide = ui.available_width() >= 760.0 && present.len() > 1;
        let per_row = if wide { 2 } else { 1 };
        for pair in present.chunks(per_row) {
            if per_row == 2 {
                ui.columns(2, |cols| {
                    for (col, (title, why, unit, rows)) in cols.iter_mut().zip(pair.iter().copied()) {
                        waste_card(col, cx, title, why, unit, rows);
                    }
                });
            } else {
                let (title, why, unit, rows) = pair[0];
                waste_card(ui, cx, title, why, unit, rows);
            }
        }
    }
}

fn suspect(ui: &mut Ui, cx: &mut Cx, v: &ViewCx, state: &mut ViewState, i: usize, s: &Suspect, heap: u64) {
    let pal = cx.pal;
    card(ui, &pal, |ui| {
        ui.set_min_width(ui.available_width());
        ui.spacing_mut().item_spacing = vec2(8.0, 4.0);
        let (name, package) = fmt::class_parts(&s.class_name);
        ui.horizontal_top(|ui| {
            let figure_w = 150.0;
            ui.allocate_ui_with_layout(vec2(ui.available_width() - figure_w - 12.0, 64.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                label(ui, &format!("Suspect {}", i + 1), Type::Overline, pal.text_tertiary);
                label_elided(ui, &name, Type::Title, pal.text);
                if !package.is_empty() {
                    label_elided(ui, &package, Type::Caption, pal.text_tertiary);
                }
            });
            ui.with_layout(egui::Layout::top_down(egui::Align::Max), |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                label(ui, "Keeps alive", Type::Overline, pal.text_tertiary);
                label(ui, &fmt::bytes(s.retained), Type::Figure, pal.text);
                label(ui, &format!("{} of the heap", fmt::percent(s.retained, heap)), Type::Caption, pal.text_secondary);
            });
        });
        ui.add_space(6.0);
        let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), 6.0), Sense::hover());
        let grown = cx.motion.from(("suspect-bar", v.view.id, i), 0.0, s.retained as f32 / heap.max(1) as f32, LAYOUT);
        widgets::bar(ui.painter(), bar, grown, pal.accent, Palette::mix(pal.raised, pal.text, 0.08));
        ui.add_space(8.0);
        // Prose reads best at a measure of about 90 characters, however wide the window.
        let measure = ui.available_width().min(760.0);
        ui.allocate_ui(vec2(measure, 0.0), |ui| label(ui, &s.description, Type::Body, pal.text));
        if let Some(point) = &s.accumulation_point {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                label(ui, "Memory piles up in", Type::Callout, pal.text_secondary);
                label_elided(ui, &fmt::class(point), Type::Mono, pal.text);
            });
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            match (s.object_id, v.job()) {
                (Some(object), Some(job)) => {
                    if button(ui, cx, "Inspect object", ButtonKind::Secondary).clicked() {
                        cx.actions.push(Action::Inspect(job, object));
                    }
                    if button(ui, cx, "Show in Dominators", ButtonKind::Quiet).clicked() {
                        state.dominators.reveal = Some(object);
                        cx.actions.push(Action::ShowTab(DOMINATORS));
                    }
                }
                _ => {
                    // A class-wide suspect: many objects together. The Histogram lists them.
                    if button(ui, cx, "Show instances", ButtonKind::Secondary).clicked() {
                        state.histogram.selected = Some(s.class_name.clone());
                        state.histogram.filter.clear();
                        state.histogram.reveal = true;
                        cx.actions.push(Action::ShowTab(HISTOGRAM));
                    }
                }
            }
        });
    });
}

fn waste_card(ui: &mut Ui, cx: &mut Cx, title: &str, why: &str, unit: &str, rows: &[WasteRow]) {
    let pal = cx.pal;
    card(ui, &pal, |ui| {
        ui.set_min_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 4.0;
        let total: u64 = rows.iter().map(|r| r.wasted_bytes).sum();
        ui.horizontal(|ui| {
            ui.allocate_ui_with_layout(vec2(ui.available_width() - 90.0, 20.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                label_elided(ui, title, Type::Headline, pal.text);
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                label(ui, &fmt::bytes(total), Type::Headline, pal.text);
            });
        });
        label(ui, why, Type::Caption, pal.text_secondary);
        ui.add_space(6.0);
        for row in rows.iter().take(8) {
            let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 38.0), Sense::hover());
            let p = ui.painter();
            let amount = widgets::text(p, rect.right_top() + vec2(0.0, 2.0), egui::Align2::RIGHT_TOP, &fmt::bytes(row.wasted_bytes), Type::BodyStrong, pal.text);
            let room = rect.width() - amount.width() - 16.0;
            let shown = if row.label.contains('/') && !row.label.starts_with('"') { fmt::class(&row.label) } else { row.label.clone() };
            let r = widgets::text_in(p, rect.left_top() + vec2(0.0, 2.0), egui::Align2::LEFT_TOP, &shown, if row.label.starts_with('"') { Type::Mono } else { Type::Body }, pal.text, room);
            widgets::text(p, pos2(rect.left(), rect.top() + 21.0), egui::Align2::LEFT_TOP, &format!("{} {unit}", fmt::count(row.count)), Type::Caption, pal.text_tertiary);
            if r.width() >= room - 1.0 {
                resp.on_hover_text(shown);
            }
        }
        if rows.len() > 8 {
            label(ui, &format!("and {} more", rows.len() - 8), Type::Caption, pal.text_tertiary);
        }
    });
}

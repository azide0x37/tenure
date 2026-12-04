//! Histogram: every class in the heap, how many instances it has, what they take up themselves
//! and what they keep alive. Real heaps have tens of thousands of classes, so the sorted and
//! filtered order is worked out once per change and only the rows on screen are drawn.

use egui::{pos2, vec2, Align2, Rect, ScrollArea, Sense, Ui};
use tenure_core::report::ClassRow;
use tenure_engine::{Answer, Query};

use super::{cell_text, class_cell, fit, header_row, row_feedback, share_cell, Cells, Column, Give, ViewCx};
use crate::fmt;
use crate::motion::{LAYOUT, SNAPPY};
use crate::session::{Action, Lookup};
use crate::theme::{Palette, Type};
use crate::widgets::{self, icon, icon_button, label, text, Cx};

const ROW: f32 = 34.0;
const CLASS: usize = 0;
const INSTANCES: usize = 1;
const SHALLOW: usize = 2;
const RETAINED: usize = 3;
const SHARE: usize = 4;
/// Beside the inspector the bar goes first, then the shallow size, then the instance count.
const GIVE: [Give; 3] = [Give::Narrow(SHARE, 52.0), Give::Drop(SHALLOW), Give::Drop(INSTANCES)];

const COLS: [Column; 5] = [
    Column { title: "Class", width: 0.0, right: false },
    Column { title: "Instances", width: 92.0, right: true },
    Column { title: "Shallow", width: 92.0, right: true },
    Column { title: "Retained", width: 92.0, right: true },
    Column { title: "Share of heap", width: 136.0, right: false },
];

pub struct State {
    pub filter: String,
    pub sort: usize,
    pub descending: bool,
    /// The class whose largest instances are listed below the table.
    pub selected: Option<String>,
    /// Bring the selected row into view on the next frame (it was chosen elsewhere).
    pub reveal: bool,
    cache: Cache,
}

impl Default for State {
    fn default() -> Self {
        State { filter: String::new(), sort: RETAINED, descending: true, selected: None, reveal: false, cache: Cache::default() }
    }
}

/// The visible order, kept until the report, the filter or the sort changes.
#[derive(Default)]
struct Cache {
    report: usize,
    /// Lower-cased dotted names, built once per report so typing in the filter stays instant.
    lower: Vec<String>,
    key: Option<(usize, String, usize, bool)>,
    rows: Vec<u32>,
}

impl Cache {
    fn refresh(&mut self, report_key: usize, histogram: &[ClassRow], filter: &str, sort: usize, descending: bool) {
        if self.report != report_key || self.lower.len() != histogram.len() {
            self.report = report_key;
            self.lower = histogram.iter().map(|c| fmt::class(&c.class_name).to_lowercase()).collect();
            self.key = None;
        }
        let key = (report_key, filter.to_string(), sort, descending);
        if self.key.as_ref() == Some(&key) {
            return;
        }
        let needle = filter.trim().to_lowercase().replace('/', ".");
        let mut rows: Vec<u32> = (0..histogram.len() as u32).filter(|&i| needle.is_empty() || self.lower[i as usize].contains(&needle)).collect();
        let by = |c: &ClassRow| match sort {
            INSTANCES => c.instances,
            SHALLOW => c.shallow,
            _ => c.retained.unwrap_or(c.shallow),
        };
        if sort == CLASS {
            rows.sort_by(|&a, &b| self.lower[a as usize].cmp(&self.lower[b as usize]));
        } else {
            // Stable on name so equal sizes do not shuffle when the direction flips.
            rows.sort_by(|&a, &b| by(&histogram[a as usize]).cmp(&by(&histogram[b as usize])).then_with(|| self.lower[b as usize].cmp(&self.lower[a as usize])));
        }
        if descending {
            rows.reverse();
        }
        self.rows = rows;
        self.key = Some(key);
    }
}

pub fn show(ui: &mut Ui, cx: &mut Cx, v: &ViewCx, state: &mut State) {
    let pal = cx.pal;
    if super::gate(ui, cx, v, "Classes") {
        return;
    }
    let report = v.report.expect("gated");
    if report.histogram.is_empty() {
        if v.run.is_some_and(|r| r.active()) {
            super::pending(ui, cx, "Indexing classes and objects", "Every class appears here with its instances and sizes as soon as the heap has been indexed.");
        } else {
            super::waiting(ui, cx, "No classes", "This heap dump lists no classes. It may be empty or cut off; the Evidence tab says what was read.");
        }
        return;
    }
    let retained = report.retained_ready;
    // Before retained sizes exist the table is ordered by what is known.
    let effective = if state.sort == RETAINED && !retained { SHALLOW } else { state.sort };
    state.cache.refresh(v.report_key(), &report.histogram, &state.filter, effective, state.descending);

    // Controls.
    ui.spacing_mut().item_spacing = vec2(12.0, 8.0);
    ui.horizontal(|ui| {
        widgets::search_field(ui, cx, "histogram", &mut state.filter, "Filter classes", 300.0);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let total = report.histogram.len() as u64;
            let shown = state.cache.rows.len() as u64;
            let words = if shown == total { format!("{} classes", fmt::count(total)) } else { format!("{} of {} classes", fmt::count(shown), fmt::count(total)) };
            label(ui, &words, Type::Callout, pal.text_secondary);
        });
    });
    if !retained && v.stopped().is_some() {
        // Nothing more is coming (the note above the tabs says why): no ring, no "until then".
        label(ui, "Retained sizes were not worked out for this dump. The list is ordered by shallow size: what each class's objects take up themselves.", Type::Callout, pal.text_secondary);
    } else if !retained {
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(12.0, 17.0), Sense::hover());
            widgets::spinner(ui.painter(), r.center(), 5.0, 1.6, ui.input(|i| i.time), pal.accent, Palette::fade(pal.text_tertiary, 0.25));
            label(ui, "Retained sizes are still being worked out. Until then the list is ordered by shallow size: what each class's objects take up themselves.", Type::Callout, pal.text_secondary);
        });
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(33));
    }

    // The table, and beneath it the selected class's largest instances, opening on a spring.
    let open = cx.motion.to(("hist-detail", v.view.id), state.selected.is_some() as u8 as f32, LAYOUT);
    let detail_h = 252.0 * open.clamp(0.0, 1.0);
    let fitted = fit(ui.available_width(), &COLS, &GIVE, 220.0);
    let defs: Vec<Column> = fitted.iter().map(|c| c.1).collect();
    let sorted_at = fitted.iter().position(|c| c.0 == effective).unwrap_or(usize::MAX);
    if let Some(clicked) = header_row(ui, cx, "hist", &defs, Some((sorted_at, state.descending))) {
        let col = fitted[clicked].0.min(RETAINED);
        if col == RETAINED && !retained {
            // Not sortable yet; the mark stays where the order really comes from.
        } else if col == effective {
            state.descending = !state.descending;
        } else {
            state.sort = col;
            state.descending = col != CLASS;
        }
    }
    let list_h = (ui.available_height() - detail_h - if detail_h > 1.0 { 12.0 } else { 0.0 }).max(ROW * 2.0);
    let top = ui.cursor().top();
    let full_w = ui.available_width();
    if state.cache.rows.is_empty() {
        ui.allocate_ui(vec2(full_w, list_h), |ui| {
            ui.set_min_height(list_h);
            super::waiting(ui, cx, "No class matches", &format!("Nothing in this heap is called \u{201c}{}\u{201d}. Filters match any part of the class or package name.", state.filter.trim()));
        });
    } else {
        rows(ui, cx, v, state, list_h, &fitted);
    }
    widgets::edge_fade(ui.painter(), Rect::from_min_size(pos2(ui.max_rect().left(), top), vec2(full_w, 8.0)), pal.surface, true);

    if detail_h > 0.5 {
        ui.add_space(12.0 * open.clamp(0.0, 1.0));
        let rect = Rect::from_min_size(ui.cursor().min, vec2(full_w, detail_h));
        ui.allocate_rect(rect, Sense::hover());
        let shown = state.selected.clone().or_else(|| state_last(ui, v));
        if let Some(class) = shown {
            remember_last(ui, v, &class);
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_size(rect.min, vec2(full_w, 252.0))));
            child.set_clip_rect(rect.intersect(ui.clip_rect()));
            child.set_opacity(open.clamp(0.0, 1.0));
            detail(&mut child, cx, v, state, &class);
        }
    }
}

/// The class shown in the detail panel while it closes, so it leaves with its content.
fn state_last(ui: &Ui, v: &ViewCx) -> Option<String> {
    ui.data(|d| d.get_temp::<String>(egui::Id::unique(("hist-last", v.view.id))))
}

fn remember_last(ui: &Ui, v: &ViewCx, class: &str) {
    ui.data_mut(|d| d.insert_temp(egui::Id::unique(("hist-last", v.view.id)), class.to_string()));
}

fn rows(ui: &mut Ui, cx: &mut Cx, v: &ViewCx, state: &mut State, height: f32, fitted: &[(usize, Column)]) {
    let pal = cx.pal;
    let report = v.report.expect("gated");
    let retained = report.retained_ready;
    let heap = v.heap_size().max(1);
    let selected_index = state.selected.as_ref().and_then(|s| state.cache.rows.iter().position(|&i| report.histogram[i as usize].class_name == *s));
    let mut scroll = ScrollArea::vertical().id_salt(("hist-rows", v.view.id)).auto_shrink([false, false]).max_height(height);
    if state.reveal {
        state.reveal = false;
        if let Some(i) = selected_index {
            scroll = scroll.vertical_scroll_offset((i as f32 * ROW - height / 3.0).max(0.0));
        }
    }
    let mut clicked = None;
    scroll.show_viewport(ui, |ui, viewport| {
        let total = state.cache.rows.len();
        ui.set_height(ROW * total as f32);
        let origin = ui.max_rect().min;
        let width = ui.available_width();
        let p = ui.painter().clone();
        // The selection is one pill that travels to the chosen row.
        if let Some(i) = selected_index {
            let target = i as f32 * ROW;
            if !cx.motion.known(("hist-sel", v.view.id)) {
                cx.motion.set(("hist-sel", v.view.id), target);
            }
            let y = cx.motion.to(("hist-sel", v.view.id), target, SNAPPY);
            p.rect_filled(Rect::from_min_size(origin + vec2(-8.0, y), vec2(width + 16.0, ROW)), 7, pal.accent_soft);
        }
        let first = (viewport.min.y / ROW).floor().max(0.0) as usize;
        let last = ((viewport.max.y / ROW).ceil() as usize + 1).min(total);
        for slot in first..last {
            let index = state.cache.rows[slot] as usize;
            let row = &report.histogram[index];
            let rect = Rect::from_min_size(origin + vec2(0.0, slot as f32 * ROW), vec2(width, ROW));
            let hit = rect.expand2(vec2(8.0, 0.0));
            let resp = ui.interact(hit, ui.scope_id().with(("hist-row", index)), Sense::click());
            resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Row, true, selected_index == Some(slot), fmt::class(&row.class_name)));
            row_feedback(&p, cx, &resp, hit);
            let cells = Cells::new(rect, fitted);
            if let Some(c) = cells.get(CLASS) {
                class_cell(ui, &p, c, &row.class_name, Type::Body, &pal, Some(&resp));
            }
            if let Some(c) = cells.get(INSTANCES) {
                cell_text(&p, c, true, &fmt::count(row.instances), Type::Body, pal.text_secondary);
            }
            if let Some(c) = cells.get(SHALLOW) {
                cell_text(&p, c, true, &fmt::bytes(row.shallow), Type::Body, pal.text_secondary);
            }
            match row.retained.filter(|_| retained) {
                Some(r) => {
                    if let Some(c) = cells.get(RETAINED) {
                        cell_text(&p, c, true, &fmt::bytes(r), Type::BodyStrong, pal.text);
                    }
                    if let Some(c) = cells.get(SHARE) {
                        let grown = cx.motion.from(("hist-share", v.view.id, index), 0.0, r as f32 / heap as f32, LAYOUT);
                        share_cell(&p, c, r, heap, grown, &pal);
                    }
                }
                None => {
                    if let Some(c) = cells.get(RETAINED) {
                        cell_text(&p, c, true, "—", Type::Body, pal.text_tertiary);
                    }
                }
            }
            if resp.clicked() {
                clicked = Some(row.class_name.clone());
            }
        }
    });
    if let Some(class) = clicked {
        state.selected = if state.selected.as_deref() == Some(&class) { None } else { Some(class) };
    }
}

/// The largest instances of the selected class, each opening the inspector.
fn detail(ui: &mut Ui, cx: &mut Cx, v: &ViewCx, state: &mut State, class: &str) {
    let pal = cx.pal;
    let full = ui.max_rect();
    ui.painter().rect_filled(full, 12, pal.raised);
    ui.painter().rect_stroke(full, 12, pal.hairline_stroke(), egui::StrokeKind::Inside);
    ui.painter().hline(full.x_range().shrink(11.0), full.top() + 1.0, egui::Stroke::new(1.0, pal.highlight));
    let inner = full.shrink2(vec2(16.0, 12.0));
    let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(inner));
    let ui = &mut ui;
    ui.spacing_mut().item_spacing = vec2(8.0, 4.0);
    let (name, package) = fmt::class_parts(class);
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.set_width(ui.available_width() - 40.0);
            widgets::label_elided(ui, &format!("Largest {name} instances"), Type::Headline, pal.text);
            widgets::label_elided(ui, if package.is_empty() { "Ordered by what each one keeps alive" } else { &package }, Type::Caption, pal.text_tertiary);
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if icon_button(ui, cx, "Close", icon::cross).clicked() {
                state.selected = None;
            }
        });
    });
    ui.add_space(4.0);
    let Some(job) = v.job() else {
        let note = if v.stopped().is_some() {
            "Individual instances cannot be listed: the analysis did not get as far as the objects themselves."
        } else {
            "Individual instances can be listed once the analysis has finished working out what each object keeps alive."
        };
        label(ui, note, Type::Callout, pal.text_secondary);
        return;
    };
    let query = Query::Instances { class_name: class.to_string(), limit: 50 };
    let objects = match v.session.answers.get(job, &query) {
        Lookup::Unasked => {
            cx.actions.push(Action::Ask(job, query));
            widgets::loading(ui, cx, "Finding the largest instances…");
            return;
        }
        Lookup::Pending => {
            widgets::loading(ui, cx, "Finding the largest instances…");
            return;
        }
        Lookup::Ready(Answer::Objects(objects)) => objects,
        Lookup::Ready(Answer::Error(e)) => {
            label(ui, e, Type::Callout, pal.bad);
            return;
        }
        Lookup::Ready(_) => return,
    };
    if objects.is_empty() {
        label(ui, "No instances of this class are in the heap dump.", Type::Callout, pal.text_secondary);
        return;
    }
    let all = [
        Column { title: "Object", width: 0.0, right: false },
        Column { title: "Shallow", width: 92.0, right: true },
        Column { title: "Retained", width: 92.0, right: true },
        Column { title: "Share of heap", width: 136.0, right: false },
    ];
    let fitted = fit(ui.available_width(), &all, &[Give::Narrow(3, 52.0), Give::Drop(1)], 200.0);
    let defs: Vec<Column> = fitted.iter().map(|c| c.1).collect();
    header_row(ui, cx, "hist-detail", &defs, None);
    let heap = v.heap_size().max(1);
    let fade_top = ui.cursor().top();
    ScrollArea::vertical().id_salt(("hist-instances", class)).auto_shrink([false, false]).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        for o in objects {
            let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::click());
            resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("Inspect {}", super::address(o.id))));
            if !ui.is_rect_visible(rect) {
                continue;
            }
            let p = ui.painter().clone();
            row_feedback(&p, cx, &resp, rect.expand2(vec2(6.0, 0.0)));
            let cells = Cells::new(rect, &fitted);
            if let Some(c) = cells.get(0) {
                let a = text(&p, pos2(c.left(), c.center().y), Align2::LEFT_CENTER, &super::address(o.id), Type::Mono, pal.text);
                if let Some(via) = &o.via {
                    let room = c.right() - a.right() - 10.0;
                    if room > 40.0 {
                        widgets::text_in(&p, pos2(a.right() + 10.0, c.center().y), Align2::LEFT_CENTER, via, Type::Caption, pal.text_tertiary, room);
                    }
                }
            }
            if let Some(c) = cells.get(1) {
                cell_text(&p, c, true, &fmt::bytes(o.shallow), Type::Body, pal.text_secondary);
            }
            if let Some(c) = cells.get(2) {
                cell_text(&p, c, true, &fmt::bytes(o.retained), Type::BodyStrong, pal.text);
            }
            if let Some(c) = cells.get(3) {
                share_cell(&p, c, o.retained, heap, o.retained as f32 / heap as f32, &pal);
            }
            if resp.clicked() {
                cx.actions.push(Action::Inspect(job, o.id));
            }
        }
    });
    widgets::edge_fade(ui.painter(), Rect::from_min_size(pos2(inner.left(), fade_top), vec2(inner.width(), 6.0)), pal.raised, true);
}

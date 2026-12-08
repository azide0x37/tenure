//! Query: HeapQL, the analyzer's SQL-like language, for questions the other views do not ask.
//! Tables are `class_histogram`, `instances`, `dominator_tree` and `leak_suspects`; sizes can be
//! written as `1KB`, `4MB`, `1GB`. Results come back a page at a time.

use egui::{pos2, vec2, Id, Key, Modifiers, Rect, ScrollArea, Sense, Ui};
use tenure_core::report::QueryTable;
use tenure_engine::{Answer, Query};

use super::{cell_text, columns, row_feedback, Column, ViewCx};
use crate::fmt;
use crate::session::{Action, Lookup};
use crate::theme::{Palette, Type};
use crate::widgets::{self, button, label, ButtonKind, Cx};

const PAGE: u64 = 100;
const ROW: f32 = 30.0;

pub const EXAMPLES: [(&str, &str); 4] = [
    ("Largest classes", "SELECT class_name, instance_count, retained_size\nFROM class_histogram\nORDER BY retained_size DESC\nLIMIT 25"),
    ("Maps over 1 MB", "SELECT object_id, class_name, retained_size\nFROM instances\nWHERE class_name LIKE '%HashMap%' AND retained_size > 1MB\nORDER BY retained_size DESC"),
    ("Memory by kind of object", "SELECT node_type, COUNT(*) AS objects, SUM(retained_size) AS retained\nFROM instances\nGROUP BY node_type\nORDER BY retained DESC"),
    ("Leak suspects", "SELECT class_name, retained_size, retained_percentage, description\nFROM leak_suspects"),
];

pub struct State {
    pub text: String,
    /// The statement that was run, and the page being looked at, counted from 1 as shown (the
    /// engine counts from 0).
    pub ran: Option<(String, u64)>,
}

impl Default for State {
    fn default() -> Self {
        State { text: EXAMPLES[0].1.to_string(), ran: None }
    }
}

impl State {
    /// Run `text` now (used by `--query` for screenshots).
    pub fn run(&mut self, text: &str) {
        self.text = text.to_string();
        self.ran = Some((text.trim().to_string(), 1));
    }
}

pub fn show(ui: &mut Ui, cx: &mut Cx, v: &ViewCx, state: &mut State) {
    let pal = cx.pal;
    let job = v.job();
    ui.spacing_mut().item_spacing = vec2(10.0, 10.0);

    // The answer to what was last run, if any: its error is shown beside the editor.
    let current = state.ran.as_ref().map(|(text, page)| Query::HeapQl { text: text.clone(), page: page - 1, page_size: PAGE });
    let answer = match (job, &current) {
        (Some(job), Some(q)) => match v.session.answers.get(job, q) {
            Lookup::Unasked => {
                cx.actions.push(Action::Ask(job, q.clone()));
                None
            }
            Lookup::Pending => None,
            Lookup::Ready(a) => Some(a),
        },
        _ => None,
    };
    let running = job.is_some() && current.is_some() && answer.is_none();

    // Editor.
    let editor_id = Id::unique(("heapql", v.view.id));
    let focused = ui.memory(|m| m.has_focus(editor_id));
    let mut run = focused && ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Enter));
    let error = match answer {
        Some(Answer::Error(e)) => Some(e.as_str()),
        _ => None,
    };
    let focus = cx.motion.to(("heapql-focus", v.view.id), focused as u8 as f32, crate::motion::FADE);
    let frame = egui::Frame::new()
        .fill(pal.raised)
        .corner_radius(10)
        .stroke(egui::Stroke::new(1.0, Palette::mix(pal.hairline, if error.is_some() { pal.bad } else { pal.accent }, focus.max(error.is_some() as u8 as f32 * 0.6))))
        .inner_margin(egui::Margin::same(12));
    let out = frame.show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        let edit = egui::TextEdit::multiline(&mut state.text)
            .id(editor_id)
            .font(Type::Mono.font())
            .text_color(pal.text)
            .frame(egui::Frame::NONE)
            .margin(egui::Margin::ZERO)
            .desired_rows(4)
            .lock_focus(true)
            .desired_width(f32::INFINITY);
        ui.add(edit).widget_info(|| egui::WidgetInfo::labeled(egui::Role::TextInput, true, "HeapQL statement"));
        ui.add_space(2.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 10.0;
            ui.add_enabled_ui(job.is_some() && !state.text.trim().is_empty(), |ui| {
                if button(ui, cx, "Run", ButtonKind::Primary).clicked() {
                    run = true;
                }
            });
            label(ui, if cfg!(target_os = "macos") { "Cmd+Enter" } else { "Ctrl+Enter" }, Type::Caption, pal.text_tertiary);
            if running {
                widgets::loading(ui, cx, "Running…");
                if button(ui, cx, "Cancel", ButtonKind::Quiet).clicked() {
                    if let (Some(job), Some(query)) = (job, current.as_ref()) {
                        cx.actions.push(Action::CancelQuery(job, query.clone()));
                        state.ran = None;
                    }
                }
            }
            if let Some(e) = error {
                // The error sits right under what caused it, in words.
                let (dot, _) = ui.allocate_exact_size(vec2(8.0, 17.0), Sense::hover());
                ui.painter().circle_filled(dot.center(), 3.5, pal.bad);
                widgets::label_elided(ui, &plain_error(e), Type::Callout, pal.text).on_hover_text(e);
            }
        });
    });
    if focus > 0.01 {
        ui.painter().rect_stroke(out.response.rect.expand(2.0), 12, egui::Stroke::new(2.0, Palette::fade(pal.accent, 0.3 * focus)), egui::StrokeKind::Outside);
    }

    // Starting points.
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(2.0, 2.0);
        // Sits on the buttons' centre line rather than their top edge.
        let words = Type::Callout.galley(ui.painter(), "Start from", pal.text_secondary, f32::INFINITY);
        let (rect, _) = ui.allocate_exact_size(vec2(words.size().x, 30.0), egui::Sense::hover());
        ui.painter().galley(egui::pos2(rect.left(), rect.center().y - words.size().y / 2.0), words, pal.text_secondary);
        ui.add_space(4.0);
        for (name, text) in EXAMPLES {
            if button(ui, cx, name, ButtonKind::Quiet).clicked() {
                state.text = text.to_string();
                run = job.is_some();
            }
        }
    });

    if run && job.is_some() && !state.text.trim().is_empty() {
        state.ran = Some((state.text.trim().to_string(), 1));
    }

    let Some(job) = job else {
        if super::gate(ui, cx, v, "Query results") {
            return;
        }
        match v.stopped() {
            Some((title, why)) => super::waiting(ui, cx, title, &why),
            None => super::pending(ui, cx, "Queries run on the finished analysis", "Write one now; Run becomes available as soon as retained sizes are worked out."),
        }
        return;
    };
    match answer {
        None if state.ran.is_none() => {
            super::waiting(ui, cx, "Ask the heap a question", "Write a HeapQL statement above, or start from one of the examples. Results appear here, a hundred rows at a time.");
        }
        None => {}
        Some(Answer::Table(table)) => results(ui, cx, job, state, table),
        Some(Answer::Error(_)) => {}
        Some(_) => super::waiting(ui, cx, "Unexpected answer", "The engine answered with something other than a table."),
    }
}

/// HeapQL errors are precise but terse; lead with what to do.
fn plain_error(e: &str) -> String {
    if let Some(rest) = e.strip_prefix("Unknown table: ") {
        format!("There is no table called {rest}. Use class_histogram, instances, dominator_tree or leak_suspects.")
    } else if let Some(rest) = e.strip_prefix("Parse error: ") {
        format!("Could not read the statement: {rest}")
    } else {
        e.to_string()
    }
}

fn is_number(s: &str) -> bool {
    !s.is_empty() && s.parse::<f64>().is_ok()
}

fn is_size(column: &str) -> bool {
    let c = column.to_ascii_lowercase();
    c.contains("size") || c.contains("retained") || c.contains("shallow") || c.contains("bytes")
}

/// How a value is shown: sizes in bytes, counts grouped, object ids as addresses.
fn shown(column: &str, value: &str) -> String {
    let c = column.to_ascii_lowercase();
    match value.parse::<u64>() {
        Ok(n) if c == "object_id" || c.ends_with("_id") => super::address(n),
        Ok(n) if is_size(column) && !c.contains("percent") => fmt::bytes(n),
        Ok(n) => fmt::count(n),
        Err(_) => value.to_string(),
    }
}

fn results(ui: &mut Ui, cx: &mut Cx, job: tenure_core::JobId, state: &mut State, table: &QueryTable) {
    let pal = cx.pal;
    let page = state.ran.as_ref().map(|r| r.1).unwrap_or(1);
    if table.rows.is_empty() && page == 1 {
        super::waiting(ui, cx, "Nothing matched", "The statement ran and returned no rows.");
        return;
    }
    // Widths from what is on this page, so the table fits its content; the widest give way
    // when there is not enough room, and cut text keeps its tooltip.
    let probe = ui.painter().clone();
    let numeric: Vec<bool> = (0..table.columns.len()).map(|c| table.rows.iter().all(|r| r.get(c).is_none_or(|v| is_number(v) || v.is_empty()))).collect();
    let mut widths: Vec<f32> = table
        .columns
        .iter()
        .enumerate()
        .map(|(c, name)| {
            let head = Type::Overline.galley(&probe, name, pal.text, f32::INFINITY).size().x;
            let body = table.rows.iter().take(100).map(|r| r.get(c).map(|v| Type::Body.galley(&probe, &shown(name, v), pal.text, f32::INFINITY).size().x).unwrap_or(0.0)).fold(0.0, f32::max);
            head.max(body).clamp(56.0, 420.0) + 4.0
        })
        .collect();
    let room = ui.available_width() - 16.0 * (widths.len().saturating_sub(1)) as f32;
    let mut total: f32 = widths.iter().sum();
    while total > room {
        let (i, w) = widths.iter().enumerate().fold((0, 0.0), |a, (i, w)| if *w > a.1 { (i, *w) } else { a });
        let cut = (total - room).min(w - 80.0);
        if cut <= 0.5 {
            break;
        }
        widths[i] -= cut;
        total -= cut;
    }
    let cols: Vec<Column> = table.columns.iter().enumerate().map(|(i, _)| Column { title: "", width: widths[i], right: numeric[i] }).collect();

    let (head, _) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::hover());
    let cells = columns(head, &cols);
    for (i, cell) in cells.iter().enumerate() {
        cell_text(ui.painter(), *cell, numeric[i], &table.columns[i].to_uppercase(), Type::Overline, pal.text_tertiary);
    }
    let top = ui.cursor().top();
    let footer = 44.0;
    let height = (ui.available_height() - footer).max(ROW * 3.0);
    let id_col = table.columns.iter().position(|c| c.eq_ignore_ascii_case("object_id"));
    let mut inspect = None;
    ScrollArea::vertical().id_salt(("heapql-rows", job.0, page)).auto_shrink([false, false]).max_height(height).show_rows(ui, ROW, table.rows.len(), |ui, range| {
        ui.spacing_mut().item_spacing.y = 0.0;
        for r in range {
            let row = &table.rows[r];
            let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), if id_col.is_some() { Sense::click() } else { Sense::hover() });
            let p = ui.painter().clone();
            if id_col.is_some() {
                row_feedback(&p, cx, &resp, rect.expand2(vec2(6.0, 0.0)));
            }
            let cells = columns(rect, &cols);
            for (c, cell) in cells.iter().enumerate() {
                let raw = row.get(c).map(String::as_str).unwrap_or("");
                let text = shown(&table.columns[c], raw);
                let ty = if Some(c) == id_col { Type::Mono } else { Type::Body };
                let ink = if c == 0 || Some(c) == id_col { pal.text } else { pal.text_secondary };
                let at = cell_text(&p, *cell, numeric[c] && Some(c) != id_col, &text, ty, ink);
                if at.width() >= cell.width() - 1.0 && resp.hovered() && ui.ctx().input(|i| i.pointer.hover_pos()).is_some_and(|h| cell.contains(h)) {
                    resp.clone().on_hover_text(&text);
                }
            }
            if resp.clicked() {
                if let Some(id) = id_col.and_then(|c| row.get(c)).and_then(|v| v.parse::<u64>().ok()) {
                    inspect = Some(id);
                }
            }
        }
    });
    widgets::edge_fade(ui.painter(), Rect::from_min_size(pos2(ui.max_rect().left(), top), vec2(ui.max_rect().width(), 8.0)), pal.surface, true);
    if let Some(id) = inspect {
        cx.actions.push(Action::Inspect(job, id));
    }

    // Paging.
    let first = (page - 1) * PAGE + 1;
    let last = first + table.rows.len() as u64 - 1;
    let pages = table.total_rows.div_ceil(PAGE).max(1);
    ui.horizontal(|ui| {
        ui.set_min_height(footer);
        let words = if table.rows.is_empty() { format!("No rows on page {page}") } else if pages == 1 { format!("{} rows", fmt::count(table.total_rows)) } else { format!("Rows {}–{} of {}", fmt::count(first), fmt::count(last), fmt::count(table.total_rows)) };
        label(ui, &words, Type::Callout, pal.text_secondary);
        if id_col.is_some() {
            label(ui, "· Select a row to inspect the object", Type::Callout, pal.text_tertiary);
        }
        if pages > 1 {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_enabled_ui(page < pages, |ui| {
                    if button(ui, cx, "Next", ButtonKind::Secondary).clicked() {
                        if let Some(r) = &mut state.ran {
                            r.1 += 1;
                        }
                    }
                });
                ui.add_enabled_ui(page > 1, |ui| {
                    if button(ui, cx, "Previous", ButtonKind::Secondary).clicked() {
                        if let Some(r) = &mut state.ran {
                            r.1 -= 1;
                        }
                    }
                });
            });
        }
    });
}

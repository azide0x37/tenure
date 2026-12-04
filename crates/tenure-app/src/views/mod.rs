//! The tabs of an instance page. Each view draws from a [`ViewCx`] and pushes [`Action`]s; it
//! owns no data beyond what the user has done inside it (sort order, expanded rows, a query
//! being typed), which lives in [`ViewState`].
//!
//! Documents (Overview, Suspects, Evidence) scroll as a whole. Lists (Histogram, Dominators,
//! Threads, Query) keep their controls and column headers still and scroll only their rows, so a
//! 20,000-row table is drawn a screenful at a time.
//!
//! [`Action`]: crate::session::Action

use egui::{vec2, Align, Margin, Rect, ScrollArea, Sense, Ui};
use tenure_core::instance::InstanceView;
use tenure_core::report::RunReport;
use tenure_core::JobId;

use crate::fmt;
use crate::motion::SNAPPY;
use crate::session::{Run, RunState, Session};
use crate::theme::{Palette, Type};
use crate::widgets::{self, feedback, text_in, Cx};

pub mod dominators;
pub mod evidence;
pub mod histogram;
pub mod inspector;
pub mod overview;
pub mod query;
pub mod settings;
pub mod suspects;
pub mod threads;

pub const TABS: [&str; 7] = ["Overview", "Histogram", "Dominators", "Suspects", "Threads", "Evidence", "Query"];
pub const HISTOGRAM: usize = 1;
pub const DOMINATORS: usize = 2;

pub struct ViewCx<'a> {
    pub session: &'a Session,
    pub view: &'a InstanceView,
    pub run: Option<&'a Run>,
    /// The newest report for this instance: partial while a run is going.
    pub report: Option<&'a RunReport>,
}

impl ViewCx<'_> {
    /// The job whose results can be queried, once there is one.
    pub fn job(&self) -> Option<JobId> {
        self.run.and_then(|r| r.report_job).filter(|_| self.report.is_some_and(|r| r.retained_ready))
    }

    /// Set when the run ended with only part of a report on screen: a class list without
    /// retained sizes, as when a dump is more than this computer can analyse in full, or the
    /// run was cancelled halfway. Views that need retained sizes say so with this (a title and
    /// the reason) instead of waiting for something that is not coming.
    pub fn stopped(&self) -> Option<(&'static str, String)> {
        let run = self.run?;
        if self.report.is_none_or(|r| r.retained_ready) {
            return None;
        }
        match run.state {
            // The reason is the run's own message, shown whole above the tabs; not said twice.
            RunState::Failed => Some(("Not available for this dump", "This needs to know what each object keeps in memory, and the analysis did not get that far. The note above says why; the Histogram shows what was read.".into())),
            RunState::Cancelled => Some(("The analysis was cancelled", "It stopped before working out what each object keeps in memory. Analyze again to finish it.".into())),
            _ => None,
        }
    }

    /// The whole heap, for shares.
    pub fn heap_size(&self) -> u64 {
        self.report.and_then(|r| r.totals.as_ref()).map(|t| t.total_heap_size).unwrap_or(0)
    }

    /// Identity of the report on screen: changes whenever a new partial or final report lands.
    pub fn report_key(&self) -> usize {
        self.report.map_or(0, |r| r as *const RunReport as usize)
    }
}

#[derive(Default)]
pub struct ViewState {
    /// The object open in the inspector sheet.
    pub inspector: Option<(JobId, u64)>,
    /// Objects the inspector came from by following references, most recent last.
    pub inspector_back: Vec<u64>,
    /// What the sheet showed last, so it can leave with its content rather than empty.
    pub inspector_last: Option<(JobId, u64)>,
    pub histogram: histogram::State,
    pub dominators: dominators::State,
    pub threads: threads::State,
    pub query: query::State,
}

pub fn show(tab: usize, ui: &mut Ui, cx: &mut Cx, v: &ViewCx, state: &mut ViewState) {
    let salt = (TABS[tab], v.view.id);
    match tab {
        0 => document(ui, salt, |ui| overview::show(ui, cx, v)),
        1 => list(ui, |ui| histogram::show(ui, cx, v, &mut state.histogram)),
        2 => list(ui, |ui| dominators::show(ui, cx, v, &mut state.dominators)),
        3 => document(ui, salt, |ui| suspects::show(ui, cx, v, state)),
        4 => list(ui, |ui| threads::show(ui, cx, v, &mut state.threads)),
        5 => document(ui, salt, |ui| evidence::show(ui, cx, v)),
        _ => list(ui, |ui| query::show(ui, cx, v, &mut state.query)),
    }
}

pub const PAD: i8 = 28;

fn document(ui: &mut Ui, salt: impl std::hash::Hash + std::fmt::Debug, add: impl FnOnce(&mut Ui)) {
    ScrollArea::vertical().id_salt(salt).auto_shrink([false, false]).show(ui, |ui| {
        egui::Frame::new().inner_margin(Margin { left: PAD, right: PAD, top: 20, bottom: 28 }).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            add(ui)
        });
    });
}

fn list(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    egui::Frame::new().inner_margin(Margin { left: PAD, right: PAD, top: 16, bottom: 0 }).show(ui, |ui| {
        ui.set_min_size(ui.available_size());
        add(ui)
    });
}

/// Where the instance is on its way to having something to show, for views that need at least
/// a partial report. Returns `true` when the view should draw nothing else.
pub fn gate(ui: &mut Ui, cx: &mut Cx, v: &ViewCx, what: &str) -> bool {
    if v.report.is_some() {
        return false;
    }
    match v.run.map(|r| r.state) {
        Some(RunState::Queued) => pending(ui, cx, "Waiting its turn", "Another analysis is running. This one starts as soon as it finishes."),
        Some(RunState::Running) => {
            let stage = v.run.map(|r| r.progress.stage.label()).unwrap_or("Reading");
            pending(ui, cx, stage, &format!("{what} appear as soon as the heap has been indexed."))
        }
        Some(RunState::Failed) => {
            let error = v.run.and_then(|r| r.error.clone()).unwrap_or_else(|| "The analysis stopped before it finished.".into());
            waiting(ui, cx, "The analysis stopped", &error)
        }
        Some(RunState::Cancelled) => waiting(ui, cx, "The analysis was cancelled", "Analyze again to read this event."),
        _ if v.view.grouping.heap.is_none() => waiting(ui, cx, "No heap dump yet", "This event has no heap dump so far. Its other files are kept until one arrives."),
        _ => waiting(ui, cx, "Not analyzed yet", &format!("Analyze this event to see its {}.", what.to_lowercase())),
    }
    true
}

/// What a view shows before its data exists.
pub fn waiting(ui: &mut Ui, cx: &mut Cx, title: &str, body: &str) {
    message(ui, cx, title, body, false);
}

/// As [`waiting`], with a turning ring: something is on its way.
pub fn pending(ui: &mut Ui, cx: &mut Cx, title: &str, body: &str) {
    message(ui, cx, title, body, true);
}

fn message(ui: &mut Ui, cx: &mut Cx, title: &str, body: &str, busy: bool) {
    let pal = cx.pal;
    ui.add_space(40.0);
    let width = ui.available_width().min(440.0);
    ui.vertical_centered(|ui| {
        ui.spacing_mut().item_spacing.y = 6.0;
        if busy {
            let (r, _) = ui.allocate_exact_size(vec2(24.0, 28.0), Sense::hover());
            let time = ui.input(|i| i.time);
            widgets::spinner(ui.painter(), r.center(), 9.0, 2.2, time, pal.accent, Palette::fade(pal.text_tertiary, 0.25));
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(33));
        }
        widgets::label(ui, title, Type::Headline, pal.text);
        let mut job = Type::Callout.job(body, pal.text_secondary, width);
        job.halign = Align::Center;
        let galley = ui.painter().layout_job(job);
        let (rect, _) = ui.allocate_exact_size(vec2(width, galley.size().y), Sense::hover());
        ui.painter().galley(egui::pos2(rect.center().x, rect.top()), galley, pal.text_secondary);
    });
}

// ------------------------------------------------------------------------------ tables

/// A column of a list: a heading, a width (0 takes what is left) and which side it reads from.
#[derive(Clone, Copy)]
pub struct Column {
    pub title: &'static str,
    pub width: f32,
    pub right: bool,
}

/// Lay out columns across `rect`: the flexible column gets whatever the fixed ones leave.
pub fn columns(rect: Rect, cols: &[Column]) -> Vec<Rect> {
    const GAP: f32 = 16.0;
    let fixed: f32 = cols.iter().map(|c| c.width).sum::<f32>() + GAP * (cols.len().saturating_sub(1)) as f32;
    let flex = (rect.width() - fixed).max(120.0);
    let mut x = rect.left();
    cols.iter()
        .map(|c| {
            let w = if c.width == 0.0 { flex } else { c.width };
            let r = Rect::from_min_size(egui::pos2(x, rect.top()), vec2(w, rect.height()));
            x += w + GAP;
            r
        })
        .collect()
}

/// How a list gives way in a narrow space (beside the inspector, in a small window).
#[derive(Clone, Copy)]
pub enum Give {
    /// Make column `0` this wide.
    Narrow(usize, f32),
    /// Leave column `0` out.
    Drop(usize),
}

/// The columns that fit `width`, as (index into `all`, column). Steps are taken in order until
/// the flexible column has at least `min_flex`.
pub fn fit(width: f32, all: &[Column], steps: &[Give], min_flex: f32) -> Vec<(usize, Column)> {
    let mut cols: Vec<(usize, Column)> = all.iter().copied().enumerate().collect();
    let flex = |cols: &[(usize, Column)]| width - cols.iter().map(|c| c.1.width).sum::<f32>() - 16.0 * (cols.len().saturating_sub(1)) as f32;
    for step in steps {
        if flex(&cols) >= min_flex {
            break;
        }
        match *step {
            Give::Narrow(i, w) => cols.iter_mut().filter(|c| c.0 == i).for_each(|c| c.1.width = w),
            Give::Drop(i) => cols.retain(|c| c.0 != i),
        }
    }
    cols
}

/// Cells for the fitted columns, looked up by their index in the full set.
pub struct Cells(Vec<(usize, Rect)>);

impl Cells {
    pub fn new(rect: Rect, fitted: &[(usize, Column)]) -> Cells {
        let defs: Vec<Column> = fitted.iter().map(|c| c.1).collect();
        Cells(fitted.iter().map(|c| c.0).zip(columns(rect, &defs)).collect())
    }
    pub fn get(&self, i: usize) -> Option<Rect> {
        self.0.iter().find(|c| c.0 == i).map(|c| c.1)
    }
}

/// Share of the heap in a cell: a bar and a percentage when there is room, the percentage alone
/// when not.
pub fn share_cell(p: &egui::Painter, cell: Rect, part: u64, whole: u64, grown: f32, pal: &Palette) {
    let pct = Rect::from_min_max(egui::pos2(cell.right() - 44.0, cell.top()), cell.right_bottom());
    if cell.width() >= 100.0 {
        let bar = Rect::from_min_max(cell.left_top(), egui::pos2(pct.left() - 10.0, cell.bottom()));
        share_bar(p, bar, grown, pal);
    }
    cell_text(p, pct, true, &fmt::percent(part, whole), Type::Callout, pal.text_secondary);
}

/// "Showing the first 5,000" when a list stopped at the engine's cap rather than at its end.
pub const LIST_CAP: usize = 5_000;
pub const FIELD_CAP: usize = 1_000;

/// Column headings. When `sort` is given the headings are buttons and the sort mark slides to
/// the chosen one; clicking the current one flips its direction. Returns the column clicked.
pub fn header_row(ui: &mut Ui, cx: &mut Cx, salt: &str, cols: &[Column], sort: Option<(usize, bool)>) -> Option<usize> {
    let pal = cx.pal;
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 30.0), Sense::hover());
    let cells = columns(rect, cols);
    let p = ui.painter().clone();
    let mut clicked = None;
    let mut marks = Vec::new();
    for (i, (col, cell)) in cols.iter().zip(&cells).enumerate() {
        // A narrowed column keeps its first word ("Share"), then cuts, rather than wrapping
        // the heading onto a second line.
        let fits = Type::Overline.galley(&p, col.title, pal.text_tertiary, f32::INFINITY).size().x <= cell.width();
        let title = if fits { col.title } else { col.title.split(' ').next().unwrap_or(col.title) };
        let galley = Type::Overline.galley_elided(&p, title, pal.text_tertiary, cell.width());
        let tw = galley.size().x;
        let x = if col.right { cell.right() - tw } else { cell.left() };
        let label_rect = Rect::from_min_size(egui::pos2(x, rect.center().y - galley.size().y / 2.0), galley.size());
        marks.push(label_rect);
        let ink = if let Some((sorted, _)) = sort {
            let resp = ui.interact(label_rect.expand2(vec2(6.0, 6.0)), ui.scope_id().with((salt, "sort", i)), Sense::click());
            resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::ColumnHeader, true, sorted == i, format!("Sort by {}", col.title.to_lowercase())));
            let (hover, press) = feedback(cx, &resp);
            if resp.clicked() {
                clicked = Some(i);
            }
            if resp.has_focus() {
                widgets::focus_ring(&p, label_rect.expand2(vec2(6.0, 4.0)), 6, &pal);
            }
            let on = cx.motion.to((salt, "sort-ink", i), (sorted == i) as u8 as f32, crate::motion::FADE);
            Palette::mix(Palette::mix(pal.text_tertiary, pal.text, on.max(hover * 0.6)), pal.text_tertiary, press * 0.5)
        } else {
            pal.text_tertiary
        };
        p.galley_with_override_text_color(label_rect.min, galley, ink);
    }
    // One mark under the sorted heading, travelling between headings; its arrow turns over
    // when the direction flips.
    if let Some((sorted, descending)) = sort.filter(|(sorted, _)| *sorted < marks.len()) {
        let target = marks[sorted];
        if !cx.motion.known((salt, "mark-x")) {
            cx.motion.set((salt, "mark-x"), target.left() - rect.left());
            cx.motion.set((salt, "mark-w"), target.width());
        }
        let x = rect.left() + cx.motion.to((salt, "mark-x"), target.left() - rect.left(), SNAPPY);
        let w = cx.motion.to((salt, "mark-w"), target.width(), SNAPPY);
        p.rect_filled(Rect::from_min_size(egui::pos2(x, target.bottom() + 3.0), vec2(w, 2.0)), 1, pal.accent);
        let turn = cx.motion.to((salt, "mark-dir"), if descending { 1.0 } else { -1.0 }, SNAPPY);
        let right = cols[sorted.min(cols.len() - 1)].right;
        let c = if right { egui::pos2(x - 8.0, target.center().y) } else { egui::pos2(x + w + 8.0, target.center().y) };
        // A chevron that points down for descending and up for ascending, rotating between.
        widgets::icon::chevron(&p, c, 10.0, pal.accent, turn);
    }
    clicked
}

/// Right-aligned numbers and left-aligned names, painted into a cell, cut with an ellipsis.
pub fn cell_text(p: &egui::Painter, cell: Rect, right: bool, text: &str, ty: Type, color: egui::Color32) -> Rect {
    let (pos, anchor) = if right { (egui::pos2(cell.right(), cell.center().y), egui::Align2::RIGHT_CENTER) } else { (egui::pos2(cell.left(), cell.center().y), egui::Align2::LEFT_CENTER) };
    text_in(p, pos, anchor, text, ty, color, cell.width())
}

/// "ConcurrentCache  org.apache.derby…" on one line: the name carries the weight, the package
/// follows in a quieter tone. The full name is in the tooltip when anything was cut.
pub fn class_cell(ui: &Ui, p: &egui::Painter, cell: Rect, class_name: &str, ty: Type, pal: &Palette, hover_id: Option<&egui::Response>) {
    let (name, package) = fmt::class_parts(class_name);
    let name_rect = text_in(p, egui::pos2(cell.left(), cell.center().y), egui::Align2::LEFT_CENTER, &name, ty, pal.text, cell.width());
    let room = cell.right() - name_rect.right() - 8.0;
    let mut cut = name_rect.width() >= cell.width() - 1.0;
    if room > 40.0 && !package.is_empty() {
        let r = text_in(p, egui::pos2(name_rect.right() + 8.0, cell.center().y + 0.5), egui::Align2::LEFT_CENTER, &package, Type::Caption, pal.text_tertiary, room);
        cut |= r.width() >= room - 1.0;
    } else if !package.is_empty() {
        cut = true;
    }
    if let (true, Some(resp)) = (cut, hover_id) {
        if resp.hovered() && ui.ctx().input(|i| i.pointer.hover_pos()).is_some_and(|h| cell.contains(h)) {
            resp.clone().on_hover_text(fmt::class(class_name));
        }
    }
}

/// The share bar used in lists: a short track with the fraction filled.
pub fn share_bar(p: &egui::Painter, rect: Rect, fraction: f32, pal: &Palette) {
    let track = Rect::from_center_size(rect.center(), vec2(rect.width(), 4.0));
    widgets::bar(p, track, fraction, pal.accent, Palette::mix(pal.surface, pal.text, 0.09));
}

/// Hover, press and focus for one list row.
pub fn row_feedback(p: &egui::Painter, cx: &mut Cx, resp: &egui::Response, rect: Rect) {
    let pal = cx.pal;
    let (hover, press) = feedback(cx, resp);
    p.rect_filled(rect, 7, Palette::fade(pal.hover, hover));
    p.rect_filled(rect, 7, Palette::fade(pal.pressed, press * 0.7));
    if resp.has_focus() {
        widgets::focus_ring(p, rect, 7, &pal);
    }
}

/// "0x00000000f28eae20" is noise; addresses are shown as the JVM's tools print them.
pub fn address(id: u64) -> String {
    format!("0x{id:x}")
}

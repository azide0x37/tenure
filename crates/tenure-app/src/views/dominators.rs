//! Dominators: which objects keep which others alive. An object dominates another when every
//! path from a GC root to the second passes through the first, so freeing the dominator would
//! free everything beneath it. The tree is fetched a level at a time as rows are opened.

use std::collections::HashSet;

use egui::{pos2, vec2, Align2, Rect, ScrollArea, Sense, Ui};
use tenure_core::report::ObjectRow;
use tenure_core::JobId;
use tenure_engine::{Answer, Query, RetainedDrop};

use super::{cell_text, class_cell, fit, header_row, row_feedback, share_cell, Cells, Column, Give, ViewCx};
use crate::fmt;
use crate::motion::{LAYOUT, SNAPPY};
use crate::session::{Action, Lookup};
use crate::theme::{Palette, Type};
use crate::widgets::{self, button, feedback, icon, ButtonKind, Cx};

const ROW: f32 = 34.0;
const INDENT: f32 = 18.0;

const COLS: [Column; 4] = [
    Column { title: "Object", width: 0.0, right: false },
    Column { title: "Shallow", width: 92.0, right: true },
    Column { title: "Retained", width: 92.0, right: true },
    Column { title: "Share of heap", width: 136.0, right: false },
];

#[derive(Default)]
pub struct State {
    pub expanded: HashSet<u64>,
    pub selected: Option<u64>,
    /// Select and scroll to this object once it is on screen (asked for from another view).
    pub reveal: Option<u64>,
    drop_query: Option<Query>,
    focus: Option<RetainedDrop>,
    /// Which job `expanded` belongs to: a new analysis starts closed.
    job: Option<JobId>,
}

enum Kind<'a> {
    Node(&'a ObjectRow),
    Loading,
    Note(String),
}

struct Line<'a> {
    kind: Kind<'a>,
    depth: usize,
    /// How far this line has opened, as the product of its ancestors' springs.
    open: f32,
}

pub fn show(ui: &mut Ui, cx: &mut Cx, v: &ViewCx, state: &mut State) {
    let pal = cx.pal;
    if super::gate(ui, cx, v, "The dominator tree and retained sizes") {
        return;
    }
    let Some(job) = v.job() else {
        match v.stopped() {
            Some((title, why)) => super::waiting(ui, cx, title, &why),
            None => super::pending(
                ui,
                cx,
                "Working out what keeps what alive",
                "The dominator tree is ready when retained sizes are. Meanwhile the Histogram lists every class by the memory its objects take up themselves.",
            ),
        }
        return;
    };
    if state.job != Some(job) {
        *state = State { reveal: state.reveal, job: Some(job), ..Default::default() };
    }

    if state.reveal.is_some() {
        state.focus = None;
        state.drop_query = None;
    }
    ui.spacing_mut().item_spacing = vec2(12.0, 8.0);
    let jumped = drop_controls(ui, cx, v, state, job);
    let parent = state.focus.as_ref().map(|drop| drop.parent.id);
    let mut lines = Vec::new();
    walk(&mut lines, cx, v, state, job, parent, 0, 1.0);
    let fitted = fit(ui.available_width(), &COLS, &[Give::Narrow(3, 52.0), Give::Drop(1)], 260.0);
    let defs: Vec<Column> = fitted.iter().map(|c| c.1).collect();
    header_row(ui, cx, "dom", &defs, None);
    let top = ui.cursor().top();

    if lines.len() == 1 && matches!(lines[0].kind, Kind::Note(_)) {
        if let Kind::Note(n) = &lines[0].kind {
            super::waiting(ui, cx, if parent.is_some() { "No children to display" } else { "No dominator tree" }, n);
        }
        return;
    }

    let heights: Vec<f32> = lines.iter().map(|l| ROW * l.open).collect();
    let mut offsets = Vec::with_capacity(lines.len());
    let mut y = 0.0;
    for h in &heights {
        offsets.push(y);
        y += h;
    }
    let total = y;
    let find = |id: u64| lines.iter().position(|l| matches!(l.kind, Kind::Node(o) if o.id == id));

    let mut scroll = ScrollArea::vertical().id_salt(("dom-rows", v.view.id, parent)).auto_shrink([false, false]);
    if jumped {
        scroll = scroll.vertical_scroll_offset(0.0);
    }
    if let Some(id) = state.reveal {
        if let Some(i) = find(id) {
            state.reveal = None;
            state.selected = Some(id);
            scroll = scroll.vertical_scroll_offset((offsets[i] - 80.0).max(0.0));
        } else if lines.iter().all(|l| !matches!(l.kind, Kind::Loading)) {
            state.reveal = None; // not at the top of the tree: leave the tree as it is
        }
    }
    let heap = v.heap_size().max(1);
    let selected_index = state.selected.and_then(find);
    let mut toggled = None;
    let mut chosen = None;
    let time = ui.input(|i| i.time);
    scroll.show_viewport(ui, |ui, viewport| {
        ui.set_height(total);
        let origin = ui.max_rect().min;
        let width = ui.available_width();
        let p = ui.painter().clone();
        if let Some(i) = selected_index {
            let key = ("dom-sel", v.view.id);
            if !cx.motion.known(key) {
                cx.motion.set(key, offsets[i]);
            }
            let y = cx.motion.to(key, offsets[i], SNAPPY);
            p.rect_filled(Rect::from_min_size(origin + vec2(-8.0, y), vec2(width + 16.0, ROW)), 7, Palette::fade(pal.accent_soft, lines[i].open));
        }
        for (i, line) in lines.iter().enumerate() {
            let h = heights[i];
            if h < 0.5 || offsets[i] + h < viewport.min.y || offsets[i] > viewport.max.y {
                continue;
            }
            // Rows that are opening are revealed from the top, like a drawer.
            let rect = Rect::from_min_size(origin + vec2(0.0, offsets[i]), vec2(width, ROW));
            let clip = Rect::from_min_size(rect.min - vec2(8.0, 0.0), vec2(width + 16.0, h));
            let p = p.with_clip_rect(clip.intersect(ui.clip_rect()));
            let ink = |c| Palette::fade(c, line.open.clamp(0.0, 1.0));
            let x = rect.left() + line.depth as f32 * INDENT;
            match &line.kind {
                Kind::Loading => {
                    widgets::spinner(&p, pos2(x + 10.0, rect.center().y), 5.0, 1.6, time, ink(pal.text_tertiary), ink(Palette::fade(pal.text_tertiary, 0.25)));
                    widgets::text(&p, pos2(x + 26.0, rect.center().y), Align2::LEFT_CENTER, "Loading…", Type::Callout, ink(pal.text_tertiary));
                    ui.ctx().request_repaint_after(std::time::Duration::from_millis(33));
                }
                Kind::Note(n) => {
                    widgets::text_in(&p, pos2(x + 26.0, rect.center().y), Align2::LEFT_CENTER, n, Type::Callout, ink(pal.text_secondary), rect.right() - x - 26.0);
                }
                Kind::Node(o) => {
                    let hit = clip;
                    let resp = ui.interact(hit, ui.scope_id().with(("dom-row", o.id)), Sense::click());
                    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::TreeItem, true, state.selected == Some(o.id), fmt::class(&o.class_name)));
                    row_feedback(&p, cx, &resp, hit);
                    let cells = Cells::new(rect, &fitted);
                    let object_cell = cells.get(0).unwrap_or(rect);
                    let open_now = cx.motion.to(("dom-open", o.id), state.expanded.contains(&o.id) as u8 as f32, LAYOUT);
                    if o.has_children {
                        let chev = Rect::from_center_size(pos2(x + 10.0, rect.center().y), vec2(22.0, 26.0));
                        let c = ui.interact(chev, ui.scope_id().with(("dom-chev", o.id)), Sense::click());
                        let open_word = if state.expanded.contains(&o.id) { "Close" } else { "Open" };
                        c.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("{open_word} {}", fmt::class(&o.class_name))));
                        let (hover, press) = feedback(cx, &c);
                        p.rect_filled(chev.shrink(2.0), 5, Palette::fade(pal.pressed, hover * 0.6 + press * 0.6));
                        icon::chevron(&p, chev.center(), 12.0, ink(Palette::mix(pal.text_secondary, pal.text, hover)), open_now);
                        if c.has_focus() {
                            widgets::focus_ring(&p, chev, 6, &pal);
                        }
                        if c.clicked() {
                            toggled = Some(o.id);
                        }
                    }
                    // The address only where the name keeps room to breathe.
                    let show_address = object_cell.right() - x > 360.0;
                    let address_w = if show_address { 96.0 } else { 0.0 };
                    let mut name_cell = Rect::from_min_max(pos2(x + 26.0, object_cell.top()), pos2(object_cell.right() - address_w, object_cell.bottom()));
                    // A class object (its statics) reads differently from an instance of it.
                    if o.node_type == "Class" {
                        let tag = widgets::text(&p, name_cell.left_center(), Align2::LEFT_CENTER, "class", Type::Caption, ink(pal.text_tertiary));
                        name_cell.min.x = tag.right() + 6.0;
                    }
                    class_cell(ui, &p, name_cell, &o.class_name, Type::Body, &pal, Some(&resp));
                    if show_address {
                        cell_text(&p, Rect::from_min_max(pos2(object_cell.right() - 90.0, object_cell.top()), object_cell.right_bottom()), true, &super::address(o.id), Type::MonoSmall, ink(pal.text_tertiary));
                    }
                    if let Some(c) = cells.get(1) {
                        cell_text(&p, c, true, &fmt::bytes(o.shallow), Type::Body, ink(pal.text_secondary));
                    }
                    if let Some(c) = cells.get(2) {
                        cell_text(&p, c, true, &fmt::bytes(o.retained), Type::BodyStrong, ink(pal.text));
                    }
                    if let Some(c) = cells.get(3) {
                        share_cell(&p, c, o.retained, heap, o.retained as f32 / heap as f32, &pal);
                    }
                    if resp.clicked() {
                        chosen = Some(o.id);
                    }
                    // Keyboard: Enter inspects (the click above), Right opens, Left closes.
                    if resp.has_focus() && o.has_children {
                        let (right, left) = ui.input(|i| (i.key_pressed(egui::Key::ArrowRight), i.key_pressed(egui::Key::ArrowLeft)));
                        if right && !state.expanded.contains(&o.id) || left && state.expanded.contains(&o.id) {
                            toggled = Some(o.id);
                        }
                    }
                }
            }
        }
    });
    widgets::edge_fade(ui.painter(), Rect::from_min_size(pos2(ui.max_rect().left(), top), vec2(ui.max_rect().width(), 8.0)), pal.surface, true);

    if let Some(id) = toggled {
        if !state.expanded.remove(&id) {
            state.expanded.insert(id);
        }
    }
    if let Some(id) = chosen {
        state.selected = Some(id);
        state.drop_query = None;
        cx.actions.push(Action::Inspect(job, id));
    }
}

fn drop_controls(ui: &mut Ui, cx: &mut Cx, v: &ViewCx, state: &mut State, job: JobId) -> bool {
    let pal = cx.pal;
    let mut jumped = false;
    ui.horizontal_wrapped(|ui| {
        if button(ui, cx, "Find largest drop", ButtonKind::Secondary)
            .on_hover_text("Search the whole dominator tree. Compare each parent with its largest direct child, in retained bytes.")
            .clicked()
        {
            state.drop_query = Some(Query::LargestDrop { object: None });
        }
        if let Some(id) = state.selected {
            if button(ui, cx, "Find drop in selection", ButtonKind::Secondary)
                .on_hover_text("Search only the selected object and its descendants.")
                .clicked()
            {
                state.drop_query = Some(Query::LargestDrop { object: Some(id) });
            }
        }
        if !state.expanded.is_empty() && button(ui, cx, "Close all", ButtonKind::Quiet).clicked() {
            state.expanded.clear();
        }
    });
    if let Some(query) = &state.drop_query {
        let status = match v.session.answers.get(job, query) {
            Lookup::Unasked => {
                cx.actions.push(Action::Ask(job, query.clone()));
                Some("Searching the dominator tree…")
            }
            Lookup::Pending => Some("Searching the dominator tree…"),
            Lookup::Ready(Answer::RetainedDrop(Some(found))) => {
                state.focus = Some(found.clone());
                state.selected = None;
                state.drop_query = None;
                jumped = true;
                None
            }
            Lookup::Ready(Answer::RetainedDrop(None)) => Some("No parent in this search retains more than its largest child."),
            Lookup::Ready(Answer::Error(e)) => Some(e.as_str()),
            Lookup::Ready(_) => None,
        };
        if let Some(status) = status {
            widgets::label(ui, status, Type::Callout, pal.text_secondary);
        }
    }
    if let Some(found) = &state.focus {
        let object = &found.parent;
        let delta = fmt::bytes(object.retained - found.largest_child_bytes);
        let name = fmt::class(&object.class_name);
        widgets::label(ui, &format!("{delta} drop at {name}"), Type::Headline, pal.text);
        let count = fmt::count(found.child_count as u64);
        let direct = if found.child_count == 1 { "1 direct child".into() } else { format!("{count} direct children") };
        let mut detail = format!("{} retained · {direct} · {} in the largest child",
            fmt::bytes(object.retained), fmt::bytes(found.largest_child_bytes));
        if let Some(roots) = v.report.and_then(|r| r.roots.as_ref()) {
            detail.push_str(if roots.synthetic_anchors > 0 {
                ". Retained sizes use reconstructed roots, including synthetic class anchors."
            } else {
                ". Retained sizes use the roots recovered from companion files."
            });
        }
        widgets::label(ui, &detail, Type::Callout, pal.text_secondary);
        let full_tree = ui.horizontal_wrapped(|ui| {
            if button(ui, cx, "Inspect this object", ButtonKind::Quiet).on_hover_text(super::address(object.id)).clicked() {
                cx.actions.push(Action::Inspect(job, object.id));
            }
            button(ui, cx, "Show full tree", ButtonKind::Quiet).clicked()
        }).inner;
        if full_tree {
            state.focus = None;
            state.drop_query = None;
            state.selected = None;
            ui.ctx().request_repaint();
        }
    } else {
        widgets::label(ui, "Open a row to see what it keeps alive. Select an object to inspect it or search its subtree.", Type::Callout, pal.text_secondary);
    }
    jumped
}

#[allow(clippy::too_many_arguments)]
fn walk<'a>(out: &mut Vec<Line<'a>>, cx: &mut Cx, v: &ViewCx<'a>, state: &State, job: JobId, parent: Option<u64>, depth: usize, open: f32) {
    let query = Query::Dominated { object: parent };
    match v.session.answers.get(job, &query) {
        Lookup::Unasked => {
            cx.actions.push(Action::Ask(job, query));
            out.push(Line { kind: Kind::Loading, depth, open });
        }
        Lookup::Pending => out.push(Line { kind: Kind::Loading, depth, open }),
        Lookup::Ready(Answer::Error(e)) => out.push(Line { kind: Kind::Note(e.clone()), depth, open }),
        Lookup::Ready(Answer::Objects(list)) if list.is_empty() => {
            let note = if parent.is_none() { "The analysis found no objects reachable from a GC root." } else { "Nothing else is kept alive only by this object." };
            out.push(Line { kind: Kind::Note(note.into()), depth, open });
        }
        Lookup::Ready(Answer::Objects(list)) => {
            for o in list {
                out.push(Line { kind: Kind::Node(o), depth, open });
                let target = state.expanded.contains(&o.id) as u8 as f32;
                let child_open = cx.motion.to(("dom-open", o.id), target, LAYOUT).clamp(0.0, 1.0);
                if o.has_children && child_open > 0.001 {
                    walk(out, cx, v, state, job, Some(o.id), depth + 1, open * child_open);
                }
            }
            if list.len() >= super::LIST_CAP {
                out.push(Line { kind: Kind::Note(format!("Showing the largest {}; smaller ones are not listed.", fmt::count(super::LIST_CAP as u64))), depth, open });
            }
        }
        Lookup::Ready(_) => {}
    }
}

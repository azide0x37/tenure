//! Threads: what every Java thread was doing when the dump was taken, from the javacore, and
//! whether its `Thread` object was found in the heap (which makes it a GC root, so what its
//! stack holds is counted). The Snap trace's summary follows.

use std::collections::HashSet;

use egui::{pos2, vec2, Align2, Rect, ScrollArea, Sense, Ui};
use tenure_core::report::{SnapSummary, ThreadRow};

use super::{row_feedback, ViewCx};
use crate::fmt;
use crate::motion::LAYOUT;
use crate::session::Action;
use crate::theme::{Palette, Type};
use crate::widgets::{self, card, feedback, icon, label, label_elided, text, text_in, Cx};

const HEAD: f32 = 50.0;
const FRAME: f32 = 18.0;

#[derive(Default)]
pub struct State {
    pub filter: String,
    /// Open threads, by their position in the javacore.
    pub expanded: HashSet<usize>,
}

/// The javacore's one- and two-letter states, in words.
pub fn state_word(state: &str) -> &str {
    match state {
        "R" => "Running",
        "CW" => "Waiting",
        "MW" => "Waiting for a lock",
        "B" => "Blocked",
        "P" => "Parked",
        "S" => "Suspended",
        "Z" => "Ended",
        // Native threads the VM lists without a Java state.
        "" => "Unknown",
        other => other,
    }
}

fn state_color(state: &str, pal: &Palette) -> egui::Color32 {
    match state {
        "R" => pal.good,
        "B" | "MW" => pal.warn,
        "Z" => pal.text_tertiary,
        _ => Palette::mix(pal.text_tertiary, pal.text_secondary, 0.5),
    }
}

pub fn show(ui: &mut Ui, cx: &mut Cx, v: &ViewCx, state: &mut State) {
    let pal = cx.pal;
    if super::gate(ui, cx, v, "Threads") {
        return;
    }
    let report = v.report.expect("gated");
    let Some(javacore) = &report.javacore else {
        let has_file = v.view.grouping.member(tenure_core::DumpKind::Javacore).is_some();
        let (title, body) = if has_file {
            ("The javacore was not read", "A javacore belongs to this event but the analysis did not use it. Confirm it on the Overview tab if it is marked as probable, then analyze again.")
        } else {
            ("No javacore for this event", "Thread names, states and stacks come from the javacore the JVM writes beside the heap dump. Put it in the watched folder and it joins this event by itself.")
        };
        ScrollArea::vertical().id_salt(("threads-none", v.view.id)).auto_shrink([false, false]).show(ui, |ui| {
            super::waiting(ui, cx, title, body);
            ui.add_space(24.0);
            snap(ui, cx, v, report.snap.as_ref(), &[]);
        });
        return;
    };

    // Counts by state, most common first, as a sentence.
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for t in &javacore.threads {
        match counts.iter_mut().find(|(s, _)| *s == state_word(&t.state)) {
            Some(c) => c.1 += 1,
            None => counts.push((state_word(&t.state), 1)),
        }
    }
    counts.sort_by_key(|c| std::cmp::Reverse(c.1));
    let joined = javacore.threads.iter().filter(|t| t.joined).count();

    ui.spacing_mut().item_spacing = vec2(12.0, 8.0);
    ui.horizontal(|ui| {
        widgets::search_field(ui, cx, "threads", &mut state.filter, "Filter by name, state or frame", 300.0);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let breakdown = counts.iter().map(|(s, n)| format!("{n} {}", s.to_lowercase())).collect::<Vec<_>>().join(" · ");
            label_elided(ui, &format!("{} threads · {breakdown}", javacore.threads.len()), Type::Callout, pal.text_secondary);
        });
    });
    let roots_line = if joined == javacore.threads.len() {
        "Every thread was found in the heap dump, so everything their stacks hold is counted as live.".to_string()
    } else if joined == 0 {
        "No thread was found in the heap dump, so what their stacks hold is reached only through other roots.".to_string()
    } else {
        format!("{joined} of {} threads were found in the heap dump; what their stacks hold is counted as live.", javacore.threads.len())
    };
    label_elided(ui, &roots_line, Type::Caption, pal.text_tertiary);

    let needle = state.filter.trim().to_lowercase();
    let shown: Vec<(usize, &ThreadRow)> = javacore
        .threads
        .iter()
        .enumerate()
        .filter(|(_, t)| needle.is_empty() || t.name.to_lowercase().contains(&needle) || state_word(&t.state).to_lowercase().contains(&needle) || t.frames.iter().any(|f| f.to_lowercase().contains(&needle)))
        .collect();

    let top = ui.cursor().top();
    let job = v.job();
    let time_matches = |t: &ThreadRow| !needle.is_empty() && !t.name.to_lowercase().contains(&needle) && t.frames.iter().any(|f| f.to_lowercase().contains(&needle));
    let mut toggled = None;
    ScrollArea::vertical().id_salt(("threads", v.view.id)).auto_shrink([false, false]).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        ui.add_space(4.0);
        if shown.is_empty() {
            super::waiting(ui, cx, "No thread matches", &format!("No thread name, state or frame contains \u{201c}{}\u{201d}.", state.filter.trim()));
        }
        for (index, t) in &shown {
            // A thread whose frames matched the filter opens by itself, so the match is visible.
            let open_target = state.expanded.contains(index) || time_matches(t);
            let open = cx.motion.to(("thread-open", v.view.id, *index), (open_target && !t.frames.is_empty()) as u8 as f32, LAYOUT).clamp(0.0, 1.0);
            let frames_h = (t.frames.len() as f32 * FRAME + 14.0) * open;
            let width = ui.available_width();
            let (rect, _) = ui.allocate_exact_size(vec2(width, HEAD + frames_h), Sense::hover());
            if !ui.is_rect_visible(rect) {
                continue;
            }
            let head = Rect::from_min_size(rect.min, vec2(width, HEAD));
            let resp = ui.interact(head, ui.scope_id().with(("thread", *index)), if t.frames.is_empty() { Sense::hover() } else { Sense::click() });
            resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::TreeItem, !t.frames.is_empty(), open_target, &t.name));
            let p = ui.painter().clone();
            if !t.frames.is_empty() {
                row_feedback(&p, cx, &resp, head);
                icon::chevron(&p, pos2(head.left() + 14.0, head.top() + 17.0), 12.0, pal.text_secondary, open);
                if resp.clicked() {
                    toggled = Some(*index);
                }
            }
            // Right-hand columns: state, then the heap object.
            let object_w = 170.0;
            let state_w = 150.0;
            let obj = Rect::from_min_max(pos2(head.right() - object_w - 8.0, head.top()), pos2(head.right() - 8.0, head.top() + 34.0));
            let st = Rect::from_min_max(pos2(obj.left() - state_w - 12.0, head.top()), pos2(obj.left() - 12.0, head.top() + 34.0));
            let color = state_color(&t.state, &pal);
            p.circle_filled(pos2(st.left() + 4.0, st.center().y), 3.5, color);
            text_in(&p, pos2(st.left() + 14.0, st.center().y), Align2::LEFT_CENTER, state_word(&t.state), Type::Callout, pal.text, st.width() - 14.0);
            match (t.object_id, t.joined) {
                (Some(id), true) => {
                    let words = format!("Thread {}", super::address(id));
                    match job {
                        Some(job) => {
                            let galley = Type::MonoSmall.galley(&p, &words, pal.accent, obj.width());
                            let r = Align2::RIGHT_CENTER.anchor_size(obj.right_center(), galley.size());
                            let link = ui.interact(r.expand(3.0), ui.scope_id().with(("thread-obj", *index)), Sense::click());
                            link.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Link, true, format!("Inspect the Thread object of {}", t.name)));
                            let (hover, press) = feedback(cx, &link);
                            let ink = Palette::mix(pal.accent, pal.text, press * 0.35);
                            p.galley_with_override_text_color(r.min, galley, ink);
                            p.hline(r.x_range(), r.bottom(), egui::Stroke::new(1.0, Palette::fade(ink, hover)));
                            if link.has_focus() {
                                widgets::focus_ring(&p, r.expand2(vec2(4.0, 2.0)), 5, &pal);
                            }
                            if link.clicked() {
                                cx.actions.push(Action::Inspect(job, id));
                            }
                            link.on_hover_text("Inspect this thread's object in the heap");
                        }
                        None => {
                            text_in(&p, obj.right_center(), Align2::RIGHT_CENTER, &words, Type::MonoSmall, pal.text_secondary, obj.width());
                        }
                    }
                }
                (Some(_), false) => {
                    text_in(&p, obj.right_center(), Align2::RIGHT_CENTER, "Not in the heap dump", Type::Caption, pal.text_tertiary, obj.width());
                }
                (None, _) => {
                    text_in(&p, obj.right_center(), Align2::RIGHT_CENTER, "No thread object", Type::Caption, pal.text_tertiary, obj.width());
                }
            }
            let left = head.left() + 30.0;
            let room = st.left() - left - 12.0;
            let name_rect = text_in(&p, pos2(left, head.top() + 8.0), Align2::LEFT_TOP, &t.name, Type::BodyStrong, pal.text, room);
            if name_rect.width() >= room - 1.0 && resp.hovered() {
                resp.clone().on_hover_text(&t.name);
            }
            let second = match (t.frames.first(), &t.snap_name) {
                (Some(f), _) => (format!("at {f}"), Type::MonoSmall),
                (None, _) => ("No Java frames: a JVM or native thread".to_string(), Type::Caption),
            };
            text_in(&p, pos2(left, head.top() + 28.0), Align2::LEFT_TOP, &second.0, second.1, pal.text_tertiary, room);
            if !t.frames.is_empty() && frames_h > 0.5 {
                text(&p, pos2(head.right() - 8.0, head.top() + 36.0), Align2::RIGHT_TOP, &format!("{} frames", t.frames.len()), Type::Caption, Palette::fade(pal.text_tertiary, open));
            }
            if frames_h > 0.5 {
                let body = Rect::from_min_size(pos2(rect.left(), head.bottom()), vec2(width, frames_h));
                let p = p.with_clip_rect(body.intersect(ui.clip_rect()));
                let block = Rect::from_min_size(pos2(left - 6.0, body.top()), vec2(width - (left - 6.0 - rect.left()) - 8.0, t.frames.len() as f32 * FRAME + 6.0));
                p.rect_filled(block, 7, Palette::fade(Palette::mix(pal.surface, pal.text, 0.04), open));
                for (k, frame) in t.frames.iter().enumerate() {
                    let y = body.top() + 3.0 + k as f32 * FRAME;
                    let hit = !needle.is_empty() && frame.to_lowercase().contains(&needle);
                    let ink = if hit { pal.text } else { pal.text_secondary };
                    text_in(&p, pos2(left + 4.0, y), Align2::LEFT_TOP, &format!("at {frame}"), Type::MonoSmall, Palette::fade(ink, open), block.width() - 14.0);
                }
            }
            p.hline(rect.x_range(), rect.bottom() - 0.5, egui::Stroke::new(1.0, Palette::fade(pal.hairline, 0.6)));
        }
        ui.add_space(24.0);
        let names: Vec<&str> = javacore.threads.iter().map(|t| t.name.as_str()).collect();
        snap(ui, cx, v, report.snap.as_ref(), &names);
        ui.add_space(24.0);
    });
    widgets::edge_fade(ui.painter(), Rect::from_min_size(pos2(ui.max_rect().left(), top), vec2(ui.max_rect().width(), 8.0)), pal.surface, true);
    if let Some(i) = toggled {
        if !state.expanded.remove(&i) {
            state.expanded.insert(i);
        }
    }
}

/// What the Snap trace adds: its buffers and the thread names it recorded.
fn snap(ui: &mut Ui, cx: &mut Cx, v: &ViewCx, snap: Option<&SnapSummary>, javacore_names: &[&str]) {
    let pal = cx.pal;
    card(ui, &pal, |ui| {
        ui.set_min_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 6.0;
        let Some(snap) = snap else {
            label(ui, "Snap trace", Type::Headline, pal.text);
            let has_file = v.view.grouping.member(tenure_core::DumpKind::Snap).is_some();
            label(
                ui,
                if has_file { "A Snap trace belongs to this event but was not read in this analysis." } else { "No Snap trace for this event. It would record what the JVM did in the moments before the dump." },
                Type::Callout,
                pal.text_secondary,
            );
            return;
        };
        ui.horizontal(|ui| {
            label(ui, "Snap trace", Type::Headline, pal.text);
            label_elided(ui, &snap.name, Type::MonoSmall, pal.text_tertiary);
        });
        let matched = snap.threads.iter().filter(|(_, n)| javacore_names.contains(&n.as_str())).count();
        let mut line = format!("{} trace buffers from {} threads", fmt::count(snap.buffers), fmt::count(snap.threads.len() as u64));
        if !javacore_names.is_empty() {
            line.push_str(&format!("; {} of them also in the javacore", fmt::count(matched as u64)));
        }
        line.push('.');
        label(ui, &line, Type::Body, pal.text);
        label(
            ui,
            if snap.formatted { "The trace was already formatted; its first lines are below." } else { "The trace is binary. Tenure reads its thread names; the trace points themselves need IBM's trace formatter." },
            Type::Caption,
            pal.text_secondary,
        );
        if !snap.lines.is_empty() {
            ui.add_space(4.0);
            for l in snap.lines.iter().take(40) {
                label_elided(ui, l, Type::MonoSmall, pal.text_secondary);
            }
        }
        if !snap.threads.is_empty() {
            ui.add_space(4.0);
            label(ui, "Threads in the trace", Type::Overline, pal.text_tertiary);
            for (id, name) in snap.threads.iter().take(12) {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    let (r, _) = ui.allocate_exact_size(vec2(110.0, 18.0), Sense::hover());
                    text(ui.painter(), r.left_center(), Align2::LEFT_CENTER, id, Type::MonoSmall, pal.text_tertiary);
                    label_elided(ui, name, Type::Callout, pal.text);
                });
            }
            if snap.threads.len() > 12 {
                label(ui, &format!("and {} more", snap.threads.len() - 12), Type::Caption, pal.text_tertiary);
            }
        }
    });
}

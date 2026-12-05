//! Evidence: what this reading rests on. Which files were used and why they were believed to
//! belong together, what the heap dump contained, how much the system core filled in, which
//! roots the analysis started from, whether the generated HPROF read back correctly, and where
//! the index was kept.

use egui::{vec2, Sense, Ui};
use tenure_core::associate::{Grade, Role};
use tenure_core::report::Tone;
use tenure_core::{DumpKind, RootMode};

use super::ViewCx;
use crate::fmt;
use crate::session::{Action, RunState};
use crate::theme::Type;
use crate::widgets::{self, badge, button, card, label, label_elided, ButtonKind, Cx, Mark};

pub fn show(ui: &mut Ui, cx: &mut Cx, v: &ViewCx) {
    ui.spacing_mut().item_spacing = vec2(14.0, 14.0);
    files(ui, cx, v);
    let Some(report) = v.report else {
        // The files are evidence on their own; the rest needs a run.
        super::gate(ui, cx, v, "The details of this reading");
        return;
    };
    let wide = ui.available_width() >= 780.0;
    let left = |ui: &mut Ui, cx: &mut Cx| {
        source(ui, cx, v);
        coverage(ui, cx, v);
    };
    let right = |ui: &mut Ui, cx: &mut Cx| {
        roots(ui, cx, v);
        validation(ui, cx, v);
        storage(ui, cx, v);
    };
    if wide {
        ui.columns(2, |cols| {
            let (a, b) = cols.split_at_mut(1);
            a[0].spacing_mut().item_spacing = vec2(14.0, 14.0);
            b[0].spacing_mut().item_spacing = vec2(14.0, 14.0);
            left(&mut a[0], cx);
            right(&mut b[0], cx);
        });
    } else {
        left(ui, cx);
        right(ui, cx);
    }
    if !report.evidence.is_empty() {
        card(ui, &cx.pal, |ui| {
            let pal = cx.pal;
            ui.set_min_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 10.0;
            label(ui, "What each companion contributed", Type::Headline, pal.text);
            for e in &report.evidence {
                let color = match e.tone {
                    Tone::Good => pal.good,
                    Tone::Warning => pal.warn,
                    Tone::Error => pal.bad,
                    Tone::Neutral => pal.text_tertiary,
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
    hprof(ui, cx, v);
}

/// Key on the left, value on the right, one fact per line.
fn fact(ui: &mut Ui, cx: &Cx, key: &str, value: &str) {
    let pal = cx.pal;
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 20.0), Sense::hover());
    let p = ui.painter();
    let v = widgets::text(p, rect.right_center(), egui::Align2::RIGHT_CENTER, value, Type::Callout, pal.text);
    let room = rect.width() - v.width() - 16.0;
    let k = widgets::text_in(p, rect.left_center(), egui::Align2::LEFT_CENTER, key, Type::Callout, pal.text_secondary, room);
    if k.width() >= room - 1.0 {
        resp.on_hover_text(key);
    }
}

fn heading(ui: &mut Ui, cx: &Cx, title: &str, summary: &str) {
    let pal = cx.pal;
    label(ui, title, Type::Headline, pal.text);
    if !summary.is_empty() {
        label(ui, summary, Type::Callout, pal.text_secondary);
    }
    ui.add_space(2.0);
}

fn files(ui: &mut Ui, cx: &mut Cx, v: &ViewCx) {
    let pal = cx.pal;
    card(ui, &pal, |ui| {
        ui.set_min_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 8.0;
        heading(ui, cx, "Files", "Every file Tenure linked to this event, how sure it is, and why.");
        let members = &v.view.grouping.members;
        if members.is_empty() {
            label(ui, "No files yet.", Type::Callout, pal.text_tertiary);
        }
        for m in members {
            ui.horizontal_top(|ui| {
                let (slot, _) = ui.allocate_exact_size(vec2(22.0, 38.0), Sense::hover());
                let mark = match (m.role, m.grade) {
                    (Role::Alternate, _) => Mark::Missing,
                    (_, Grade::Confirmed) => Mark::Present,
                    _ => Mark::Tentative,
                };
                widgets::kind_mark(ui.painter(), egui::pos2(slot.left() + 10.0, slot.top() + 11.0), 20.0, m.kind, mark, &pal, 1.0);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing = vec2(6.0, 2.0);
                    ui.horizontal(|ui| {
                        let name = m.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        let (word, color) = match (m.role, m.grade) {
                            (Role::Alternate, _) => ("Not used", pal.text_tertiary),
                            (_, Grade::Confirmed) => ("Confirmed", pal.good),
                            _ => ("Probable", pal.warn),
                        };
                        let room = ui.available_width() - 110.0;
                        ui.allocate_ui_with_layout(vec2(room, 18.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            label_elided(ui, &name, Type::Mono, pal.text).on_hover_text(m.path.display().to_string());
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            badge(ui, word, color);
                        });
                    });
                    let size = v.session.file(&m.path).map(|f| fmt::bytes(f.size)).unwrap_or_default();
                    label(ui, &format!("{} · {size}", kind_name(m.kind)), Type::Caption, pal.text_tertiary);
                    label(ui, &m.reason, Type::Callout, pal.text_secondary);
                });
            });
        }
    });
}

fn kind_name(kind: DumpKind) -> &'static str {
    match kind {
        DumpKind::Phd => "Portable heap dump",
        DumpKind::Hprof => "HPROF heap dump",
        DumpKind::Javacore => "Javacore",
        DumpKind::Snap => "Snap trace",
        DumpKind::Core => "System core",
    }
}

fn source(ui: &mut Ui, cx: &mut Cx, v: &ViewCx) {
    let pal = cx.pal;
    let Some(s) = v.report.and_then(|r| r.source.as_ref()) else { return };
    card(ui, &pal, |ui| {
        ui.set_min_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 4.0;
        let width = if s.pointer_bytes == 8 { "64-bit" } else { "32-bit" };
        heading(ui, cx, "Heap dump", &format!("PHD version {}, {width}. {} records read.", s.phd_version, fmt::count(s.records)));
        fact(ui, cx, "Classes", &fmt::count(s.classes));
        fact(ui, cx, "Objects", &fmt::count(s.instances));
        fact(ui, cx, "Object arrays", &fmt::count(s.object_arrays));
        fact(ui, cx, "Primitive arrays", &fmt::count(s.primitive_arrays));
        if s.synthesized_array_classes > 0 {
            fact(ui, cx, "Array classes added", &fmt::count(s.synthesized_array_classes));
        }
        if s.placeholder_bytes > 0 {
            ui.add_space(4.0);
            label(
                ui,
                &format!("A PHD records the size of each array but not its contents: {} of array contents are not in the file itself.", fmt::bytes(s.placeholder_bytes)),
                Type::Caption,
                pal.text_tertiary,
            );
        }
        ui.add_space(4.0);
        label_elided(ui, &s.build, Type::MonoSmall, pal.text_tertiary).on_hover_text(&s.build);
    });
}

fn coverage(ui: &mut Ui, cx: &mut Cx, v: &ViewCx) {
    if v.view.grouping.member(DumpKind::Hprof).is_some() {
        return;
    }
    let pal = cx.pal;
    card(ui, &pal, |ui| {
        ui.set_min_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 4.0;
        let Some(c) = v.report.and_then(|r| r.coverage.as_ref()) else {
            heading(ui, cx, "Recovery from the system core", "");
            label(
                ui,
                "This PHD records objects and their references. Original field names and primitive array contents require a matching system core. Retained sizes and the dominator tree depend on the roots reconstructed for this event.",
                Type::Callout,
                pal.text_secondary,
            );
            return;
        };
        let source = v.report.and_then(|r| r.source.as_ref());
        let arrays = source.map(|s| s.primitive_arrays).unwrap_or(0);
        let summary = if arrays > 0 {
            format!("The core filled in the contents of {} of primitive arrays and named {} objects' fields.", fmt::percent(c.primitive_arrays, arrays), fmt::count(c.named_objects))
        } else {
            "What the core filled in that the PHD does not carry.".to_string()
        };
        heading(ui, cx, "Recovery from the system core", &summary);
        fact(ui, cx, "Primitive arrays with contents", &format!("{} ({})", fmt::count(c.primitive_arrays), fmt::bytes(c.primitive_bytes)));
        fact(ui, cx, "Object arrays", &fmt::count(c.object_arrays));
        fact(ui, cx, "Objects with named fields", &fmt::count(c.named_objects));
        fact(ui, cx, "Field declarations", &fmt::count(c.instance_field_declarations));
        fact(ui, cx, "Static values", &fmt::count(c.static_values));
        fact(ui, cx, "Class loader links", &fmt::count(c.loader_links));
        if c.array_fallbacks + c.field_fallbacks > 0 {
            ui.add_space(4.0);
            label(
                ui,
                &format!(
                    "{} arrays and {} objects could not be checked against the core and kept the PHD's view of them.",
                    fmt::count(c.array_fallbacks),
                    fmt::count(c.field_fallbacks)
                ),
                Type::Caption,
                pal.warn,
            );
        }
        if let Some(csv) = &c.fallback_csv {
            ui.horizontal(|ui| {
                label_elided(ui, &csv.display().to_string(), Type::MonoSmall, pal.text_tertiary);
                if button(ui, cx, "Reveal", ButtonKind::Quiet).clicked() {
                    cx.actions.push(Action::Reveal(csv.clone()));
                }
            });
        }
    });
}

fn roots(ui: &mut Ui, cx: &mut Cx, v: &ViewCx) {
    let pal = cx.pal;
    card(ui, &pal, |ui| {
        ui.set_min_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 4.0;
        let summary = v.report.and_then(|r| r.roots.as_ref());
        let used = summary.map(|r| r.mode);
        let line = match (summary, used) {
            (Some(r), Some(RootMode::SyntheticAnchors)) => format!("{} roots were recovered, and every class is anchored so nothing in the dump is lost.", fmt::count(r.recovered())),
            (Some(r), Some(RootMode::RecoveredOnly)) => format!("Only the {} roots recovered from the companions were used. Paths to them are backed by evidence.", fmt::count(r.recovered())),
            _ => "Where the analysis starts walking the heap from.".to_string(),
        };
        heading(ui, cx, "GC roots", &line);
        if let Some(r) = summary {
            fact(ui, cx, "Thread roots", &fmt::count(r.thread_roots));
            if r.vm_thread_roots > 0 {
                fact(ui, cx, "VM thread roots", &fmt::count(r.vm_thread_roots));
            }
            fact(ui, cx, "JNI global references", &fmt::count(r.jni_globals));
            fact(ui, cx, "Permanent classes", &fmt::count(r.permanent_classes));
            if r.synthetic_anchors > 0 {
                fact(ui, cx, "Anchors added", &fmt::count(r.synthetic_anchors));
            }
            fact(ui, cx, "Stack frames", &format!("{}{}", fmt::count(r.stack_frames), if r.omitted_frames > 0 { format!(" ({} left out)", r.omitted_frames) } else { String::new() }));
        }
        ui.add_space(8.0);
        let mut choice = match v.session.settings.roots {
            RootMode::SyntheticAnchors => 0,
            RootMode::RecoveredOnly => 1,
        };
        if widgets::segmented(ui, cx, ("roots", v.view.id), &["Recovered and anchors", "Recovered only"], &mut choice) {
            cx.actions.push(Action::SetRoots(if choice == 0 { RootMode::SyntheticAnchors } else { RootMode::RecoveredOnly }));
        }
        let wanted = v.session.settings.roots;
        if used.is_some_and(|u| u != wanted) {
            ui.horizontal(|ui| {
                label(ui, "Applies from the next analysis.", Type::Caption, pal.text_secondary);
                let busy = v.run.is_some_and(|r| r.active());
                if !busy && v.run.is_some_and(|r| r.state == RunState::Done) && button(ui, cx, "Analyze again", ButtonKind::Quiet).clicked() {
                    cx.actions.push(Action::Run(v.view.id));
                }
            });
        } else {
            label(
                ui,
                if wanted == RootMode::SyntheticAnchors { "Anchors keep every class reachable. A change applies from the next analysis." } else { "Objects not reachable from a recovered root are left out. A change applies from the next analysis." },
                Type::Caption,
                pal.text_tertiary,
            );
        }
    });
}

fn validation(ui: &mut Ui, cx: &mut Cx, v: &ViewCx) {
    let pal = cx.pal;
    let Some(val) = v.report.and_then(|r| r.validation.as_ref()) else { return };
    card(ui, &pal, |ui| {
        ui.set_min_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 4.0;
        let source = v.report.and_then(|r| r.source.as_ref());
        let agree = source.is_none_or(|s| s.instances == val.instances && s.object_arrays == val.object_arrays && s.primitive_arrays == val.primitive_arrays);
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(18.0, 20.0), Sense::hover());
            if agree && val.missing_roots == 0 {
                widgets::icon::check(ui.painter(), r.center(), 14.0, pal.good);
            } else {
                widgets::icon::alert(ui.painter(), r.center(), 15.0, pal.warn);
            }
            label(ui, "Read-back check", Type::Headline, pal.text);
        });
        let line = if agree && val.missing_roots == 0 {
            "The generated HPROF was read back on its own and every count matches the heap dump."
        } else if !agree {
            "The generated HPROF was read back on its own and its counts differ from the heap dump. Treat totals with care."
        } else {
            "The generated HPROF reads back, but some roots point at objects it does not contain."
        };
        label(ui, line, Type::Callout, pal.text_secondary);
        ui.add_space(2.0);
        fact(ui, cx, "Objects", &fmt::count(val.instances));
        fact(ui, cx, "Arrays", &fmt::count(val.object_arrays + val.primitive_arrays));
        fact(ui, cx, "Classes", &fmt::count(val.classes));
        fact(ui, cx, "Roots", &fmt::count(val.roots));
        if val.missing_roots > 0 {
            fact(ui, cx, "Roots without an object", &fmt::count(val.missing_roots));
        }
        fact(ui, cx, "File", &format!("{} · {} · {}-byte IDs", fmt::bytes(val.bytes), val.version, val.id_bytes));
    });
}

fn storage(ui: &mut Ui, cx: &mut Cx, v: &ViewCx) {
    let pal = cx.pal;
    let Some(s) = v.report.and_then(|r| r.storage.as_ref()) else { return };
    card(ui, &pal, |ui| {
        ui.set_min_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 4.0;
        let memory = s.mode == "memory";
        let line = if memory {
            format!("The index needs about {} and fits comfortably in this machine's {}, so it was kept in memory.", fmt::bytes(s.estimated_index_bytes), fmt::bytes(s.physical_memory_bytes))
        } else {
            format!("The index needs about {}, more than half of this machine's {}, so it was kept on disk. Queries are a little slower.", fmt::bytes(s.estimated_index_bytes), fmt::bytes(s.physical_memory_bytes))
        };
        heading(ui, cx, if memory { "Index kept in memory" } else { "Index kept on disk" }, &line);
    });
}

fn hprof(ui: &mut Ui, cx: &mut Cx, v: &ViewCx) {
    let pal = cx.pal;
    let Some(path) = v.report.and_then(|r| r.hprof.clone()) else { return };
    card(ui, &pal, |ui| {
        ui.set_min_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 6.0;
        let generated = v.view.grouping.heap.as_ref() != Some(&path);
        heading(
            ui,
            cx,
            if generated { "Generated HPROF" } else { "HPROF" },
            if generated { "The heap dump converted to HPROF, so other tools (Eclipse MAT, VisualVM) can open it too." } else { "The analysis read this file directly." },
        );
        label_elided(ui, &path.display().to_string(), Type::Mono, pal.text).on_hover_text(path.display().to_string());
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if button(ui, cx, if cfg!(windows) { "Show in Explorer" } else { "Reveal" }, ButtonKind::Secondary).clicked() {
                cx.actions.push(Action::Reveal(path.clone()));
            }
            if button(ui, cx, "Copy path", ButtonKind::Quiet).clicked() {
                cx.actions.push(Action::Copy(path.display().to_string()));
                cx.actions.push(Action::Toast("Path copied".into()));
            }
        });
    });
}

//! The window: a sidebar of dump instances beside the instance being read.
//!
//! A frame goes: take in what the background threads said, draw from that state while
//! collecting [`Action`]s, then carry the actions out. Drawing never mutates the session, so
//! what is on screen is always one consistent picture.

use std::path::PathBuf;
use std::time::Duration;

use egui::epaint::{RectShape, Shadow};
use egui::{pos2, vec2, Align, Align2, CornerRadius, Id, Layout, Margin, Rect, Response, ScrollArea, Sense, Shape, Stroke, StrokeKind, Ui, UiBuilder};
use tenure_core::associate::{Grade, Role};
use tenure_core::instance::{InstanceId, InstanceView, Phase};
use tenure_core::settings::ThemeChoice;
use tenure_core::DumpKind;

use crate::motion::{self, Motion, FADE, LAYOUT, PROGRESS, SHEET, SNAPPY};
use crate::paths::Paths;
use crate::session::{self, Action, Run, RunState, Session};
use crate::shot::Shot;
use crate::theme::{self, Palette, Type};
use crate::views::{self, ViewCx, ViewState};
use crate::widgets::{self, button, feedback, icon, label, label_elided, text, text_in, ButtonKind, Cx, Mark};
use crate::{fmt, platform};

const SIDEBAR: f32 = 296.0;

#[derive(Debug, Default, Clone)]
pub struct Args {
    pub version: bool,
    pub self_test: bool,
    /// Synthetic data instead of a real folder: for interface work.
    pub demo: bool,
    pub watch: Option<PathBuf>,
    pub screenshot: Option<PathBuf>,
    pub after_ms: Option<u64>,
    pub theme: Option<ThemeChoice>,
    pub tab: Option<usize>,
    /// Start with nothing selected (to look at the empty state).
    pub empty: bool,
    /// Select the n-th instance in the sidebar (from 0) instead of the first.
    pub select: Option<usize>,
    /// Ask for the selected instance to be analyzed at startup.
    pub analyze: bool,
    /// Open the inspector on the first suspect once the analysis has finished.
    pub inspect: bool,
    /// Open the settings popover.
    pub settings: bool,
    /// Open things that otherwise need a click: the first dominators, the first threads, the
    /// largest class's instances.
    pub expand: bool,
    /// Type this HeapQL statement into the Query tab and run it.
    pub query: Option<String>,
    /// Type this into the Histogram and Threads filters.
    pub filter: Option<String>,
}

impl Args {
    pub fn parse(mut args: impl Iterator<Item = String>) -> Result<Args, String> {
        let mut out = Args::default();
        while let Some(arg) = args.next() {
            let mut value = |name: &str| args.next().ok_or(format!("{name} needs a value"));
            match arg.as_str() {
                "--version" | "-V" => out.version = true,
                "--self-test" => out.self_test = true,
                "--demo" => out.demo = true,
                "--empty" => out.empty = true,
                "--analyze" => out.analyze = true,
                "--inspect" => out.inspect = true,
                "--settings" => out.settings = true,
                "--expand" => out.expand = true,
                "--query" => out.query = Some(value("--query")?),
                "--filter" => out.filter = Some(value("--filter")?),
                "--select" => out.select = Some(value("--select")?.parse().map_err(|_| "--select takes a number")?),
                "--watch" => out.watch = Some(value("--watch")?.into()),
                "--screenshot" => out.screenshot = Some(value("--screenshot")?.into()),
                "--after" => out.after_ms = Some(value("--after")?.parse().map_err(|_| "--after takes milliseconds")?),
                "--tab" => {
                    let name = value("--tab")?.to_ascii_lowercase();
                    out.tab = Some(views::TABS.iter().position(|t| t.to_ascii_lowercase() == name).ok_or(format!("no tab named {name}"))?);
                }
                "--theme" => {
                    out.theme = Some(match value("--theme")?.as_str() {
                        "light" => ThemeChoice::Light,
                        "dark" => ThemeChoice::Dark,
                        _ => ThemeChoice::System,
                    })
                }
                path if !path.starts_with('-') => out.watch = Some(path.into()),
                other => return Err(format!("unknown option {other}")),
            }
        }
        Ok(out)
    }
}

/// What the interface itself remembers: where the user is looking.
#[derive(Default)]
pub struct UiState {
    pub selected: Option<InstanceId>,
    pub tab: usize,
    /// Which way the last tab change went, so the incoming view arrives from that side.
    pub tab_dir: f32,
    pub views: ViewState,
    pub settings_open: bool,
    /// The settings button, which the popover grows out of.
    pub settings_anchor: Option<Rect>,
}

/// States asked for on the command line that can only be reached once data has arrived.
#[derive(Default)]
struct Pending {
    inspect: bool,
    expand: bool,
    query: Option<String>,
}

pub struct TenureApp {
    session: Session,
    motion: Motion,
    state: UiState,
    applied_dark: Option<bool>,
    shot: Option<Shot>,
    pending: Pending,
}

impl TenureApp {
    pub fn new(cc: &eframe::CreationContext<'_>, args: Args) -> TenureApp {
        theme::install_fonts(&cc.egui_ctx);
        let paths = Paths::locate();
        let mut settings = if args.demo { Default::default() } else { paths.load() };
        if let Some(theme) = args.theme {
            settings.theme = theme;
        }
        let session = Session::new(&cc.egui_ctx, paths, settings, args.demo, args.watch.clone());
        let mut session = session;
        let mut state = UiState { tab: args.tab.unwrap_or(0), settings_open: args.settings, ..Default::default() };
        if !args.empty {
            let list = session.instances();
            state.selected = list.get(args.select.unwrap_or(0)).or(list.first()).map(|v| v.id);
        }
        if let (true, Some(id)) = (args.analyze, state.selected) {
            session.apply(vec![Action::Run(id)]);
        }
        if let Some(filter) = &args.filter {
            state.views.histogram.filter = filter.clone();
            state.views.threads.filter = filter.clone();
        }
        let pending = Pending { inspect: args.inspect, expand: args.expand, query: args.query.clone() };
        let shot = args.screenshot.map(|path| Shot::new(path, Duration::from_millis(args.after_ms.unwrap_or(1500))));
        TenureApp { session, motion: Motion::default(), state, applied_dark: None, shot, pending }
    }
}

impl eframe::App for TenureApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        egui::Rgba::from(Palette::of(self.applied_dark.unwrap_or(false)).window).to_array()
    }

    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let dark = match self.session.settings.theme {
            ThemeChoice::Light => false,
            ThemeChoice::Dark => true,
            ThemeChoice::System => ctx.system_theme() == Some(egui::Theme::Dark),
        };
        let pal = Palette::of(dark);
        if self.applied_dark != Some(dark) {
            self.applied_dark = Some(dark);
            theme::apply(&ctx, &pal);
            let [r, g, b, _] = pal.window.to_array();
            platform::tint_title_bar(frame, dark, (r as u32) << 16 | (g as u32) << 8 | b as u32);
        }

        self.session.pump();
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
        if !dropped.is_empty() {
            self.session.add_paths(dropped);
        }
        // Follow what arrives, unless the user is already reading something.
        let arrived: Vec<InstanceId> = self.session.arrived.drain(..).collect();
        if self.state.selected.and_then(|id| self.session.instance(id)).is_none() {
            self.state.selected = arrived.first().copied();
        }

        self.motion.reduce = self.session.settings.reduce_motion.unwrap_or_else(platform::reduce_motion);
        self.motion.begin_frame(&ctx);
        let mut actions = Vec::new();
        keyboard(&ctx, &self.session, &self.state, &mut actions);
        startup(&self.session, &mut self.state, &mut self.pending, &mut actions);
        {
            let mut cx = Cx { pal, motion: &mut self.motion, actions: &mut actions };
            egui::Panel::left("sidebar")
                .exact_size(SIDEBAR)
                .resizable(false)
                .show_separator_line(false)
                .frame(egui::Frame::new().fill(pal.window))
                .show(ui, |ui| sidebar(ui, &mut cx, &self.session, &mut self.state));
            egui::CentralPanel::default().frame(egui::Frame::new().fill(pal.surface)).show(ui, |ui| {
                match self.state.selected.and_then(|id| self.session.instance(id)) {
                    Some(view) => instance_page(ui, &mut cx, &self.session, &mut self.state, view),
                    None => empty_state(ui, &mut cx, &self.session),
                }
            });
            let anchor = self.state.settings_anchor.unwrap_or(Rect::NOTHING);
            let popover = views::settings::popover(&ctx, &mut cx, &self.session.settings, anchor, self.state.settings_open);
            // A click anywhere else puts the popover away.
            if let (true, Some(rect)) = (self.state.settings_open, popover) {
                let outside = ctx.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !rect.contains(p) && !anchor.contains(p)));
                if outside {
                    cx.actions.push(Action::ShowSettings(false));
                }
            }
            overlays(&ctx, &mut cx, &self.session);
        }
        self.motion.end_frame(&ctx);

        for action in self.session.apply(actions) {
            let views = &mut self.state.views;
            match action {
                Action::Select(id) => {
                    if self.state.selected != id {
                        views.inspector = None;
                        views.inspector_back.clear();
                    }
                    self.state.selected = id;
                }
                // Opened from a view: a fresh start. Following references inside the sheet
                // keeps its own back stack.
                Action::Inspect(job, object) => {
                    views.inspector_back.clear();
                    views.inspector = Some((job, object));
                    views.inspector_last = views.inspector;
                }
                Action::CloseInspector => {
                    views.inspector = None;
                    views.inspector_back.clear();
                }
                Action::ShowSettings(open) => self.state.settings_open = open,
                Action::ShowTab(tab) => set_tab(&mut self.state, &mut self.motion, tab),
                _ => {}
            }
        }
        if let Some(shot) = &mut self.shot {
            shot.frame(&ctx);
        }
    }
}

// -------------------------------------------------------------------------------- sidebar

fn sidebar(ui: &mut Ui, cx: &mut Cx, session: &Session, state: &mut UiState) {
    let pal = cx.pal;
    let full = ui.max_rect();
    // Painted over the footer as well, so the edge runs the full height.
    ctx_edge(ui, full, &pal);
    egui::Panel::bottom("sidebar-foot")
        .resizable(false)
        .show_separator_line(false)
        .frame(egui::Frame::new().fill(pal.window).inner_margin(Margin { left: 12, right: 12, top: 8, bottom: 12 }))
        .show(ui, |ui| {
            let line = ui.max_rect();
            ui.painter().hline(line.x_range(), line.top() - 8.0, pal.hairline_stroke());
            let open = state.settings_open;
            let resp = views::settings::button(ui, cx, open);
            state.settings_anchor = Some(resp.rect);
            if resp.clicked() {
                cx.actions.push(Action::ShowSettings(!open));
            }
        });
    egui::Frame::new().inner_margin(Margin { left: 12, right: 12, top: 14, bottom: 0 }).show(ui, |ui| {
        ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
        watch_block(ui, cx, session);
        ui.add_space(8.0);
        widgets::hairline(ui, &pal);
        ui.add_space(2.0);
        instance_list(ui, cx, session, state);
    });
}

fn watch_block(ui: &mut Ui, cx: &mut Cx, session: &Session) {
    let pal = cx.pal;
    let dir = session.settings.watch_dir.as_ref();
    let receiving = session.copying.len();
    egui::Frame::new().inner_margin(Margin::symmetric(6, 0)).show(ui, |ui| {
        ui.spacing_mut().item_spacing = vec2(6.0, 3.0);
        ui.horizontal(|ui| {
            let (dot, _) = ui.allocate_exact_size(vec2(8.0, 14.0), Sense::hover());
            let live = cx.motion.to("watch-live", dir.is_some() as u8 as f32, FADE);
            ui.painter().circle_filled(dot.center(), 3.5, Palette::mix(pal.text_tertiary, pal.good, live));
            let status = match (dir.is_some(), receiving) {
                (false, _) => "Not watching".to_string(),
                (true, 0) => "Watching".to_string(),
                (true, 1) => "Receiving 1 file".to_string(),
                (true, n) => format!("Receiving {n} files"),
            };
            label(ui, &status, Type::Overline, pal.text_secondary);
        });
        match dir {
            Some(dir) => {
                let name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| dir.display().to_string());
                label_elided(ui, &name, Type::Headline, pal.text);
                label_elided(ui, &dir.display().to_string(), Type::Caption, pal.text_tertiary);
            }
            None => {
                label(ui, "No folder chosen", Type::Headline, pal.text);
                label(ui, "Choose one, or drop dumps on the window.", Type::Caption, pal.text_tertiary);
            }
        }
        if receiving > 0 {
            // Bytes so far, as proof that something is happening; the total is not known.
            let so_far: u64 = session.copying.values().sum();
            label(ui, &format!("{} so far", fmt::bytes(so_far)), Type::Caption, pal.text_secondary);
        }
    });
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        if button(ui, cx, if dir.is_some() { "Change folder…" } else { "Choose folder…" }, ButtonKind::Quiet).clicked() {
            cx.actions.push(Action::ChooseFolder);
        }
        if button(ui, cx, "Add files…", ButtonKind::Quiet).clicked() {
            cx.actions.push(Action::OpenFiles);
        }
    });
    let row = ui.horizontal(|ui| {
        ui.add_space(6.0);
        let on = session.settings.autostart;
        let text_w = ui.available_width() - 44.0;
        ui.allocate_ui_with_layout(vec2(text_w, 20.0), Layout::left_to_right(Align::Center), |ui| {
            label_elided(ui, "Analyze dumps as they arrive", Type::Callout, pal.text);
        });
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.add_space(4.0);
            if widgets::toggle(ui, cx, "Analyze dumps as they arrive", on).clicked() {
                cx.actions.push(Action::SetAutostart(!on));
            }
        });
    });
    let _ = row;
}

fn instance_list(ui: &mut Ui, cx: &mut Cx, session: &Session, state: &UiState) {
    let pal = cx.pal;
    ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        let instances = session.instances();
        if instances.is_empty() {
            ui.add_space(18.0);
            let msg = if session.settings.watch_dir.is_some() { "No dumps in this folder yet." } else { "Dumps you add are listed here, grouped by the event that produced them." };
            egui::Frame::new().inner_margin(Margin::symmetric(6, 0)).show(ui, |ui| label(ui, msg, Type::Callout, pal.text_tertiary));
            return;
        }
        let pill = ui.painter().add(Shape::Noop);
        let origin = ui.cursor().top();
        let mut last_day = None;
        let mut selected_rect = None;
        for view in instances {
            let day = view.grouping.stamp.map(|s| s.date);
            if last_day != Some(day) {
                last_day = Some(day);
                ui.add_space(10.0);
                egui::Frame::new().inner_margin(Margin::symmetric(6, 0)).show(ui, |ui| label(ui, &day.map(session::day).unwrap_or_else(|| "Undated".into()), Type::Overline, pal.text_tertiary));
                ui.add_space(3.0);
            }
            let selected = state.selected == Some(view.id);
            let resp = instance_row(ui, cx, session, view, selected);
            if selected {
                selected_rect = Some(resp.rect);
            }
            if resp.clicked() {
                cx.actions.push(Action::Select(Some(view.id)));
            }
        }
        ui.add_space(12.0);
        // The selection is one pill that travels between rows, not a highlight per row.
        let shown = cx.motion.to("sel-shown", selected_rect.is_some() as u8 as f32, FADE);
        if let Some(rect) = selected_rect {
            let target = rect.top() - origin;
            if !cx.motion.known("sel-y") {
                cx.motion.set("sel-y", target);
            }
            let y = cx.motion.to("sel-y", target, SNAPPY);
            let at = Rect::from_min_size(pos2(rect.left(), origin + y), rect.size());
            ui.painter().set(pill, RectShape::filled(at, CornerRadius::same(9), Palette::fade(pal.accent_soft, shown)));
        }
    });
}

fn mark_of(view: &InstanceView, kind: DumpKind) -> Mark {
    if kind.is_heap() {
        return if view.grouping.heap.is_some() { Mark::Present } else { Mark::Missing };
    }
    match view.grouping.member(kind) {
        Some(m) if m.role != Role::Alternate && m.grade == Grade::Confirmed => Mark::Present,
        Some(m) if m.role != Role::Alternate => Mark::Tentative,
        _ => Mark::Missing,
    }
}

fn instance_row(ui: &mut Ui, cx: &mut Cx, session: &Session, view: &InstanceView, selected: bool) -> Response {
    let pal = cx.pal;
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 56.0), Sense::click());
    let title = session::title(view);
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::ListBoxOption, true, selected, &title));
    let (hover, press) = feedback(cx, &resp);
    // New arrivals rise into place; the only bounce in the application, because a drop carried momentum.
    let appear = cx.motion.from(("row-in", view.id), 0.0, 1.0, motion::DROP);
    let run = session.runs.get(&view.id);
    let progress = run.filter(|r| r.active()).map(|r| cx.motion.from(("row-progress", view.id), 0.0, r.progress.overall(), PROGRESS));
    if !ui.is_rect_visible(rect) {
        return resp;
    }
    let opacity = appear.clamp(0.0, 1.0);
    let body = rect.translate(vec2(0.0, (1.0 - appear) * 12.0));
    let p = ui.painter();
    if !selected {
        p.rect_filled(body, CornerRadius::same(9), Palette::fade(pal.hover, hover * opacity));
    }
    p.rect_filled(body, CornerRadius::same(9), Palette::fade(pal.pressed, press * 0.7));
    if resp.has_focus() {
        p.rect_stroke(body, CornerRadius::same(9), Stroke::new(2.0, pal.accent), StrokeKind::Inside);
    }

    // State, at the leading edge: where this instance is on its way to being readable.
    let c = pos2(body.left() + 20.0, body.center().y);
    let time = ui.input(|i| i.time);
    let track = Palette::fade(pal.text_tertiary, 0.28);
    match (run.map(|r| r.state), view.phase) {
        (Some(RunState::Running), _) => widgets::ring(p, c, 8.0, 2.2, progress.unwrap_or(0.0), pal.accent, track),
        (Some(RunState::Queued), _) => widgets::spinner(p, c, 8.0, 2.2, time, pal.text_tertiary, track),
        (Some(RunState::Done), _) => {
            p.circle_filled(c, 9.0, Palette::fade(pal.good, 0.16 * opacity));
            icon::check(p, c, 11.0, Palette::fade(pal.good, opacity));
        }
        (Some(RunState::Failed), _) => icon::alert(p, c, 15.0, Palette::fade(pal.bad, opacity)),
        (_, Phase::Gathering) => widgets::spinner(p, c, 8.0, 2.2, time, pal.accent, track),
        (_, Phase::WaitingForHeap) => {
            p.circle_stroke(c, 8.0, Stroke::new(1.5, track));
        }
        _ => {
            p.circle_filled(c, 3.0, Palette::fade(pal.text_tertiary, 0.7 * opacity));
        }
    }
    if matches!((run.map(|r| r.state), view.phase), (Some(RunState::Queued | RunState::Running), _) | (None, Phase::Gathering)) {
        ui.ctx().request_repaint_after(Duration::from_millis(33));
    }

    let left = body.left() + 40.0;
    let marks_w = 4.0 * 15.0 + 3.0 * 3.0;
    text_in(p, pos2(left, body.top() + 9.0), Align2::LEFT_TOP, &title, Type::BodyStrong, Palette::fade(pal.text, opacity), body.right() - 10.0 - left);
    text_in(p, pos2(left, body.top() + 31.0), Align2::LEFT_TOP, &session::subtitle(view), Type::Caption, Palette::fade(pal.text_secondary, opacity), body.right() - 18.0 - marks_w - left);
    for (i, kind) in [DumpKind::Phd, DumpKind::Javacore, DumpKind::Snap, DumpKind::Core].into_iter().enumerate() {
        let x = body.right() - 10.0 - marks_w + 7.5 + i as f32 * 18.0;
        widgets::kind_mark(p, pos2(x, body.top() + 38.5), 15.0, kind, mark_of(view, kind), &pal, opacity);
    }
    resp
}

fn ctx_edge(ui: &Ui, full: Rect, pal: &Palette) {
    let p = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Middle, Id::unique("sidebar-edge")));
    p.vline(full.right() - 0.5, full.y_range(), pal.hairline_stroke());
}

// ------------------------------------------------------------------------------- keyboard

/// Shortcuts that work wherever the focus is, except where a text field needs the key.
fn keyboard(ctx: &egui::Context, session: &Session, state: &UiState, actions: &mut Vec<Action>) {
    use egui::{Key, Modifiers};
    let typing = ctx.egui_wants_keyboard_input();
    ctx.input_mut(|i| {
        for (n, key) in [Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5, Key::Num6, Key::Num7].into_iter().enumerate() {
            if i.consume_key(Modifiers::COMMAND, key) {
                actions.push(Action::ShowTab(n));
            }
        }
        if i.consume_key(Modifiers::COMMAND, Key::O) {
            actions.push(Action::ChooseFolder);
        }
        if typing {
            return;
        }
        if i.key_pressed(Key::Escape) {
            if state.settings_open {
                actions.push(Action::ShowSettings(false));
            } else if state.views.inspector.is_some() {
                actions.push(Action::CloseInspector);
            }
        }
        let step = i.consume_key(Modifiers::NONE, Key::ArrowDown) as i32 - i.consume_key(Modifiers::NONE, Key::ArrowUp) as i32;
        if step != 0 {
            let list: Vec<InstanceId> = session.instances().iter().map(|v| v.id).collect();
            let at = state.selected.and_then(|s| list.iter().position(|id| *id == s));
            let next = match at {
                Some(at) => (at as i32 + step).clamp(0, list.len() as i32 - 1) as usize,
                None => 0,
            };
            if let Some(id) = list.get(next) {
                actions.push(Action::Select(Some(*id)));
            }
        }
    });
}

fn set_tab(state: &mut UiState, motion: &mut Motion, tab: usize) {
    let tab = tab.min(views::TABS.len() - 1);
    if tab != state.tab {
        state.tab_dir = if tab > state.tab { 1.0 } else { -1.0 };
        state.tab = tab;
        motion.set("tab-in", 0.0);
    }
}

/// Carry out command-line requests once the data they need exists (for screenshots).
fn startup(session: &Session, state: &mut UiState, pending: &mut Pending, actions: &mut Vec<Action>) {
    use tenure_engine::{Answer, Query};
    let Some(run) = state.selected.and_then(|id| session.runs.get(&id)) else { return };
    let Some(report) = run.report.as_ref() else { return };
    if pending.expand && report.retained_ready && state.views.histogram.selected.is_none() {
        // The top class among those the filter leaves visible, so the detail matches a row.
        let needle = state.views.histogram.filter.trim().to_lowercase().replace('/', ".");
        let visible = report.histogram.iter().filter(|c| crate::fmt::class(&c.class_name).to_lowercase().contains(&needle));
        if let Some(top) = visible.max_by_key(|c| c.retained.unwrap_or(c.shallow)) {
            state.views.histogram.selected = Some(top.class_name.clone());
        }
        if let Some(threads) = &report.javacore {
            for (i, _) in threads.threads.iter().enumerate().filter(|(_, t)| !t.frames.is_empty()).take(2) {
                state.views.threads.expanded.insert(i);
            }
        }
    }
    let Some(job) = run.report_job.filter(|_| report.retained_ready && run.state == RunState::Done) else { return };
    if pending.inspect {
        pending.inspect = false;
        if let Some(object) = report.suspects.iter().find_map(|s| s.object_id) {
            actions.push(Action::Inspect(job, object));
        }
    }
    if let Some(text) = pending.query.take() {
        state.views.query.run(&text);
    }
    if pending.expand {
        // Open the first row at each level, three levels down, as the answers come in.
        let mut parent = None;
        for _ in 0..3 {
            match session.answers.get(job, &Query::Dominated { object: parent }) {
                session::Lookup::Ready(Answer::Objects(list)) => match list.first() {
                    Some(first) if first.has_children => {
                        state.views.dominators.expanded.insert(first.id);
                        parent = Some(first.id);
                    }
                    _ => break,
                },
                _ => return,
            }
        }
        pending.expand = false;
    }
}

// ----------------------------------------------------------------------------------- page

fn instance_page(ui: &mut Ui, cx: &mut Cx, session: &Session, state: &mut UiState, view: &InstanceView) {
    let pal = cx.pal;
    let run = session.runs.get(&view.id);
    egui::Frame::new().inner_margin(Margin { left: 28, right: 28, top: 22, bottom: 0 }).show(ui, |ui| {
        ui.spacing_mut().item_spacing = vec2(8.0, 4.0);
        ui.horizontal(|ui| {
            let buttons = 210.0;
            ui.allocate_ui_with_layout(vec2((ui.available_width() - buttons).max(120.0), 56.0), Layout::top_down(Align::Min), |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                label_elided(ui, &session::title(view), Type::Display, pal.text);
                let mut line = session::subtitle(view);
                if let Some(stamp) = view.grouping.stamp {
                    line = format!("{} · {}", session::day(stamp.date), line);
                }
                if let Some(build) = &view.build {
                    line = format!("{line} · {}", build.split(" (").next().unwrap_or(build));
                }
                label_elided(ui, &line, Type::Callout, pal.text_secondary);
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| match run.map(|r| r.state) {
                Some(RunState::Queued | RunState::Running) => {
                    if button(ui, cx, "Cancel", ButtonKind::Secondary).clicked() {
                        cx.actions.push(Action::Cancel(view.id));
                    }
                }
                Some(RunState::Done) => {
                    if button(ui, cx, "Analyze again", ButtonKind::Secondary).clicked() {
                        cx.actions.push(Action::Run(view.id));
                    }
                }
                _ if view.grouping.heap.is_some() => {
                    if button(ui, cx, "Analyze", ButtonKind::Primary).clicked() {
                        cx.actions.push(Action::Run(view.id));
                    }
                }
                _ => {}
            });
        });
        ui.add_space(8.0);
        status_strip(ui, cx, session, view, run);
        ui.add_space(8.0);
        let before = state.tab;
        if widgets::segmented(ui, cx, "tabs", &views::TABS, &mut state.tab) {
            state.tab_dir = if state.tab > before { 1.0 } else { -1.0 };
            cx.motion.set("tab-in", 0.0);
        }
        ui.add_space(12.0);
    });
    widgets::hairline(ui, &pal);
    let v = ViewCx { session, view, run, report: run.and_then(|r| r.report.as_deref()) };
    let area = ui.available_rect_before_wrap();

    // The inspector is a sheet beside the view, not over it: the view gives up the room the
    // sheet needs, so nothing it shows is hidden.
    let open = state.views.inspector.is_some();
    let slide = cx.motion.to("sheet", open as u8 as f32, SHEET);
    let shown = cx.motion.to("sheet-shown", open as u8 as f32, FADE);
    let place = if cx.motion.reduce { (shown > 0.001) as u8 as f32 } else { slide };
    let room = (views::inspector::WIDTH + 12.0) * if cx.motion.reduce { open as u8 as f32 } else { slide.clamp(0.0, 1.0) };
    let content = Rect::from_min_max(area.min, pos2(area.right() - room, area.bottom()));

    let arrive = cx.motion.to("tab-in", 1.0, SNAPPY);
    // The incoming view fades up while travelling the last few points from the side its tab
    // is on.
    let rect = content.translate(vec2((1.0 - arrive) * 18.0 * state.tab_dir, 0.0));
    ui.scope_builder(UiBuilder::new().max_rect(rect).id_salt(("page", state.tab)), |ui| {
        ui.set_clip_rect(content.intersect(ui.clip_rect()));
        ui.set_opacity(arrive.clamp(0.0, 1.0));
        views::show(state.tab, ui, cx, &v, &mut state.views);
    });

    if shown > 0.005 || slide > 0.005 {
        let w = views::inspector::WIDTH;
        let off = (1.0 - place) * (w + 24.0);
        let sheet = Rect::from_min_max(pos2(area.right() - 12.0 - w + off, area.top() + 12.0), pos2(area.right() - 12.0 + off, area.bottom() - 12.0));
        ui.scope_builder(UiBuilder::new().max_rect(area).id_salt("sheet"), |ui| {
            ui.set_clip_rect(area.intersect(ui.clip_rect()));
            ui.set_opacity(shown.clamp(0.0, 1.0));
            views::inspector::show(ui, cx, session, &mut state.views, sheet, shown.clamp(0.0, 1.0));
        });
    } else if !open {
        state.views.inspector_last = None;
    }
}

/// One line under the title saying what is happening to this instance right now. It takes up
/// room only while it has something to say, and makes that room on a spring.
fn status_strip(ui: &mut Ui, cx: &mut Cx, session: &Session, view: &InstanceView, run: Option<&Run>) {
    let pal = cx.pal;
    enum Status<'a> {
        None,
        Progress(&'a Run),
        Note(String, egui::Color32),
    }
    let status = match (run, view.phase) {
        (Some(r), _) if r.active() => Status::Progress(r),
        (Some(r), _) if r.state == RunState::Failed => Status::Note(r.error.clone().unwrap_or_else(|| "The analysis stopped.".into()), pal.bad),
        (Some(r), _) if r.released => Status::Note("Tenure closed this result to make room for a newer one. Analyze again to open it.".into(), pal.warn),
        (Some(r), _) if r.stale => Status::Note("More files from this event arrived after the analysis. Analyze again to include them.".into(), pal.warn),
        (None, Phase::WaitingForHeap) => Status::Note("Waiting for the heap dump from this event. What has arrived is kept until it does.".into(), pal.text_secondary),
        (None, Phase::Gathering) => {
            let left = (view.changed_at + session.settings.settle_ms).saturating_sub(session.now());
            Status::Note(format!("Collecting the files from this event. Analysis starts in {} s.", left.div_ceil(1000).max(1)), pal.text_secondary)
        }
        _ => Status::None,
    };
    let open = cx.motion.to(("status-open", view.id), !matches!(status, Status::None) as u8 as f32, LAYOUT);
    // A failure message is the one thing on the page that must be read whole, so a note wraps
    // and the strip grows to fit it.
    let wrapped = match &status {
        Status::Note(message, _) => Some(Type::Callout.galley(ui.painter(), message, pal.text, ui.available_width() - 16.0)),
        _ => None,
    };
    let full = wrapped.as_ref().map_or(40.0, |g| (g.size().y + 16.0).max(40.0));
    let height = full * open.clamp(0.0, 1.0);
    if height < 0.5 {
        return;
    }
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    let p = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
    let fade = |c| Palette::fade(c, open);
    match status {
        Status::Progress(r) => {
            let f = cx.motion.from(("page-progress", view.id), 0.0, r.progress.overall(), PROGRESS);
            let stage = if r.state == RunState::Queued { "Waiting for the analysis in front" } else { r.progress.stage.label() };
            text(&p, rect.left_top() + vec2(0.0, 2.0), Align2::LEFT_TOP, stage, Type::CalloutStrong, fade(pal.text));
            text(&p, rect.right_top() + vec2(0.0, 2.0), Align2::RIGHT_TOP, &format!("{:.0}%", f * 100.0), Type::Callout, fade(pal.text_secondary));
            let track = Rect::from_min_size(rect.left_top() + vec2(0.0, 26.0), vec2(rect.width(), 4.0));
            widgets::bar(&p, track, f, fade(pal.accent), fade(Palette::mix(pal.surface, pal.text, 0.10)));
        }
        Status::Note(message, color) => {
            p.circle_filled(rect.left_top() + vec2(4.0, 11.0), 3.5, fade(color));
            let ink = fade(if color == pal.text_secondary { color } else { pal.text });
            if let Some(g) = wrapped {
                p.galley_with_override_text_color(rect.left_top() + vec2(16.0, 2.0), g, ink);
            } else {
                text_in(&p, rect.left_top() + vec2(16.0, 2.0), Align2::LEFT_TOP, &message, Type::Callout, ink, rect.width() - 16.0);
            }
        }
        Status::None => {}
    }
}

// ------------------------------------------------------------------------------ empty state

fn empty_state(ui: &mut Ui, cx: &mut Cx, session: &Session) {
    let pal = cx.pal;
    let area = ui.available_rect_before_wrap();
    let watching = session.settings.watch_dir.as_ref();
    let hovering = ui.input(|i| !i.raw.hovered_files.is_empty());
    // The four kinds stand apart until something is held over the window, then draw together:
    // a picture of what dropping will do.
    let gather = cx.motion.to("empty-gather", hovering as u8 as f32, motion::DROP);
    let c = area.center() - vec2(0.0, 70.0);
    let gap = egui::lerp(46.0..=37.0, gather);
    let p = ui.painter().clone();
    for (i, kind) in [DumpKind::Phd, DumpKind::Javacore, DumpKind::Snap, DumpKind::Core].into_iter().enumerate() {
        let x = c.x + (i as f32 - 1.5) * gap;
        let lift = (1.0 - gather) * [0.0, -5.0, 3.0, -2.0][i];
        widgets::kind_mark(&p, pos2(x, c.y + lift), 34.0, kind, if i == 0 || gather > 0.5 { Mark::Present } else { Mark::Tentative }, &pal, 1.0);
    }
    // With events in the sidebar but none chosen, "nothing here" would be untrue.
    let (title, body) = match watching {
        _ if !session.instances().is_empty() => (
            "Choose an event".to_string(),
            "Pick one on the left to see what held the memory. New dumps appear as soon as they finish copying.",
        ),
        Some(dir) => (
            format!("Watching {}", dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()),
            "Nothing here yet. Dumps appear as soon as they finish copying, grouped by the event that produced them.",
        ),
        None => ("Drop dumps here".to_string(), "Tenure groups the heap dump, javacore, Snap trace and system core from the same event, then starts the analysis."),
    };
    text(&p, c + vec2(0.0, 40.0), Align2::CENTER_TOP, &title, Type::Title, pal.text);
    let mut job = Type::Body.job(body, pal.text_secondary, 400.0f32.min(area.width() - 60.0));
    job.halign = Align::Center;
    let galley = p.layout_job(job);
    let body_h = galley.size().y;
    p.galley(c + vec2(0.0, 72.0), galley, pal.text_secondary);
    let (primary, secondary) = (if watching.is_some() { "Change folder…" } else { "Choose a folder to watch…" }, "Add files…");
    let width = |s: &str| Type::BodyStrong.galley(&p, s, pal.text, f32::INFINITY).size().x + 28.0;
    let total = width(primary) + 8.0 + width(secondary);
    let row = Rect::from_min_size(pos2(c.x - total / 2.0, c.y + 72.0 + body_h + 20.0), vec2(total + 2.0, 34.0));
    ui.scope_builder(UiBuilder::new().max_rect(row).layout(Layout::left_to_right(Align::Center)), |ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        if button(ui, cx, primary, if watching.is_some() { ButtonKind::Secondary } else { ButtonKind::Primary }).clicked() {
            cx.actions.push(Action::ChooseFolder);
        }
        if button(ui, cx, secondary, ButtonKind::Secondary).clicked() {
            cx.actions.push(Action::OpenFiles);
        }
    });
}

// --------------------------------------------------------------------------------- overlays

fn overlays(ctx: &egui::Context, cx: &mut Cx, session: &Session) {
    let pal = cx.pal;
    let screen = ctx.content_rect();
    let p = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, Id::unique("tenure-overlay")));

    // Something is being held over the window.
    let hovering = ctx.input(|i| !i.raw.hovered_files.is_empty());
    let t = cx.motion.to("drop-over", hovering as u8 as f32, SHEET);
    if t > 0.01 {
        let a = t.clamp(0.0, 1.0);
        p.rect_filled(screen, 0, Palette::fade(pal.scrim, a * 0.55));
        let well = screen.shrink(egui::lerp(44.0..=22.0, t));
        p.rect_filled(well, CornerRadius::same(18), Palette::fade(Palette::mix(pal.overlay, pal.accent, 0.10), a * 0.96));
        p.rect_stroke(well, CornerRadius::same(18), Stroke::new(2.0, Palette::fade(pal.accent, a)), StrokeKind::Inside);
        icon::arrow_down(&p, well.center() - vec2(0.0, 34.0), 30.0, Palette::fade(pal.accent, a));
        text(&p, well.center(), Align2::CENTER_CENTER, "Drop to add", Type::Title, Palette::fade(pal.text, a));
        text(&p, well.center() + vec2(0.0, 26.0), Align2::CENTER_CENTER, "A folder is watched. Files join the list.", Type::Callout, Palette::fade(pal.text_secondary, a));
    }

    // Toasts rise from the bottom edge and leave the way they came.
    let mut y = screen.bottom() - 22.0;
    for toast in session.toasts.iter().rev() {
        let leaving = toast.at.elapsed() > Duration::from_millis(4000);
        let t = cx.motion.from(("toast", toast.id), 0.0, if leaving { 0.0 } else { 1.0 }, SHEET);
        let galley = Type::BodyStrong.galley(&p, &toast.text, pal.text, 420.0);
        let size = galley.size() + vec2(32.0, 20.0);
        let center_x = screen.left() + SIDEBAR + (screen.width() - SIDEBAR) / 2.0;
        let rect = Rect::from_min_size(pos2(center_x - size.x / 2.0, y - size.y + (1.0 - t) * (size.y + 30.0)), size);
        let a = t.clamp(0.0, 1.0);
        p.add(Shadow { offset: [0, 6], blur: 22, spread: 0, color: Palette::fade(pal.shadow, a) }.as_shape(rect, CornerRadius::same(12)));
        p.rect_filled(rect, CornerRadius::same(12), Palette::fade(pal.overlay, a));
        p.rect_stroke(rect, CornerRadius::same(12), Stroke::new(1.0, Palette::fade(pal.hairline, a)), StrokeKind::Inside);
        p.galley(rect.min + vec2(16.0, 10.0), galley, Palette::fade(pal.text, a));
        y -= (size.y + 8.0) * a;
    }
}

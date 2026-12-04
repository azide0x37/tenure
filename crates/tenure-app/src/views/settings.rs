//! Settings: a small popover that grows out of the button at the foot of the sidebar and shrinks
//! back into it. Four choices, each taking effect at once (roots from the next analysis).

use egui::emath::TSTransform;
use egui::{pos2, vec2, Align2, Id, Order, Rect, Response, Sense, Ui};
use tenure_core::settings::{Settings, ThemeChoice};
use tenure_core::RootMode;

use crate::motion::{FADE, SNAPPY};
use crate::session::Action;
use crate::theme::{Palette, Type};
use crate::widgets::{self, feedback, icon, label, Cx};

pub const WIDTH: f32 = 328.0;

/// The button the popover belongs to: an icon and a word, quiet until hovered.
pub fn button(ui: &mut Ui, cx: &mut Cx, open: bool) -> Response {
    let pal = cx.pal;
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, open, "Settings"));
    let (hover, press) = feedback(cx, &resp);
    let on = cx.motion.to("settings-button-on", open as u8 as f32, FADE);
    let p = ui.painter();
    let body = rect.scale_from_center(1.0 - 0.02 * press);
    p.rect_filled(body, 8, Palette::fade(pal.hover, (hover + press).min(1.0)));
    p.rect_filled(body, 8, Palette::fade(pal.accent_soft, on));
    let ink = Palette::mix(Palette::mix(pal.text_secondary, pal.text, hover), pal.accent, on);
    icon::sliders(p, pos2(body.left() + 18.0, body.center().y), 15.0, ink);
    widgets::text(p, pos2(body.left() + 34.0, body.center().y), Align2::LEFT_CENTER, "Settings", Type::CalloutStrong, ink);
    if resp.has_focus() {
        widgets::focus_ring(p, body, 8, &pal);
    }
    resp
}

/// Draw the popover anchored above `anchor`. Returns where it is, for closing on a click
/// outside it.
pub fn popover(ctx: &egui::Context, cx: &mut Cx, settings: &Settings, anchor: Rect, open: bool) -> Option<Rect> {
    let pal = cx.pal;
    let grow = cx.motion.to("settings-grow", open as u8 as f32, SNAPPY);
    let shown = cx.motion.to("settings-shown", open as u8 as f32, FADE);
    if shown < 0.01 && !open {
        return None;
    }
    // It grows from the corner nearest the button, so it reads as coming out of it.
    let pivot = anchor.left_top() + vec2(0.0, -6.0);
    let id = Id::unique("tenure-settings");
    let out = egui::Area::new(id).order(Order::Foreground).fixed_pos(pivot).pivot(Align2::LEFT_BOTTOM).interactable(open).constrain(false).show(ctx, |ui| {
        ui.set_opacity(shown.clamp(0.0, 1.0));
        let frame = egui::Frame::new()
            .fill(pal.overlay)
            .corner_radius(14)
            .stroke(pal.hairline_stroke())
            .shadow(egui::epaint::Shadow { offset: [0, 10], blur: 32, spread: 0, color: pal.shadow })
            .inner_margin(egui::Margin::same(16));
        let r = frame.show(ui, |ui| {
            ui.set_width(WIDTH - 32.0);
            ui.spacing_mut().item_spacing = vec2(8.0, 6.0);
            label(ui, "Settings", Type::Headline, pal.text);
            ui.add_space(4.0);

            label(ui, "Appearance", Type::Overline, pal.text_tertiary);
            let mut theme = match settings.theme {
                ThemeChoice::System => 0,
                ThemeChoice::Light => 1,
                ThemeChoice::Dark => 2,
            };
            if widgets::segmented(ui, cx, "set-theme", &["System", "Light", "Dark"], &mut theme) {
                cx.actions.push(Action::SetTheme([ThemeChoice::System, ThemeChoice::Light, ThemeChoice::Dark][theme]));
            }
            ui.add_space(8.0);

            label(ui, "GC roots", Type::Overline, pal.text_tertiary);
            let mut roots = (settings.roots == RootMode::RecoveredOnly) as usize;
            if widgets::segmented(ui, cx, "set-roots", &["Recovered and anchors", "Recovered only"], &mut roots) {
                cx.actions.push(Action::SetRoots(if roots == 0 { RootMode::SyntheticAnchors } else { RootMode::RecoveredOnly }));
            }
            label(ui, "Applies from the next analysis.", Type::Caption, pal.text_tertiary);
            ui.add_space(8.0);

            label(ui, "When new files arrive", Type::Overline, pal.text_tertiary);
            ui.horizontal(|ui| {
                ui.allocate_ui_with_layout(vec2(ui.available_width() - 48.0, 34.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    label(ui, "Analyze the event again", Type::Callout, pal.text);
                    label(ui, "Otherwise the result is marked out of date.", Type::Caption, pal.text_tertiary);
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if widgets::toggle(ui, cx, "Analyze the event again when new files arrive", settings.rerun_on_new_evidence).clicked() {
                        cx.actions.push(Action::SetRerun(!settings.rerun_on_new_evidence));
                    }
                });
            });
            ui.add_space(8.0);

            label(ui, "Reduce motion", Type::Overline, pal.text_tertiary);
            let mut motion = match settings.reduce_motion {
                None => 0,
                Some(true) => 1,
                Some(false) => 2,
            };
            if widgets::segmented(ui, cx, "set-motion", &["System", "On", "Off"], &mut motion) {
                cx.actions.push(Action::SetReduceMotion([None, Some(true), Some(false)][motion]));
            }
            label(ui, if cfg!(windows) { "System follows the Windows setting \u{201c}Show animations\u{201d}." } else { "System follows the operating system's setting." }, Type::Caption, pal.text_tertiary);
        });
        let r = r.response.rect;
        ui.painter().hline(r.x_range().shrink(13.0), r.top() + 1.0, egui::Stroke::new(1.0, pal.highlight));
    });
    let s = egui::lerp(0.75..=1.0, grow);
    ctx.set_transform_layer(out.response.layer_id, TSTransform::new(pivot.to_vec2() * (1.0 - s), s));
    Some(out.response.rect)
}

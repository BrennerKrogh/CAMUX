use std::collections::BTreeMap;

use eframe::egui::{
    self, Align, Key, KeyboardShortcut, Layout, Modifiers, RichText, Stroke, Ui, vec2,
};

use super::{CamuxApp, Menu, NEXT_THEME};
use crate::inkling::{Prompt, PromptSettings};
use crate::theme::Palette;

#[derive(Default)]
pub(super) struct PromptEditor {
    drafts: BTreeMap<Prompt, String>,
}

impl CamuxApp {
    pub(super) fn gear_button(&mut self, ui: &mut Ui) {
        let (rect, response) = ui.allocate_exact_size(vec2(25.0, 25.0), egui::Sense::click());
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), "CAMUX menu")
        });
        let palette = Palette::for_ui(ui);
        let active = self.gear_dialog || response.hovered() || response.has_focus();
        let color = if active { palette.accent } else { palette.text };
        let fill = if active {
            palette.surface.lerp_to_gamma(palette.accent, 0.12)
        } else {
            palette.surface
        };
        let center = rect.center();
        ui.painter().circle(
            center,
            11.0,
            fill,
            Stroke::new(1.0, if active { color } else { palette.baseline }),
        );
        let outline = (0..8)
            .flat_map(|tooth| {
                [
                    (-0.50, 4.7),
                    (-0.30, 4.7),
                    (-0.23, 6.4),
                    (0.23, 6.4),
                    (0.30, 4.7),
                ]
                .map(|(offset, radius)| {
                    let angle = (tooth as f32 + offset) * std::f32::consts::TAU / 8.0;
                    center + vec2(angle.cos(), angle.sin()) * radius
                })
            })
            .collect();
        ui.painter()
            .add(egui::Shape::closed_line(outline, Stroke::new(1.0, color)));
        ui.painter()
            .circle_stroke(center, 2.15, Stroke::new(1.0, color));
        let response = response
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text("CAMUX menu");
        if response.clicked() {
            self.browser.blur();
            self.gear_dialog = true;
        }
    }

    pub(super) fn show_gear_dialog(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        if !self.gear_dialog {
            return;
        }
        let mut close = false;
        let size = ctx.content_rect().size();
        let modal = egui::Modal::new(egui::Id::unique("camux_gear_dialog"))
            .frame(egui::Frame::popup(&ctx.global_style()).inner_margin(16))
            .show(ctx, |ui| {
                ui.set_width((size.x - 64.0).clamp(280.0, 920.0));
                ui.horizontal(|ui| {
                    ui.heading("CAMUX settings");
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        close = ui.button("Done").clicked();
                    });
                });
                ui.separator();
                egui::ScrollArea::vertical()
                    .id_salt("camux_settings_page")
                    .max_height((size.y - 92.0).max(120.0))
                    .auto_shrink([false, false])
                    .show(ui, |ui| self.settings_page(ui, &mut close))
                    .inner
            });
        if modal.inner {
            if let Some(model) = &self.inkling {
                model.update_prompts(self.prompts.clone());
            }
            if let Some(storage) = frame.storage_mut() {
                self.prompts.save(storage);
                storage.flush();
            }
        }
        if close || modal.should_close() {
            self.gear_dialog = false;
        }
    }

    fn settings_page(&mut self, ui: &mut Ui, close: &mut bool) -> bool {
        ui.add_space(6.0);
        shortcuts(ui);
        ui.add_space(14.0);
        ui.horizontal_wrapped(|ui| {
            for menu in Menu::ALL {
                let showing = self.is_showing(menu);
                let action = if showing { "Hide" } else { "Open" };
                if ui
                    .add(egui::Button::selectable(showing, menu.title()))
                    .accessible_name(format!("{action} {}", menu.title()))
                    .clicked()
                {
                    self.toggle(menu, ui.ctx());
                    *close = true;
                }
            }
            if ui
                .button(format!("Theme · {}", self.theme.name()))
                .on_hover_text("Cycle theme")
                .clicked()
            {
                self.next_theme(ui.ctx());
            }
        });
        ui.add_space(18.0);
        ui.weak("Saved prompts apply to future Inkling calls. CAMUX still requests the response fields it needs.");
        let mut changed = false;
        for prompt in Prompt::ALL {
            ui.add_space(18.0);
            changed |= ui
                .push_id(prompt.title(), |ui| {
                    self.prompt_editor.show(ui, &mut self.prompts, prompt)
                })
                .inner;
        }
        changed
    }
}

impl PromptEditor {
    fn show(&mut self, ui: &mut Ui, settings: &mut PromptSettings, prompt: Prompt) -> bool {
        ui.strong(prompt.title());
        ui.label(prompt.trigger());
        ui.add_space(4.0);
        let saved = settings.text(prompt);
        let draft = self
            .drafts
            .entry(prompt)
            .or_insert_with(|| saved.to_owned());
        ui.add(
            egui::TextEdit::multiline(draft)
                .id_salt("system_prompt")
                .font(egui::TextStyle::Monospace)
                .desired_width(ui.available_width())
                .desired_rows(4)
                .hint_text("Enter the prompt for this task"),
        )
        .accessible_name(format!("{} prompt", prompt.title()));
        let mut save = false;
        ui.horizontal(|ui| {
            if ui
                .add_enabled(
                    draft != prompt.default_text(),
                    egui::Button::new("Restore default"),
                )
                .accessible_name(format!("Restore default {} prompt", prompt.title()))
                .clicked()
            {
                *draft = prompt.default_text().to_owned();
            }
            let changed = draft != saved;
            save = ui
                .add_enabled(
                    changed && !draft.trim().is_empty(),
                    egui::Button::new("Save prompt"),
                )
                .accessible_name(format!("Save {} prompt", prompt.title()))
                .clicked();
            if draft.trim().is_empty() {
                ui.weak("Enter a prompt or restore the default");
            } else if changed && !save {
                ui.weak("Unsaved changes");
            } else if draft != prompt.default_text() {
                ui.weak("Custom prompt saved");
            }
        });
        if save {
            settings.set(prompt, draft.clone());
        }
        save
    }
}

fn shortcuts(ui: &mut Ui) {
    let ctx = ui.ctx().clone();
    let key = |modifiers, key| ctx.format_shortcut(&KeyboardShortcut::new(modifiers, key));
    let action = key(Modifiers::CTRL, Key::B);
    let sequence = |suffix: &str| format!("{action}, {suffix}");
    let rows: Vec<_> = Menu::ALL
        .into_iter()
        .map(|menu| (menu.title(), ctx.format_shortcut(&menu.shortcut())))
        .chain([
            ("Cycle theme", ctx.format_shortcut(&NEXT_THEME)),
            (
                "Quit CAMUX",
                key(Modifiers::COMMAND, Key::Q),
            ),
        ])
        .chain(crate::workspace::Workspaces::shortcut_help(&ctx))
        .chain([
            ("Enter action mode", action.clone()),
            ("Split side by side", sequence("%")),
            ("Split top and bottom", sequence("\"")),
            ("Rotate the split", sequence("Space")),
            ("Focus a pane by direction", sequence("Arrow keys")),
            ("Focus the next pane", sequence("O")),
            ("Close the pane", sequence("X, Y")),
            ("Send Ctrl+B to the terminal", sequence(&action)),
            ("Cancel action mode", key(Modifiers::NONE, Key::Escape)),
            (
                "Save the current file",
                ctx.format_shortcut(&crate::editor::SAVE),
            ),
        ])
        .chain(
            camux_browser::Browser::shortcut_help(&ctx)
                .into_iter()
                .map(|(action, keys)| {
                    let action = match action {
                        "Back" => "Go back in browser",
                        "Forward" => "Go forward in browser",
                        "Zoom in" => "Increase page zoom",
                        "Zoom out" => "Decrease page zoom",
                        _ => action,
                    };
                    (action, keys)
                }),
        )
        .collect();
    if ui.available_width() >= 760.0 {
        let (left, right) = rows.split_at(rows.len().div_ceil(2));
        ui.columns(2, |columns| {
            shortcut_rows(&mut columns[0], left, 0);
            shortcut_rows(&mut columns[1], right, 1);
        });
    } else {
        shortcut_rows(ui, &rows, 0);
    }
}

fn shortcut_rows(ui: &mut Ui, rows: &[(&str, String)], column: usize) {
    let palette = Palette::for_ui(ui);
    egui::Grid::new(("settings_shortcuts", column))
        .num_columns(2)
        .spacing(vec2(18.0, 5.0))
        .show(ui, |ui| {
            for (action, keys) in rows {
                ui.label(*action);
                ui.label(
                    RichText::new(keys)
                        .monospace()
                        .color(palette.text_secondary),
                );
                ui.end_row();
            }
        });
}

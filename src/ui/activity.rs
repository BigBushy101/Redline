//! Activity page: downloads and conversions in one list. What's under way comes first, then
//! what didn't finish, then the history of everything that did.

use eframe::egui::{RichText, Ui};
use egui_phosphor::regular as icons;

use crate::app::{App, Page};
use crate::theme;

pub fn show(ui: &mut Ui, app: &mut App) {
    theme::tab_header(ui, "Activity", |_| {});
    if app.jobs.jobs.is_empty() && app.history.entries.is_empty() {
        ui.add_space(40.0);
        ui.vertical_centered(|ui| {
            ui.label(RichText::new(icons::CLOCK_COUNTER_CLOCKWISE).size(64.0).color(theme::SUBTLE));
            ui.add_space(8.0);
            ui.label(theme::heading("Nothing here yet"));
            ui.label(theme::muted("Downloads and conversions show up here."));
            ui.add_space(16.0);
            if theme::small_pill_button(ui, "Add music", true).clicked() {
                app.page = Page::Add;
            }
        });
        return;
    }
    super::queue::show(ui, app);
    super::history::show(ui, app);
}

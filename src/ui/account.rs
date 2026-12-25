//! "From your YouTube account": picks the signed-in account's liked music and playlists to
//! keep in Music. Saved, they refresh like any other collection; nothing is changed on YouTube.

use std::collections::HashSet;
use std::path::PathBuf;

use eframe::egui::{self, RichText, Spinner, Ui};
use egui_phosphor::regular as icons;
use redline_core::tools::ytdlp::{self, AccountPlaylist};

use super::saved;
use crate::app::{App, Page};
use crate::task::Task;
use crate::theme;

#[derive(Default)]
pub struct AccountPage {
    task: Option<Task<Result<Vec<AccountPlaylist>, String>>>,
    lists: Option<Result<Vec<AccountPlaylist>, String>>,
    /// The sign-in `lists` was read with; another one has other playlists.
    signed_in_as: (Option<String>, Option<PathBuf>),
    picked: HashSet<String>,
}

pub fn show(ui: &mut Ui, app: &mut App) {
    if theme::back_link(ui, "Add") {
        app.page = Page::Add;
        return;
    }
    theme::page_header(
        ui,
        "YouTube",
        "From your account",
        "Pick what to keep in your music. New songs show up here when it refreshes; nothing is changed on YouTube.",
    );
    let net = &app.settings.network;
    if !net.signs_in() {
        theme::card(ui, |ui| {
            ui.label(theme::heading("Sign in first"));
            ui.label(theme::muted(
                "Under Network & sign-in in Settings, pick the browser you're signed in to YouTube with. Firefox works best.",
            ));
            ui.add_space(6.0);
            if theme::pill_button(ui, "Open Settings", true).clicked() {
                app.page = Page::Settings;
            }
        });
        return;
    }
    if app.tools.ytdlp.is_none() {
        super::tools_banner(ui, app, "Reading your playlists needs yt-dlp. Redline can fetch it for you.");
        return;
    }

    let signed_in_as = (net.cookies_browser.clone(), net.cookies_file.clone());
    let page = &mut app.account;
    if page.signed_in_as != signed_in_as {
        *page = AccountPage { signed_in_as, ..Default::default() };
    }
    if let Some(r) = page.task.as_ref().and_then(Task::take) {
        page.task = None;
        page.lists = Some(r);
    }
    if page.lists.is_none() && page.task.is_none() {
        let (tools, net) = (app.tools.clone(), net.clone());
        page.task = Some(Task::spawn(&app.wake, move || {
            ytdlp::account_playlists(&tools, &net).map_err(|e| format!("{e:#}"))
        }));
    }

    let mut reload = false;
    let mut sync = Vec::new();
    match &page.lists {
        None => {
            ui.horizontal(|ui| {
                ui.add(Spinner::new().size(18.0).color(theme::accent().base));
                ui.label(theme::muted("Reading your playlists…"));
            });
        }
        Some(Err(e)) => {
            ui.horizontal(|ui| {
                ui.label(RichText::new(icons::WARNING_CIRCLE).size(20.0).color(theme::accent().base));
                ui.add(egui::Label::new(RichText::new(e).color(theme::TEXT)).wrap());
            });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                reload = theme::ghost_button(ui, "Try again", true).clicked();
                if theme::ghost_button(ui, "Open Settings", true).clicked() {
                    app.page = Page::Settings;
                }
            });
        }
        Some(Ok(lists)) => {
            let busy = app.saved_page.is_importing();
            ui.horizontal(|ui| {
                let n = page.picked.len();
                let label = if n == 0 { "Keep in sync".to_owned() } else { format!("Keep {n} in sync") };
                if theme::pill_button(ui, &label, n > 0 && !busy).clicked() {
                    // In the page's order, so Liked music comes first.
                    sync = lists.iter().map(|l| l.url.clone()).filter(|u| page.picked.contains(u)).collect();
                    page.picked.clear();
                }
                reload = theme::ghost_button(ui, "Reload", true).clicked();
            });
            ui.add_space(8.0);
            theme::card(ui, |ui| {
                for l in lists {
                    if app.saved.find_collection(&l.url).is_some() {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(icons::CHECK_CIRCLE).size(18.0).color(theme::accent().base));
                            ui.label(RichText::new(&l.title).color(theme::TEXT));
                            ui.label(theme::muted("In your music"));
                        });
                        continue;
                    }
                    let mut on = page.picked.contains(&l.url);
                    theme::toggle(ui, &mut on, &l.title);
                    if on {
                        page.picked.insert(l.url.clone());
                    } else {
                        page.picked.remove(&l.url);
                    }
                }
            });
        }
    }
    if reload {
        page.lists = None;
    }
    if !sync.is_empty() {
        saved::save_links(app, sync, 0);
    }
    ui.add_space(8.0);
    saved::saving_status(ui, app);
}

//! Music page: every playlist, saved collection and platform, and the songs on this PC, in one
//! list. Each row plays with one click and opens its songs in place; Manage goes on to the
//! set's own page.

use eframe::egui::{self, Align, Color32, CornerRadius, Label, Layout, Rect, RichText, Sense, Spinner, Ui, UiBuilder, vec2};
use egui_phosphor::regular as icons;
use redline_core::platform::Platform;
use redline_core::player::Command;

use super::tracks::search_box;
use super::{local, playlists, saved, search};
use crate::app::{App, Page, SetKey};
use crate::format::fmt_duration;
use crate::theme;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Filter {
    #[default]
    All,
    Playlists,
    Saved,
    Pc,
}

enum Scroll {
    /// Only as far as needed to keep the row on screen.
    Keep(SetKey),
    /// The row at the top, with its songs under it.
    Show(SetKey),
}

#[derive(Default)]
pub struct MusicPage {
    /// The set whose songs are showing under its row.
    open: Option<SetKey>,
    filter: Filter,
    query: String,
    scroll: Option<Scroll>,
    /// Show the start of the list on the next frame.
    pub to_top: bool,
}

impl MusicPage {
    /// Opens a set from elsewhere: a search result, or a link to it.
    pub fn show_set(&mut self, key: SetKey) {
        *self = Self {
            open: Some(key),
            scroll: Some(Scroll::Show(key)),
            ..Default::default()
        };
    }

    /// Back to the start of the list with nothing open.
    pub fn reset(&mut self) {
        *self = Self {
            filter: self.filter,
            to_top: true,
            ..Default::default()
        };
    }
}

/// One row of the list.
struct Set {
    key: SetKey,
    filter: Filter,
    name: String,
    meta: String,
    thumb: Option<String>,
    icon: &'static str,
    tint: Color32,
    playable: bool,
    busy: bool,
    keep_offline: bool,
}

fn sets(app: &App) -> Vec<Set> {
    let mut out = Vec::new();
    for p in &app.library.playlists {
        let mut meta = format!("Playlist · {}", saved::plural(p.tracks.len(), "song"));
        if p.duration() > 0.0 {
            meta.push_str(&format!(" · {}", fmt_duration(p.duration())));
        }
        out.push(Set {
            key: SetKey::Playlist(p.id),
            filter: Filter::Playlists,
            name: p.name.clone(),
            meta,
            thumb: p.tracks.iter().find_map(|t| t.thumbnail.clone()),
            icon: icons::PLAYLIST,
            tint: theme::accent().base,
            playable: !p.tracks.is_empty(),
            busy: false,
            keep_offline: false,
        });
    }
    let songs = app.local_page.tracks.len();
    let scanning = app.local_page.scanning();
    out.push(Set {
        key: SetKey::Local,
        filter: Filter::Pc,
        name: "On this PC".into(),
        meta: if scanning && songs == 0 { "Looking for songs…".into() } else { saved::plural(songs, "song") },
        thumb: None,
        icon: icons::HARD_DRIVES,
        tint: theme::MUTED,
        playable: songs > 0,
        busy: scanning,
        keep_offline: false,
    });
    for c in &app.saved.collections {
        let p = c.platform();
        let n = c.tracks.len() - c.removed_count();
        let mut meta = format!("{} · {}", p.label(), saved::plural(n, "song"));
        if c.sync_error.is_some() {
            meta.push_str(" · Couldn't refresh");
        }
        out.push(Set {
            key: SetKey::Collection(c.id),
            filter: Filter::Saved,
            name: c.name.clone(),
            meta,
            thumb: c.tracks.iter().find_map(|t| t.track.thumbnail.clone()),
            icon: icons::PLAYLIST,
            tint: theme::accent_for(p).base,
            playable: n > 0,
            busy: app.saved_page.is_syncing(c.id),
            keep_offline: c.keep_offline,
        });
    }
    for (p, _) in app.saved.platforms() {
        let all = app.saved.all_songs(p);
        out.push(Set {
            key: SetKey::Platform(p),
            filter: Filter::Saved,
            name: if p == Platform::Other { "From other sites".into() } else { format!("All from {}", p.label()) },
            meta: saved::plural(all.len(), "song"),
            thumb: None,
            icon: theme::platform_glyph(p),
            tint: theme::accent_for(p).base,
            playable: all.iter().any(|t| !t.removed_upstream),
            busy: false,
            keep_offline: false,
        });
    }
    out
}

fn play(app: &mut App, key: SetKey, shuffle: bool) {
    match key {
        SetKey::Playlist(id) => app.play_playlist(id, 0, shuffle),
        SetKey::Local => app.play_list(app.local_page.tracks.clone(), 0, shuffle, Some(key)),
        SetKey::Collection(id) => {
            let tracks = app.saved.get(id).map(|c| c.tracks.clone()).unwrap_or_default();
            saved::play_all(app, &tracks, shuffle, key);
        }
        SetKey::Platform(p) => saved::play_all(app, &app.saved.all_songs(p), shuffle, key),
    }
}

pub fn show(ui: &mut Ui, app: &mut App) {
    // The find boxes are on the sets' own pages; what was typed there doesn't narrow this list.
    app.playlists_page.search.clear();
    app.saved_page.search.clear();
    app.local_page.search.clear();

    theme::tab_header(ui, "Your music", |ui| {
        if theme::ghost_button(ui, &format!("{}  New playlist", icons::PLUS), true).clicked() {
            playlists::new_playlist(app);
        }
        if !app.now.is_empty() && theme::ghost_button(ui, &format!("{}  Now playing", icons::SPEAKER_HIGH), true).clicked() {
            app.page = Page::NowPlaying;
        }
    });
    ui.horizontal(|ui| {
        search_box(ui, &mut app.music.query, "Songs, playlists, artists");
        if !app.music.query.is_empty() && theme::icon_button(ui, icons::X, "Clear search").clicked() {
            app.music.query.clear();
        }
    });
    ui.add_space(8.0);
    if !app.music.query.trim().is_empty() {
        let query = app.music.query.clone();
        search::results(ui, app, &query);
        return;
    }
    theme::chips(
        ui,
        &mut app.music.filter,
        &[
            (Filter::All, "All"),
            (Filter::Playlists, "Playlists"),
            (Filter::Saved, "Saved"),
            (Filter::Pc, "On this PC"),
        ],
    );
    ui.add_space(8.0);
    saved::saving_status(ui, app);

    let mut sets = sets(app);
    let filter = app.music.filter;
    sets.retain(|s| filter == Filter::All || s.filter == filter);

    let was_open = app.music.open;
    for set in &sets {
        let open = was_open == Some(set.key);
        let current = app.playing_from == Some(set.key) && app.player_state.is_active();
        let row = set_row(ui, set, open, current, current && app.player_state.is_playing());
        match app.music.scroll {
            Some(Scroll::Keep(k)) if k == set.key => {
                ui.scroll_to_rect(row.rect, None);
                app.music.scroll = None;
            }
            Some(Scroll::Show(k)) if k == set.key => {
                ui.scroll_to_rect(row.rect, Some(Align::TOP));
                app.music.scroll = None;
            }
            _ => {}
        }
        if row.play {
            if current {
                app.player.send(Command::Toggle);
            } else {
                play(app, set.key, false);
            }
        } else if row.clicked {
            app.music.open = (!open).then_some(set.key);
            // Songs open above this row are about to go, which would move it.
            app.music.scroll = Some(Scroll::Keep(set.key));
        }
        if open {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if theme::ghost_button(ui, &format!("{}  Shuffle", icons::SHUFFLE), set.playable).clicked() {
                    play(app, set.key, true);
                }
                if theme::ghost_button(ui, &format!("{}  Manage", icons::SLIDERS_HORIZONTAL), true).clicked() {
                    app.page = Page::Set(set.key);
                }
            });
            ui.add_space(6.0);
            match set.key {
                SetKey::Playlist(id) => playlists::rows(ui, app, id),
                SetKey::Local => local::rows(ui, app),
                SetKey::Collection(_) | SetKey::Platform(_) => saved::rows(ui, app, set.key),
            }
            ui.add_space(12.0);
        }
        ui.add_space(4.0);
    }

    if !sets.iter().any(|s| s.playable || s.busy) {
        ui.add_space(24.0);
        ui.vertical_centered(|ui| {
            ui.label(RichText::new(icons::MUSIC_NOTES).size(64.0).color(theme::SUBTLE));
            ui.add_space(8.0);
            ui.label(theme::heading("Nothing to play here yet"));
            ui.label(theme::muted("Save or download something from a link, or make a playlist."));
            ui.add_space(12.0);
            if theme::small_pill_button(ui, "Add music", true).clicked() {
                app.page = Page::Add;
            }
        });
    }
}

struct Row {
    rect: Rect,
    clicked: bool,
    play: bool,
}

fn set_row(ui: &mut Ui, set: &Set, open: bool, current: bool, playing: bool) -> Row {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 64.0), Sense::click());
    let mut row = Row {
        rect,
        clicked: resp.clicked(),
        play: false,
    };
    if !ui.is_rect_visible(rect) {
        return row;
    }
    if open || ui.rect_contains_pointer(rect) {
        let fill = if open { theme::ELEVATED } else { theme::CARD };
        ui.painter().rect_filled(rect, CornerRadius::same(6), fill);
    }
    resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let mut inner = ui.new_child(
        UiBuilder::new()
            .max_rect(rect.shrink2(vec2(10.0, 0.0)))
            .layout(Layout::left_to_right(Align::Center)),
    );
    if set.thumb.is_some() {
        theme::cover(&mut inner, 48.0, set.thumb.as_deref(), set.icon);
    } else {
        theme::art_tile(&mut inner, 48.0, set.icon, set.tint);
    }
    inner.add_space(8.0);
    inner.with_layout(Layout::right_to_left(Align::Center), |ui| {
        let tip = if playing { "Pause" } else { "Play" };
        row.play = theme::play_button(ui, playing, set.playable)
            .on_hover_text(format!("{tip} {}", set.name))
            .clicked();
        ui.add_space(6.0);
        let caret = if open { icons::CARET_UP } else { icons::CARET_DOWN };
        ui.add(Label::new(RichText::new(caret).size(16.0).color(theme::MUTED)).selectable(false));
        ui.add_space(6.0);
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            ui.vertical(|ui| {
                // Lines as tall as their text, so the two sit together beside the cover.
                ui.spacing_mut().interact_size.y = 16.0;
                ui.spacing_mut().item_spacing.y = 3.0;
                ui.add_space(10.0);
                let color = if current { theme::accent().hover } else { theme::TEXT };
                let name = RichText::new(&set.name).family(theme::bold()).size(16.0).color(color);
                ui.add(Label::new(name).truncate().selectable(false));
                ui.horizontal(|ui| {
                    ui.add(Label::new(theme::muted(&set.meta)).truncate().selectable(false));
                    if set.busy {
                        ui.add(Spinner::new().size(12.0).color(theme::accent().base));
                    } else if set.keep_offline {
                        ui.add(Label::new(RichText::new(icons::DOWNLOAD_SIMPLE).size(13.0).color(theme::accent().base)).selectable(false))
                            .on_hover_text("Kept offline");
                    }
                });
            });
        });
    });
    row
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_set_opened_from_elsewhere_is_never_filtered_out() {
        let mut page = MusicPage {
            filter: Filter::Playlists,
            query: "rain".into(),
            ..Default::default()
        };
        page.show_set(SetKey::Local);
        assert!(page.open == Some(SetKey::Local) && page.filter == Filter::All && page.query.is_empty());

        page.filter = Filter::Pc;
        page.reset();
        assert!(page.open.is_none() && page.filter == Filter::Pc);
    }
}

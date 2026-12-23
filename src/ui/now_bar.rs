//! Bottom bar: the player while a track is loaded, otherwise the current job. Styled like
//! Spotify's player bar.

use std::time::Duration;

use eframe::egui::{self, Align, Frame, Layout, Margin, Rect, RichText, Ui, UiBuilder, vec2};
use egui_phosphor::regular as icons;
use redline_core::library::Repeat;
use redline_core::player::{Command, Status};

use crate::app::{App, Page};
use crate::format::fmt_duration;
use crate::jobs::JobStatus;
use crate::theme;
use super::player_panels::{Panel, speed_label};
use super::replace;

/// How long the notice about a song that failed to play stays up.
const FAILURE_SHOWN: Duration = Duration::from_secs(15);

/// Just above the player bar for a while after a link fails to play (the player has usually
/// moved on by then): "Couldn't play “Song”", why, and Find replacement for its playlist or
/// Saved copy.
pub fn failure_notice(ctx: &egui::Context, app: &mut App) {
    let Some((failed, at)) = &app.failed_play else { return };
    if at.elapsed() > FAILURE_SHOWN {
        app.failed_play = None;
        return;
    }
    let target = replace::target_for(app, &failed.track, failed.playlist);
    let title = format!("Couldn't play “{}”", failed.track.title);
    let reason = failed.error.lines().next().unwrap_or_default().to_owned();
    let skipped = failed.skip && app.now.current().is_some_and(|t| t.source != failed.track.source);
    let can_search = app.tools.ytdlp.is_some();
    let (mut find, mut dismiss) = (false, false);
    egui::Area::new(egui::Id::new("failed-play"))
        .order(egui::Order::Foreground)
        .anchor(egui::Align2::LEFT_BOTTOM, vec2(12.0, -96.0))
        .show(ctx, |ui| {
            Frame::new()
                .fill(theme::ELEVATED)
                .corner_radius(8)
                .inner_margin(Margin::symmetric(14, 10))
                .shadow(ui.visuals().popup_shadow)
                .show(ui, |ui| {
                    ui.set_max_width(440.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(icons::WARNING_CIRCLE).color(theme::accent().base));
                        ui.add(egui::Label::new(theme::strong(title.as_str())).truncate());
                    });
                    ui.add(egui::Label::new(RichText::new(reason.as_str()).small().color(theme::MUTED)).wrap());
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        if target.is_some()
                            && theme::small_pill_button(ui, &format!("{}  Find replacement", icons::SWAP), can_search)
                                .clicked()
                        {
                            find = true;
                        }
                        if theme::ghost_button(ui, "Dismiss", true).clicked() {
                            dismiss = true;
                        }
                        if skipped {
                            ui.label(RichText::new("Skipped to the next song").small().color(theme::MUTED));
                        }
                    });
                });
        });
    if find {
        if let (Some(target), Some((failed, _))) = (target, app.failed_play.take()) {
            replace::find(app, target, failed.track);
        }
    } else if dismiss {
        app.failed_play = None;
    } else {
        ctx.request_repaint_after(Duration::from_millis(500));
    }
}

pub fn show(ui: &mut Ui, app: &mut App) {
    if app.player_state.is_active() {
        player_bar(ui, app);
    } else {
        job_bar(ui, app);
    }
}

/// Left, centre and right thirds of the bar, centre slightly wider.
fn columns(full: Rect) -> (Rect, Rect, Rect) {
    let third = full.width() / 3.0;
    let left = Rect::from_min_size(full.min, vec2(third * 1.1, full.height()));
    let center = Rect::from_min_size(egui::pos2(full.min.x + third * 1.1, full.min.y), vec2(third * 1.1, full.height()));
    let right = Rect::from_min_max(egui::pos2(center.max.x, full.min.y), full.max);
    (left, center, right)
}

fn player_bar(ui: &mut Ui, app: &mut App) {
    let st = app.player_state.clone();
    let (left, center, right) = columns(ui.max_rect());

    // Left: art + title + artist (or what's going on)
    let mut l = ui.new_child(UiBuilder::new().max_rect(left).layout(Layout::left_to_right(Align::Center)));
    let track = st.track.clone().unwrap_or_default();
    theme::cover(&mut l, 56.0, track.thumbnail.as_deref(), icons::MUSIC_NOTES);
    l.add_space(8.0);
    // The queue's track, for the bookmark: links only.
    let link = app.now.current().filter(|t| t.is_link()).cloned();
    let text_w = (l.available_width() - if link.is_some() { 44.0 } else { 0.0 }).max(40.0);
    l.allocate_ui_with_layout(vec2(text_w, left.height()), Layout::top_down(Align::Min), |ui| {
        ui.add_space(12.0);
        ui.add(egui::Label::new(theme::strong(&track.title)).truncate())
            .on_hover_text(&track.title);
        let (line, color) = match &st.status {
            Status::Loading => ("Loading…".to_owned(), theme::MUTED),
            Status::Error(e) => (e.lines().next().unwrap_or("").to_owned(), theme::accent().hover),
            _ if st.buffering => ("Buffering…".to_owned(), theme::MUTED),
            _ => (track.artist.clone().unwrap_or_default(), theme::MUTED),
        };
        let resp = ui.add(egui::Label::new(RichText::new(line).small().color(color)).truncate());
        if let Status::Error(e) = &st.status {
            resp.on_hover_text(e);
        }
    });
    if let Some(t) = link {
        l.add_space(4.0);
        let saved = app.saved.contains(&t.key());
        let tip = if saved { "Saved" } else { "Save" };
        if theme::toggle_icon(&mut l, icons::BOOKMARK_SIMPLE, saved, tip).clicked() {
            super::saved::toggle_saved(app, &t);
        }
    }

    // Centre: transport + seek bar
    let mut c = ui.new_child(
        UiBuilder::new()
            .max_rect(center.shrink2(vec2(8.0, 4.0)))
            .layout(Layout::top_down(Align::Center)),
    );
    c.spacing_mut().item_spacing.y = 2.0;
    let playing = st.is_playing();
    c.horizontal(|ui| {
        let buttons_w = 32.0 * 4.0 + 36.0 + 16.0 * 4.0;
        ui.add_space(((ui.available_width() - buttons_w) / 2.0).max(0.0));
        ui.spacing_mut().item_spacing.x = 16.0;
        let shuffle = app.now.shuffle;
        if theme::toggle_icon(ui, icons::SHUFFLE, shuffle, if shuffle { "Shuffle off" } else { "Shuffle" }).clicked() {
            app.now.set_shuffle(!shuffle);
        }
        let back = if st.ab_loop.is_active() {
            "Back to A"
        } else if app.now.has_prev() {
            "Previous (Ctrl+Left)"
        } else {
            "Back to start (Ctrl+Left)"
        };
        if theme::icon_button(ui, icons::SKIP_BACK, back).clicked() {
            app.prev_track();
        }
        let can_play = !matches!(st.status, Status::Idle);
        if theme::play_button(ui, playing, can_play)
            .on_hover_text(if playing { "Pause (Space)" } else { "Play (Space)" })
            .clicked()
        {
            app.player.send(Command::Toggle);
        }
        let has_next = app.now.has_next();
        if ui
            .add_enabled_ui(has_next, |ui| theme::icon_button(ui, icons::SKIP_FORWARD, "Next (Ctrl+Right)"))
            .inner
            .clicked()
        {
            app.next_track();
        }
        let (icon, tip) = match app.now.repeat {
            Repeat::Off => (icons::REPEAT, "Repeat"),
            Repeat::All => (icons::REPEAT, "Repeat one"),
            Repeat::One => (icons::REPEAT_ONCE, "Repeat off"),
        };
        if theme::toggle_icon(ui, icon, app.now.repeat != Repeat::Off, tip).clicked() {
            app.now.repeat = app.now.repeat.cycle();
        }
    });
    c.horizontal(|ui| {
        let time_w = 44.0;
        let time = |ui: &mut Ui, t: Option<f64>, align: Align| {
            let text = t.map_or("-:--".to_owned(), fmt_duration);
            ui.allocate_ui_with_layout(vec2(time_w, 16.0), Layout::left_to_right(Align::Center).with_main_align(align), |ui| {
                ui.label(RichText::new(text).small().color(theme::MUTED));
            });
        };
        time(ui, Some(st.position), Align::Max);
        let w = (ui.available_width() - time_w - 8.0).max(40.0);
        let total = st.duration.filter(|d| *d > 0.0);
        let frac = total.map(|d| (st.position / d) as f32);
        let mark = |t: Option<f64>| t.zip(total).map(|(t, d)| (t / d) as f32);
        let markers = (mark(st.ab_loop.a), mark(st.ab_loop.b));
        if let Some(f) = theme::seek_bar(ui, w, frac, markers)
            && let Some(d) = st.duration
        {
            let to = f as f64 * d;
            app.player.send(Command::Seek(to));
            // Show the new spot straight away instead of jumping back for a frame.
            app.player_state.position = to;
        }
        time(ui, st.duration, Align::Min);
    });

    // Right: jobs indicator, speed, EQ, volume
    let mut r = ui.new_child(UiBuilder::new().max_rect(right).layout(Layout::right_to_left(Align::Center)));
    let volume = &mut app.settings.player.volume;
    theme::line_slider(&mut r, 96.0, volume);
    let speaker = match *volume {
        v if v <= 0.0 => icons::SPEAKER_X,
        v if v < 0.5 => icons::SPEAKER_LOW,
        _ => icons::SPEAKER_HIGH,
    };
    if theme::icon_button(&mut r, speaker, if *volume > 0.0 { "Mute (M)" } else { "Unmute (M)" }).clicked() {
        app.toggle_mute();
    }
    r.add_space(4.0);
    let eq = &app.settings.player.eq;
    let eq_on = eq.enabled && (eq.preamp_db != 0.0 || eq.bands_db.iter().any(|b| *b != 0.0));
    if panel_button(&mut r, icons::SLIDERS_HORIZONTAL, eq_on, app.player_panel == Some(Panel::Eq), "Equalizer").clicked() {
        app.toggle_panel(Panel::Eq);
    }
    let speed = app.settings.player.speed;
    let resp = panel_button(
        &mut r,
        &speed_label(speed),
        speed != 1.0,
        app.player_panel == Some(Panel::Speed),
        "Speed · double-click for 1×",
    );
    if resp.double_clicked() {
        app.settings.player.speed = 1.0;
    } else if resp.clicked() {
        app.toggle_panel(Panel::Speed);
    }
    r.add_space(4.0);
    loop_buttons(&mut r, app);
    r.add_space(12.0);
    jobs_indicator(&mut r, app);
}

/// A-B loop: A and B mark the current spot, the cross clears them. Laid out right to left.
fn loop_buttons(ui: &mut Ui, app: &mut App) {
    let st = &app.player_state;
    let (ab, pos) = (st.ab_loop, st.position);
    let can = st.duration.is_some() && !matches!(st.status, Status::Idle | Status::Loading | Status::Error(_));
    let at = |t: Option<f64>| t.map_or(String::new(), |t| format!(" ({})", fmt_duration(t)));
    let spacing = std::mem::replace(&mut ui.spacing_mut().item_spacing.x, 2.0);
    if ab.is_set() && panel_button(ui, icons::X, false, false, "Clear the loop").clicked() {
        app.player.send(Command::ClearLoop);
    }
    let b_ok = pos >= ab.a.unwrap_or(0.0) + redline_core::player::ab_loop::MIN_LOOP;
    let b_tip = format!("Loop back at this point{}", at(ab.b));
    if ui
        .add_enabled_ui(can && b_ok, |ui| panel_button(ui, "B", ab.b.is_some(), false, &b_tip))
        .inner
        .clicked()
    {
        app.player.send(Command::SetLoopB(pos));
    }
    let a_tip = format!("Loop from this point{}", at(ab.a));
    if ui
        .add_enabled_ui(can, |ui| panel_button(ui, "A", ab.a.is_some(), false, &a_tip))
        .inner
        .clicked()
    {
        app.player.send(Command::SetLoopA(pos));
    }
    ui.spacing_mut().item_spacing.x = spacing;
}

/// Small text or icon button in the bar, red while its setting is in effect.
fn panel_button(ui: &mut Ui, text: &str, active: bool, open: bool, tip: &str) -> egui::Response {
    let color = if active { theme::accent().hover } else if open { theme::TEXT } else { theme::MUTED };
    ui.add(egui::Button::new(RichText::new(text).size(15.0).color(color)).frame(open))
        .on_hover_text(tip)
}

/// Compact "jobs running" chip so downloads stay visible while music plays.
fn jobs_indicator(ui: &mut Ui, app: &mut App) {
    let active = app.jobs.active_count();
    if active == 0 {
        return;
    }
    let progress = app.jobs.current().and_then(|j| match &j.status {
        JobStatus::Running { progress, .. } => *progress,
        _ => None,
    });
    let label = match (active, progress) {
        (1, Some(p)) => format!("{}  1 job · {:.0}%", icons::QUEUE, p * 100.0),
        (1, None) => format!("{}  1 job", icons::QUEUE),
        (n, _) => format!("{}  {n} jobs", icons::QUEUE),
    };
    let resp = ui
        .add(egui::Button::new(RichText::new(label).small().color(theme::MUTED)).frame(false))
        .on_hover_text(app.jobs.current().map_or(String::new(), |j| j.title.clone()));
    if resp.clicked() {
        app.page = Page::Activity;
    }
}

fn job_bar(ui: &mut Ui, app: &mut App) {
    let full = ui.max_rect();
    let Some(job) = app.jobs.current() else {
        ui.centered_and_justified(|ui| {
            ui.label(theme::muted(format!(
                "{}  Nothing queued. Paste a link or drop a file to get started.",
                icons::VINYL_RECORD
            )));
        });
        return;
    };

    let (left, center, right) = columns(full);

    // Left: tile + title
    let mut l = ui.new_child(
        UiBuilder::new()
            .max_rect(left)
            .layout(Layout::left_to_right(Align::Center)),
    );
    let running = matches!(job.status, JobStatus::Running { .. } | JobStatus::Processing(_));
    theme::art_tile(
        &mut l,
        52.0,
        if job.is_download() {
            icons::DOWNLOAD_SIMPLE
        } else {
            icons::ARROWS_LEFT_RIGHT
        },
        if running { theme::accent().base } else { theme::MUTED },
    );
    l.add_space(8.0);
    l.vertical(|ui| {
        ui.add_space(14.0);
        ui.add(egui::Label::new(theme::strong(&job.title)).truncate());
        ui.add(egui::Label::new(RichText::new(&job.subtitle).small().color(theme::MUTED)).truncate());
    });

    // Center: status + progress
    let mut c = ui.new_child(
        UiBuilder::new()
            .max_rect(center.shrink2(vec2(12.0, 14.0)))
            .layout(Layout::top_down(Align::Center)),
    );
    let (text, progress) = match &job.status {
        JobStatus::Queued => (
            job.not_before
                .map_or("Waiting to start…".to_owned(), crate::format::starts_at),
            Some(0.0),
        ),
        JobStatus::Running { progress, detail } => (detail.clone(), *progress),
        JobStatus::Processing(msg) => (msg.clone(), None),
        JobStatus::Done(_) => ("Finished".to_owned(), Some(1.0)),
        JobStatus::Skipped(why) => (why.clone(), Some(1.0)),
        JobStatus::Failed(e) => (
            format!("Failed: {}", e.lines().next().unwrap_or("")),
            Some(0.0),
        ),
        JobStatus::Cancelled => ("Cancelled".to_owned(), Some(0.0)),
    };
    c.add(egui::Label::new(RichText::new(text).small().color(theme::MUTED)).truncate());
    let w = c.available_width();
    theme::progress_line(&mut c, w, progress);

    // Right: queue summary + jump to queue
    let mut r = ui.new_child(
        UiBuilder::new()
            .max_rect(right)
            .layout(Layout::right_to_left(Align::Center)),
    );
    if theme::icon_button(&mut r, icons::QUEUE, "Open Activity").clicked() {
        app.page = Page::Activity;
    }
    let active = app.jobs.active_count();
    let summary = match active {
        0 => "Nothing running".to_owned(),
        1 => "1 job running".to_owned(),
        n => format!("{n} jobs running"),
    };
    r.label(RichText::new(summary).small().color(theme::MUTED));
}

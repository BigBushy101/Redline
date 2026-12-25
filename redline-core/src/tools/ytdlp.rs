//! Driving yt-dlp: metadata lookup, argument building and progress parsing.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

use super::{ToolPaths, command, run_streaming};
use crate::jobs::{AlreadyDownloaded, CancelHandle, Reporter};

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Video,
    Audio,
}

pub const VIDEO_QUALITIES: &[(u32, &str)] = &[
    (0, "Best available"),
    (2160, "2160p (4K)"),
    (1440, "1440p"),
    (1080, "1080p"),
    (720, "720p"),
    (480, "480p"),
    (360, "360p"),
];
pub const CONTAINERS: &[&str] = &["mp4", "mkv", "webm"];
pub const AUDIO_FORMATS: &[&str] = &["mp3", "m4a", "opus", "flac", "wav"];
/// `0` is yt-dlp's "best VBR".
pub const AUDIO_BITRATES: &[(&str, &str)] = &[
    ("0", "Best (VBR)"),
    ("320K", "320 kbps"),
    ("256K", "256 kbps"),
    ("192K", "192 kbps"),
    ("128K", "128 kbps"),
];

/// English and its regional variants, plus YouTube's original-language auto captions.
/// (`en.*` would also match dozens of machine translations like `en-de`.)
pub const DEFAULT_SUB_LANGS: &str = "en,en-US,en-GB,en-orig";

pub fn is_lossless(audio_format: &str) -> bool {
    matches!(audio_format, "flac" | "wav")
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(default)]
pub struct DownloadOptions {
    pub mode: Mode,
    pub max_height: u32,
    pub container: String,
    pub audio_format: String,
    pub audio_bitrate: String,
    pub embed_thumbnail: bool,
    pub embed_metadata: bool,
    pub embed_subs: bool,
    pub playlist: bool,
    /// Cut sponsor/self-promo segments using SponsorBlock (YouTube only).
    pub remove_sponsors: bool,
    /// yt-dlp `--sub-langs` list, comma separated (used when `embed_subs` is on).
    pub sub_langs: String,
    /// Fall back to auto-generated captions.
    pub auto_subs: bool,
    pub subs_mode: SubsMode,
    /// Also save each chapter as its own file.
    pub split_chapters: bool,
    /// Crop embedded cover art to a square, like album art.
    pub square_cover: bool,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum SubsMode {
    /// Inside the video file.
    #[default]
    Embed,
    /// Separate .srt files next to the download.
    Srt,
}

/// Tags written into a downloaded audio file, replacing what the site provided.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug, Default)]
#[serde(default)]
pub struct Tags {
    pub title: String,
    pub artist: String,
    pub album: String,
}

impl Default for DownloadOptions {
    fn default() -> Self {
        Self {
            mode: Mode::Video,
            max_height: 1080,
            container: "mp4".into(),
            audio_format: "mp3".into(),
            audio_bitrate: "0".into(),
            embed_thumbnail: true,
            embed_metadata: true,
            embed_subs: false,
            playlist: false,
            remove_sponsors: false,
            sub_langs: DEFAULT_SUB_LANGS.into(),
            auto_subs: false,
            subs_mode: SubsMode::Embed,
            split_chapters: false,
            square_cover: false,
        }
    }
}

impl DownloadOptions {
    pub fn summary(&self) -> String {
        match self.mode {
            Mode::Video => {
                let q = if self.max_height == 0 {
                    "Best".to_owned()
                } else {
                    format!("{}p", self.max_height)
                };
                format!("Video · {} · {q}", self.container.to_uppercase())
            }
            Mode::Audio => {
                let fmt = self.audio_format.to_uppercase();
                if is_lossless(&self.audio_format) {
                    format!("Audio · {fmt}")
                } else {
                    let br = AUDIO_BITRATES
                        .iter()
                        .find(|(v, _)| *v == self.audio_bitrate)
                        .map_or(self.audio_bitrate.as_str(), |(_, l)| l);
                    format!("Audio · {fmt} · {br}")
                }
            }
        }
    }
}

/// Browsers yt-dlp can read cookies from, with display names.
pub const COOKIE_BROWSERS: &[(&str, &str)] = &[
    ("firefox", "Firefox"),
    ("chrome", "Chrome"),
    ("edge", "Edge"),
    ("brave", "Brave"),
    ("opera", "Opera"),
    ("vivaldi", "Vivaldi"),
    ("chromium", "Chromium"),
];

/// Sign-in and connection settings applied to every yt-dlp call.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug, Default)]
#[serde(default)]
pub struct NetworkOptions {
    /// `--cookies-from-browser` value, e.g. `firefox`.
    pub cookies_browser: Option<String>,
    /// Netscape-format cookies.txt; used when no browser is picked.
    pub cookies_file: Option<PathBuf>,
    /// e.g. `socks5://127.0.0.1:1080`; empty for none.
    pub proxy: String,
    /// e.g. `2M` or `500K`; empty for unlimited.
    pub rate_limit: String,
    /// 0 keeps yt-dlp's default.
    pub retries: u32,
}

impl NetworkOptions {
    pub fn args(&self) -> Vec<String> {
        let mut a = Vec::new();
        if let Some(b) = self.cookies_browser.as_deref().filter(|b| !b.is_empty()) {
            a.extend(["--cookies-from-browser".into(), b.to_owned()]);
        } else if let Some(f) = &self.cookies_file {
            a.extend(["--cookies".into(), f.display().to_string()]);
        }
        if !self.proxy.trim().is_empty() {
            a.extend(["--proxy".into(), self.proxy.trim().to_owned()]);
        }
        if !self.rate_limit.trim().is_empty() {
            a.extend(["-r".into(), self.rate_limit.trim().to_owned()]);
        }
        if self.retries > 0 {
            a.extend(["--retries".into(), self.retries.to_string()]);
        }
        a
    }

    /// Whether these settings sign in, with browser cookies or a cookies.txt.
    pub fn signs_in(&self) -> bool {
        self.cookies_browser.as_deref().is_some_and(|b| !b.is_empty()) || self.cookies_file.is_some()
    }

    /// The same settings without the sign-in.
    pub fn signed_out(&self) -> Self {
        Self { cookies_browser: None, cookies_file: None, ..self.clone() }
    }
}

/// How long look-ups sign in straight away after YouTube's bot check. The check is about the
/// network, not the link, so asking signed out again soon would only meet it again.
const BOT_CHECK_SIGN_IN: Duration = Duration::from_secs(30 * 60);

/// Until when look-ups sign in straight away, set by a bot check.
static SIGN_IN_FIRST: Mutex<Option<Instant>> = Mutex::new(None);

/// yt-dlp's wording for links only a signed-in account can open.
const NEEDS_SIGN_IN: &[&str] = &[
    "sign in to confirm your age",
    "age-restricted",
    "private video",
    "members-only",
    "login required",
    "requires authentication",
];

/// What YouTube says about a private playlist to anyone but its owner, and about one that
/// really is gone.
const NO_PLAYLIST: &str = "playlist does not exist";

/// What a signed-out look-up's error says signing in would do.
#[derive(Clone, Copy, PartialEq, Debug)]
enum SignInHelps {
    No,
    /// The link needs an account.
    ThisLink,
    /// YouTube's bot check, which holds for every link on this network for a while.
    ForAWhile,
}

fn sign_in_helps(err: &str) -> SignInHelps {
    let lower = err.to_lowercase();
    if lower.contains("not a bot") {
        SignInHelps::ForAWhile
    } else if NEEDS_SIGN_IN.iter().any(|w| lower.contains(w)) || lower.contains(NO_PLAYLIST) {
        SignInHelps::ThisLink
    } else {
        SignInHelps::No
    }
}

/// Whether look-ups with a sign-in set should use it right away.
fn signing_in_first(until: &Mutex<Option<Instant>>, now: Instant) -> bool {
    until.lock().unwrap().is_some_and(|t| now < t)
}

/// Runs a look-up signed out first when a sign-in is set, and again signed in only when the
/// error says that would help. YouTube's fast clients ([`YOUTUBE_CLIENTS`]) don't take
/// cookies, so with them yt-dlp falls back to clients that need a JS challenge per song and
/// hand out little more than a 360p video: about 20 s a song on a phone instead of 4.
fn signed_out_first<T>(net: &NetworkOptions, look_up: impl Fn(&NetworkOptions) -> Result<T>) -> Result<T> {
    signed_out_first_at(&SIGN_IN_FIRST, Instant::now(), net, look_up)
}

fn signed_out_first_at<T>(
    until: &Mutex<Option<Instant>>,
    now: Instant,
    net: &NetworkOptions,
    look_up: impl Fn(&NetworkOptions) -> Result<T>,
) -> Result<T> {
    if !net.signs_in() || signing_in_first(until, now) {
        return look_up(net);
    }
    let err = match look_up(&net.signed_out()) {
        Err(e) => e,
        ok => return ok,
    };
    match sign_in_helps(&err.to_string()) {
        SignInHelps::No => Err(err),
        SignInHelps::ThisLink => look_up(net),
        SignInHelps::ForAWhile => {
            *until.lock().unwrap() = Some(now + BOT_CHECK_SIGN_IN);
            look_up(net)
        }
    }
}

/// The settings the next look-up starts with (see [`signed_out_first`]).
fn first_look_up(net: &NetworkOptions) -> NetworkOptions {
    if signing_in_first(&SIGN_IN_FIRST, Instant::now()) { net.clone() } else { net.signed_out() }
}

/// Only download part of the media. Times are in seconds; `end: None` runs to the end.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub struct Trim {
    pub start: f64,
    pub end: Option<f64>,
    /// Re-encode around the cut points so they land exactly, instead of on the nearest keyframe.
    pub precise: bool,
}

impl Trim {
    /// `*START-END` for `--download-sections`.
    fn section(&self) -> String {
        let end = self.end.map_or("inf".to_owned(), |e| format!("{e}"));
        format!("*{}-{end}", self.start)
    }

    /// Filename-safe label like `0m05s-1m20s`, so different clips don't overwrite each other.
    pub fn label(&self) -> String {
        let t = |s: f64| {
            let s = s.max(0.0).round() as u64;
            match s / 3600 {
                0 => format!("{}m{:02}s", s / 60, s % 60),
                h => format!("{h}h{:02}m{:02}s", (s / 60) % 60, s % 60),
            }
        };
        let end = self.end.map_or("end".to_owned(), t);
        format!("{}-{end}", t(self.start))
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DownloadRequest {
    pub url: String,
    pub options: DownloadOptions,
    pub out_dir: PathBuf,
    pub trim: Option<Trim>,
    /// yt-dlp `--download-archive` file; links recorded there are skipped.
    pub archive: Option<PathBuf>,
    pub network: NetworkOptions,
    /// Exact yt-dlp format selector (e.g. `137+140`) picked from the lookup; overrides quality.
    pub format: Option<String>,
    pub tags: Option<Tags>,
}

#[derive(Clone, Debug, Default)]
pub struct MediaInfo {
    pub title: String,
    pub uploader: Option<String>,
    pub duration: Option<f64>,
    pub thumbnail: Option<String>,
    pub is_playlist: bool,
    pub entries: usize,
    /// A playlist's entries, as far as the flat listing tells.
    pub items: Vec<PlaylistItem>,
    pub extractor: Option<String>,
    pub formats: Vec<FormatInfo>,
    /// Languages with uploaded subtitles.
    pub subtitle_langs: Vec<String>,
    /// Whether auto-generated captions exist.
    pub has_auto_captions: bool,
    pub chapters: usize,
    pub track: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
}

/// An entry of a playlist lookup.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlaylistItem {
    pub url: String,
    pub title: String,
    pub uploader: Option<String>,
    pub duration: Option<f64>,
    pub thumbnail: Option<String>,
    /// What the listing says about whether it still plays (deleted and private entries).
    pub availability: Option<crate::linkcheck::LinkStatus>,
}

impl PlaylistItem {
    /// Reads a `--flat-playlist` entry. `None` if it has no usable link.
    fn from_flat(e: &serde_json::Value) -> Option<Self> {
        let s = |k: &str| e[k].as_str().map(str::to_owned).filter(|v| !v.is_empty());
        let url = s("webpage_url")
            .or_else(|| s("url"))
            .filter(|u| u.starts_with("http"))
            .or_else(|| {
                // YouTube's flat entries sometimes carry only the video id.
                (s("ie_key").as_deref() == Some("Youtube"))
                    .then(|| s("id").map(|id| format!("https://www.youtube.com/watch?v={id}")))
                    .flatten()
            })?;
        Some(Self {
            availability: crate::linkcheck::status_from_flat(e["title"].as_str(), e["availability"].as_str()),
            title: s("title")
                .or_else(|| title_from_link(&url))
                .unwrap_or_else(|| url.clone()),
            // SoundCloud's set entries name the artist only as the album's.
            uploader: s("uploader").or_else(|| s("channel")).or_else(|| s("album_artist")),
            duration: e["duration"].as_f64(),
            thumbnail: e["thumbnails"]
                .as_array()
                .and_then(|t| t.last())
                .and_then(|t| t["url"].as_str())
                .map(str::to_owned),
            url,
        })
    }
}

/// A readable stand-in title for a SoundCloud link whose listing gave none, made from its
/// slug: `…/forss/city-ports` → "City Ports". Resolving real titles would take a lookup per
/// track (about a second each), too slow for big sets and likes.
pub fn title_from_link(url: &str) -> Option<String> {
    let path = url.split(['?', '#']).next()?.split("://").nth(1)?;
    let mut segments = path.trim_end_matches('/').split('/');
    // Not `api-v2.soundcloud.com/tracks/ID`, the stubs that follow a set's first few tracks.
    if !matches!(segments.next()?, "soundcloud.com" | "www.soundcloud.com" | "m.soundcloud.com") {
        return None;
    }
    // Only `artist/track` links: sets, likes and short links don't name a track.
    let (Some(_artist), Some(slug), None) = (segments.next(), segments.next(), segments.next()) else {
        return None;
    };
    let words: Vec<String> = slug
        .split(['-', '_'])
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut c = w.chars();
            c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
        })
        .collect();
    (!words.is_empty()).then(|| words.join(" "))
}

/// Most untitled items one lookup names. SoundCloud resolves about a track a second per
/// process, so this is roughly half a minute; the rest keep their links until a later sync.
pub const TITLE_LOOKUP_LIMIT: usize = 100;

/// [`fetch_info`], then looks up the titles of items the listing left untitled (SoundCloud
/// sets past their first few tracks), skipping links `known` already has names for.
///
/// A YouTube playlist or video, Bandcamp album or track, or SoundCloud set or track is first
/// asked of the site directly ([`super::youtube`], [`super::bandcamp`], [`super::soundcloud`]),
/// as playing is: saving only needs titles, artists, lengths and covers, not formats.
pub fn fetch_titled(
    tools: &ToolPaths,
    net: &NetworkOptions,
    url: &str,
    known: &(dyn Fn(&str) -> bool + Sync),
) -> Result<MediaInfo> {
    if let Some(info) = super::youtube::playlist(net, url)
        .or_else(|| super::bandcamp::album(net, url))
        .or_else(|| super::soundcloud::set(net, url))
    {
        crate::linkcheck::shared().record_listing(&info.items);
        return Ok(info);
    }
    // A link with `list=` may mean its playlist, which yt-dlp lists.
    let youtube = if url.contains("list=") { None } else { super::youtube::resolve(net, url) };
    let single = youtube
        .map(|s| (s, "youtube"))
        .or_else(|| super::bandcamp::resolve(net, url).map(|s| (s, "Bandcamp")))
        .or_else(|| super::soundcloud::resolve(net, url).map(|s| (s, "Soundcloud")));
    if let Some((s, extractor)) = single {
        return Ok(MediaInfo {
            title: s.title,
            uploader: s.artist,
            duration: s.duration,
            thumbnail: s.thumbnail,
            extractor: Some(extractor.into()),
            ..Default::default()
        });
    }
    let mut info = fetch_info(tools, net, url)?;
    fill_titles(tools, net, &mut info.items, known, TITLE_LOOKUP_LIMIT);
    Ok(info)
}

/// Names up to `limit` items whose title is still their link, in a few parallel yt-dlp
/// runs. Tracks that fail to resolve keep their link.
pub fn fill_titles(
    tools: &ToolPaths,
    net: &NetworkOptions,
    items: &mut [PlaylistItem],
    known: &(dyn Fn(&str) -> bool + Sync),
    limit: usize,
) {
    let urls: Vec<String> = items
        .iter()
        .filter(|i| i.title == i.url && !known(&i.url))
        .map(|i| i.url.clone())
        .take(limit)
        .collect();
    if urls.is_empty() {
        return;
    }
    let found: HashMap<String, Resolved> = std::thread::scope(|s| {
        let runs: Vec<_> = urls
            .chunks(urls.len().div_ceil(4))
            .map(|chunk| {
                s.spawn(move || {
                    let mut cmd = base_command(tools, net).ok()?;
                    cmd.args(["-i", "--print", RESOLVE_TEMPLATE, "--"]).args(chunk);
                    // A failed track fails the run but still prints the others.
                    let out = cmd.output().ok()?;
                    Some(parse_resolved(&String::from_utf8_lossy(&out.stdout)))
                })
            })
            .collect();
        runs.into_iter().filter_map(|r| r.join().ok().flatten()).flatten().collect()
    });
    for item in items {
        if let Some(r) = found.get(&item.url) {
            item.title = r.title.clone();
            item.uploader = item.uploader.take().or_else(|| r.uploader.clone());
            item.duration = item.duration.or(r.duration);
        }
    }
}

const RESOLVE_TEMPLATE: &str = "%(original_url)s\t%(uploader)s\t%(duration)s\t%(title)s";

#[derive(Debug, PartialEq)]
struct Resolved {
    title: String,
    uploader: Option<String>,
    duration: Option<f64>,
}

/// Reads [`RESOLVE_TEMPLATE`] lines, keyed by the link that was asked about.
fn parse_resolved(out: &str) -> HashMap<String, Resolved> {
    let field = |v: &str| (!v.is_empty() && v != "NA").then(|| v.to_owned());
    out.lines()
        .filter_map(|l| {
            let mut f = l.trim_end_matches('\r').splitn(4, '\t');
            let (url, uploader, duration, title) = (f.next()?, f.next()?, f.next()?, field(f.next()?)?);
            Some((
                url.to_owned(),
                Resolved {
                    title,
                    uploader: field(uploader),
                    duration: duration.parse().ok(),
                },
            ))
        })
        .collect()
}

/// One downloadable stream from the lookup.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FormatInfo {
    pub id: String,
    pub ext: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fps: Option<f32>,
    /// `None` when the format has no video.
    pub vcodec: Option<String>,
    /// `None` when the format has no audio.
    pub acodec: Option<String>,
    /// Total bitrate in kbit/s.
    pub tbr: Option<f64>,
    /// Exact or approximate size in bytes.
    pub size: Option<u64>,
    pub note: Option<String>,
}

impl FormatInfo {
    pub fn has_video(&self) -> bool {
        self.vcodec.is_some()
    }

    pub fn has_audio(&self) -> bool {
        self.acodec.is_some()
    }

    /// Size in bytes, estimated from the bitrate when the site doesn't say.
    pub fn estimated_size(&self, duration: Option<f64>) -> Option<u64> {
        self.size
            .or_else(|| Some((self.tbr? * 1000.0 / 8.0 * duration?) as u64))
    }

    /// e.g. `1080p60`, or the format note for audio.
    pub fn quality_label(&self) -> String {
        match self.height {
            Some(h) if self.has_video() => match self.fps {
                Some(f) if f > 30.5 => format!("{h}p{}", f.round()),
                _ => format!("{h}p"),
            },
            _ => match self.tbr {
                Some(t) => format!("{t:.0} kbps"),
                None => self.note.clone().unwrap_or_default(),
            },
        }
    }
}

/// A quality the user can pick: one row per distinct video height.
#[derive(Clone, Debug, PartialEq)]
pub struct HeightChoice {
    pub height: u32,
    pub fps: Option<f32>,
    /// Best video at this height plus the best audio.
    pub size: Option<u64>,
}

/// Distinct video heights, tallest first, with the size yt-dlp's pick would roughly have.
pub fn height_choices(formats: &[FormatInfo], duration: Option<f64>) -> Vec<HeightChoice> {
    let audio = best_audio_size(formats, duration);
    let mut heights: Vec<u32> = formats
        .iter()
        .filter(|f| f.has_video())
        .filter_map(|f| f.height)
        .filter(|h| *h > 0)
        .collect();
    heights.sort_unstable_by(|a, b| b.cmp(a));
    heights.dedup();
    heights
        .into_iter()
        .map(|h| {
            let at: Vec<&FormatInfo> = formats
                .iter()
                .filter(|f| f.has_video() && f.height == Some(h))
                .collect();
            let best = at
                .iter()
                .max_by(|a, b| a.tbr.unwrap_or(0.0).total_cmp(&b.tbr.unwrap_or(0.0)));
            let video = best.and_then(|f| f.estimated_size(duration));
            let needs_audio = best.is_some_and(|f| !f.has_audio());
            HeightChoice {
                height: h,
                fps: at.iter().filter_map(|f| f.fps).reduce(f32::max),
                size: match (video, needs_audio) {
                    (Some(v), true) => Some(v + audio.unwrap_or(0)),
                    (v, _) => v,
                },
            }
        })
        .collect()
}

pub fn best_audio_size(formats: &[FormatInfo], duration: Option<f64>) -> Option<u64> {
    formats
        .iter()
        .filter(|f| f.has_audio() && !f.has_video())
        .max_by(|a, b| a.tbr.unwrap_or(0.0).total_cmp(&b.tbr.unwrap_or(0.0)))
        .and_then(|f| f.estimated_size(duration))
}

#[derive(Deserialize)]
struct RawInfo {
    #[serde(rename = "_type")]
    kind: Option<String>,
    title: Option<String>,
    uploader: Option<String>,
    channel: Option<String>,
    duration: Option<f64>,
    thumbnail: Option<String>,
    #[serde(default)]
    thumbnails: Vec<RawThumb>,
    #[serde(default)]
    entries: Vec<serde_json::Value>,
    playlist_count: Option<usize>,
    extractor_key: Option<String>,
    #[serde(default)]
    formats: Vec<RawFormat>,
    #[serde(default)]
    subtitles: std::collections::BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    automatic_captions: std::collections::BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    chapters: Option<Vec<serde_json::Value>>,
    track: Option<String>,
    artist: Option<String>,
    album: Option<String>,
}

#[derive(Deserialize)]
struct RawFormat {
    format_id: Option<String>,
    ext: Option<String>,
    width: Option<f64>,
    height: Option<f64>,
    fps: Option<f64>,
    vcodec: Option<String>,
    acodec: Option<String>,
    tbr: Option<f64>,
    filesize: Option<f64>,
    filesize_approx: Option<f64>,
    format_note: Option<String>,
}

impl RawFormat {
    fn into_info(self) -> Option<FormatInfo> {
        let codec = |c: Option<String>| c.filter(|c| c != "none" && !c.is_empty());
        let f = FormatInfo {
            id: self.format_id?,
            ext: self.ext.unwrap_or_default(),
            width: self.width.map(|v| v as u32),
            height: self.height.map(|v| v as u32),
            fps: self.fps.map(|v| v as f32),
            vcodec: codec(self.vcodec),
            acodec: codec(self.acodec),
            tbr: self.tbr,
            size: self.filesize.or(self.filesize_approx).map(|v| v as u64),
            note: self.format_note,
        };
        // Storyboards and other image-only "formats".
        (f.has_video() || f.has_audio()).then_some(f)
    }
}

#[derive(Deserialize)]
struct RawThumb {
    url: String,
}

pub(crate) fn base_command(tools: &ToolPaths, net: &NetworkOptions) -> Result<std::process::Command> {
    let mut cmd = tools.ytdlp_command()?;
    cmd.env("PYTHONIOENCODING", "utf-8")
        .args(["--encoding", "utf-8", "--no-warnings", "--ignore-config"]);
    if let Some(dir) = tools.ffmpeg.as_ref().and_then(|f| f.parent()) {
        cmd.arg("--ffmpeg-location").arg(dir);
    }
    if let Some(js) = &tools.js_runtime {
        cmd.arg("--js-runtimes")
            .arg(format!("{}:{}", js.name, js.path.display()));
    }
    cmd.args(net.args());
    Ok(cmd)
}

/// `yt-dlp -J --flat-playlist URL`, parsed into the bits the UI shows.
pub fn fetch_info(tools: &ToolPaths, net: &NetworkOptions, url: &str) -> Result<MediaInfo> {
    let look_up = |net: &NetworkOptions| parse_info(&run_json(info_command(tools, net, url)?)?);
    let info = if crate::platform::is_account_list(url) {
        with_account(net, look_up)?
    } else {
        signed_out_first(net, look_up)?
    };
    crate::linkcheck::shared().record_listing(&info.items);
    Ok(info)
}

/// Runs a look-up only the signed-in account can make, saying so when it's not signed in or
/// YouTube didn't take the sign-in.
fn with_account<T>(net: &NetworkOptions, look_up: impl Fn(&NetworkOptions) -> Result<T>) -> Result<T> {
    if !net.signs_in() {
        bail!("{}", advice::SIGN_IN);
    }
    look_up(net).map_err(|e| {
        let lower = e.to_string().to_lowercase();
        if lower.contains(NO_PLAYLIST) || lower.contains("401") || lower.contains("authentication credential") {
            anyhow::anyhow!("{}", advice::SIGN_IN_AGAIN)
        } else {
            e
        }
    })
}

/// A playlist in the signed-in YouTube account's library.
#[derive(Clone, Debug, PartialEq)]
pub struct AccountPlaylist {
    pub title: String,
    pub url: String,
}

/// The signed-in YouTube account's playlists, Liked music first.
pub fn account_playlists(tools: &ToolPaths, net: &NetworkOptions) -> Result<Vec<AccountPlaylist>> {
    const FEED: &str = "https://www.youtube.com/feed/playlists";
    let feed = with_account(net, |net| parse_info(&run_json(info_command(tools, net, FEED)?)?))?;
    Ok(account_lists(feed.items))
}

fn account_lists(items: Vec<PlaylistItem>) -> Vec<AccountPlaylist> {
    // Not in the feed: it belongs to YouTube Music.
    let liked = AccountPlaylist {
        title: "Liked music".into(),
        url: "https://www.youtube.com/playlist?list=LM".into(),
    };
    let mut lists = vec![liked];
    for item in items {
        let url = crate::platform::canonical(&item.url);
        if url.contains("/playlist?list=") && !lists.iter().any(|l| l.url == url) {
            lists.push(AccountPlaylist { title: item.title, url });
        }
    }
    lists
}

/// The yt-dlp run behind fetch_info.
fn info_command(
    tools: &ToolPaths,
    net: &NetworkOptions,
    url: &str,
) -> Result<std::process::Command> {
    let mut cmd = base_command(tools, net)?;
    // The same clients the stream look-up asks for: the default one costs a player download
    // and a JS challenge just to list a video's formats, which is the slow part on a phone.
    cmd.args(["--extractor-args", YOUTUBE_CLIENTS])
        .args(["-J", "--flat-playlist", "--", url]);
    Ok(cmd)
}

/// Runs a yt-dlp `-J` command and returns its JSON, or its error made readable.
fn run_json(mut cmd: std::process::Command) -> Result<Vec<u8>> {
    let out = cmd.output().context("failed to run yt-dlp")?;
    if !out.status.success() {
        bail!("{}", friendly_error(error_line(&String::from_utf8_lossy(&out.stderr))));
    }
    Ok(out.stdout)
}

/// The line of yt-dlp's error output that says what went wrong, without its `ERROR:`.
fn error_line(err: &str) -> &str {
    err.lines()
        .rev()
        .find(|l| l.starts_with("ERROR:"))
        .or_else(|| err.lines().rev().find(|l| !l.trim().is_empty()))
        .unwrap_or("yt-dlp failed")
        .trim_start_matches("ERROR:")
        .trim()
}

/// A direct audio stream for a page URL, valid for a few hours at most.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StreamInfo {
    pub url: String,
    /// Headers the stream's server expects, as `Name: value\r\n` lines for ffmpeg.
    pub headers: Option<String>,
    pub title: String,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub duration: Option<f64>,
    pub thumbnail: Option<String>,
}

/// The YouTube clients look-ups ask for. yt-dlp's default asks for a client whose formats cost
/// a player download and a JS challenge solve, which is seconds of QuickJS on Android for no
/// better audio or metadata; these hand out the same formats without it, and the next two are
/// there for videos the first can't see. Other sites ignore the setting.
const YOUTUBE_CLIENTS: &str = "youtube:player_client=visionos,android_vr,web";

/// The yt-dlp run that finds a link's stream: one JSON look-up of its best audio.
fn stream_command(tools: &ToolPaths, net: &NetworkOptions) -> Result<std::process::Command> {
    const ARGS: [&str; 4] = ["-J", "-f", "bestaudio/best", "--no-playlist"];
    let mut cmd = base_command(tools, net)?;
    cmd.args(["--extractor-args", YOUTUBE_CLIENTS]).args(ARGS);
    Ok(cmd)
}

/// `yt-dlp -J -f bestaudio/best --no-playlist URL`: the stream to play `url` from. Asked of a
/// yt-dlp kept running for it (see [`super::ytdlp_worker`], warmed at launch by
/// [`warm_stream_worker`]) when one can be, as songs are looked up one after another.
///
/// A YouTube video, Bandcamp track or SoundCloud track is first asked of the site directly
/// ([`super::youtube`], [`super::bandcamp`], [`super::soundcloud`]), signed out, which
/// skips yt-dlp altogether; yt-dlp answers whatever that can't. That holds even while look-ups
/// sign in after a bot check, as the direct ask is cheap and often still answered.
pub fn resolve_stream(tools: &ToolPaths, net: &NetworkOptions, url: &str) -> Result<StreamInfo> {
    if let Some(stream) = super::youtube::resolve(net, url)
        .or_else(|| super::bandcamp::resolve(net, url))
        .or_else(|| super::soundcloud::resolve(net, url))
    {
        return Ok(stream);
    }
    signed_out_first(net, |net| resolve_stream_as(tools, net, url))
}

fn resolve_stream_as(tools: &ToolPaths, net: &NetworkOptions, url: &str) -> Result<StreamInfo> {
    match super::ytdlp_worker::extract(stream_command(tools, net)?, url) {
        Some(Ok(info)) => stream_info(serde_json::from_value(info).context("unexpected yt-dlp output")?),
        Some(Err(e)) => bail!("{}", friendly_error(error_line(&e))),
        None => {
            let mut cmd = stream_command(tools, net)?;
            cmd.args(["--", url]);
            parse_stream(&run_json(cmd)?)
        }
    }
}

/// Starts the yt-dlp worker stream look-ups use, so the first song doesn't wait for Python,
/// yt-dlp and its extractors to start. Call it when the app starts and after the tools or the
/// network settings change; it starts a thread and returns at once.
pub fn warm_stream_worker(tools: ToolPaths, net: NetworkOptions) {
    if tools.ytdlp.is_none() {
        return;
    }
    thread::spawn(move || {
        // The worker the next look-up asks: usually the signed-out one.
        if let Ok(cmd) = stream_command(&tools, &first_look_up(&net)) {
            super::ytdlp_worker::warm(cmd);
        }
    });
}

/// Lets the next look-up start a fresh worker, e.g. after yt-dlp was updated.
pub fn reset_stream_worker() {
    super::ytdlp_worker::reset();
}

#[derive(Deserialize)]
struct RawStream {
    url: Option<String>,
    #[serde(default)]
    http_headers: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    requested_formats: Vec<RawStream>,
    title: Option<String>,
    track: Option<String>,
    artist: Option<String>,
    uploader: Option<String>,
    channel: Option<String>,
    album: Option<String>,
    duration: Option<f64>,
    thumbnail: Option<String>,
    #[serde(default)]
    thumbnails: Vec<RawThumb>,
}

fn parse_stream(json: &[u8]) -> Result<StreamInfo> {
    stream_info(serde_json::from_slice(json).context("unexpected yt-dlp output")?)
}

fn stream_info(mut raw: RawStream) -> Result<StreamInfo> {
    // A merged pick lists its parts; the audio one is last.
    if raw.url.is_none()
        && let Some(part) = raw.requested_formats.pop()
    {
        raw.url = part.url;
        raw.http_headers = part.http_headers;
    }
    let url = raw.url.ok_or_else(|| anyhow!("This link has no playable stream."))?;
    let headers: String = raw
        .http_headers
        .iter()
        .map(|(k, v)| format!("{k}: {v}\r\n"))
        .collect();
    Ok(StreamInfo {
        url,
        headers: (!headers.is_empty()).then_some(headers),
        title: raw.track.or(raw.title).unwrap_or_else(|| "Untitled".into()),
        artist: raw.artist.or(raw.uploader).or(raw.channel),
        album: raw.album,
        duration: raw.duration,
        thumbnail: raw.thumbnail.or_else(|| raw.thumbnails.last().map(|t| t.url.clone())),
    })
}

fn parse_info(json: &[u8]) -> Result<MediaInfo> {
    let raw: RawInfo = serde_json::from_slice(json).context("unexpected yt-dlp output")?;
    let is_playlist = raw.kind.as_deref() == Some("playlist");
    Ok(MediaInfo {
        title: raw.title.unwrap_or_else(|| "Untitled".into()),
        uploader: raw.uploader.or(raw.channel),
        duration: raw.duration,
        thumbnail: raw
            .thumbnail
            .or_else(|| raw.thumbnails.last().map(|t| t.url.clone())),
        is_playlist,
        entries: raw.playlist_count.unwrap_or(raw.entries.len()),
        items: raw.entries.iter().filter_map(PlaylistItem::from_flat).collect(),
        extractor: raw.extractor_key,
        formats: raw.formats.into_iter().filter_map(RawFormat::into_info).collect(),
        subtitle_langs: raw
            .subtitles
            .into_keys()
            .filter(|k| k != "live_chat")
            .collect(),
        has_auto_captions: !raw.automatic_captions.is_empty(),
        chapters: raw.chapters.map_or(0, |c| c.len()),
        track: raw.track,
        artist: raw.artist,
        album: raw.album,
    })
}

/// The settings [`friendly_error`] points to. Android has no tools installer or browser
/// cookies (its yt-dlp, Python and QuickJS ship with the app), only a cookies.txt file, which
/// its in-app sign-in writes.
#[cfg(not(target_os = "android"))]
mod advice {
    pub const JS_RUNTIME: &str = "YouTube needs a JavaScript runtime. Install Deno from Settings > Tools.";
    pub const COOKIES_UNREADABLE: &str = "Redline couldn't read the browser's cookies. Close the browser and try again, \
                                          or switch to Firefox or a cookies.txt file in Settings > Network & sign-in.";
    pub const BOT_CHECK: &str = "Or sign in with browser cookies in Settings > Network & sign-in.";
    pub const SIGN_IN: &str = "This needs a signed-in account. Turn on browser cookies in Settings > Network & sign-in.";
    pub const SIGN_IN_AGAIN: &str = "YouTube didn't accept your sign-in. Check you're signed in to YouTube in the browser \
                                     picked in Settings > Network & sign-in, then try again.";
}

#[cfg(target_os = "android")]
mod advice {
    pub const JS_RUNTIME: &str = "YouTube needs a JavaScript runtime, and the one built into Redline didn't work. \
                                  Reinstalling Redline may fix it.";
    pub const COOKIES_UNREADABLE: &str = "Redline couldn't read the sign-in cookies. Sign in again in Settings > Network & sign-in.";
    pub const BOT_CHECK: &str = "Or sign in from Settings > Network & sign-in.";
    pub const SIGN_IN: &str = "This needs a signed-in account. Sign in from Settings > Network & sign-in.";
    pub const SIGN_IN_AGAIN: &str = "YouTube didn't accept your sign-in; it may have expired. Sign in again in Settings > Network & sign-in.";
}

/// Adds a hint to errors whose cause isn't obvious from yt-dlp's wording.
pub fn friendly_error(msg: &str) -> String {
    let lower = msg.to_lowercase();
    // yt-dlp's wording (curly or straight apostrophe) is all `--cookies` flags and wiki links,
    // and Android shows an error's first line, so this one is replaced rather than appended
    // to. The replacement still matches, so applying this twice changes nothing.
    if lower.contains("confirm you") && lower.contains("not a bot") {
        format!(
            "YouTube wants to confirm you're not a bot. This network has made too many requests; \
             try again later.\n\n{}",
            advice::BOT_CHECK
        )
    } else if lower.contains("js runtime") || lower.contains("javascript runtime") || lower.contains("n challenge") {
        format!("{msg}\n\n{}", advice::JS_RUNTIME)
    } else if lower.contains("could not copy") && lower.contains("cookie")
        || lower.contains("failed to decrypt")
        || lower.contains("cookie") && lower.contains("permission denied")
    {
        format!("{msg}\n\n{}", advice::COOKIES_UNREADABLE)
    } else if NEEDS_SIGN_IN.iter().any(|w| lower.contains(w)) {
        format!("{msg}\n\n{}", advice::SIGN_IN)
    } else if lower.contains(NO_PLAYLIST) {
        format!("{msg}\n\nIf it's private, sign in to the account it belongs to in Settings > Network & sign-in.")
    } else if lower.contains("unsupported url") {
        "That link isn't from a supported site.".to_owned()
    } else {
        msg.to_owned()
    }
}

pub fn build_args(req: &DownloadRequest) -> Vec<String> {
    let o = &req.options;
    let mut a: Vec<String> = Vec::new();
    let mut push = |s: &str| a.push(s.to_owned());

    push("--newline");
    push("--progress");
    push("--progress-template");
    push("download:RL|%(progress._percent_str)s|%(progress._speed_str)s|%(progress._eta_str)s");
    push("--progress-template");
    push("postprocess:RLPP|%(progress.postprocessor)s");
    push("--print");
    push("before_dl:RLTITLE|%(title)s");
    push("--print");
    push("before_dl:RLNAME|%(filename)s");
    push("--print");
    push("after_move:RLFILE|%(filepath)s");
    push("--no-mtime");
    push(if o.playlist { "--yes-playlist" } else { "--no-playlist" });

    match o.mode {
        Mode::Video => {
            push("-f");
            if let Some(f) = &req.format {
                push(f);
            } else {
                push("bv*+ba/b");
                let mut sort = Vec::new();
                if o.max_height > 0 {
                    sort.push(format!("res:{}", o.max_height));
                }
                match o.container.as_str() {
                    // h264/aac keeps mp4 files playable everywhere.
                    "mp4" => sort.extend(["vcodec:h264".into(), "acodec:m4a".into()]),
                    "webm" => sort.extend(["vcodec:vp9".into(), "acodec:opus".into()]),
                    _ => {}
                }
                if !sort.is_empty() {
                    push("-S");
                    push(&sort.join(","));
                }
            }
            push("--merge-output-format");
            push(&o.container);
            if o.embed_subs && o.subs_mode == SubsMode::Embed {
                push("--embed-subs");
            }
            if o.embed_thumbnail && o.container != "webm" {
                push("--embed-thumbnail");
            }
        }
        Mode::Audio => {
            push("-f");
            push(req.format.as_deref().unwrap_or("ba/b"));
            push("-x");
            push("--audio-format");
            push(&o.audio_format);
            if !is_lossless(&o.audio_format) {
                push("--audio-quality");
                push(&o.audio_bitrate);
            }
            if o.embed_thumbnail && o.audio_format != "wav" {
                push("--embed-thumbnail");
            }
        }
    }
    if o.embed_subs {
        // Audio has nowhere to embed subtitles, so they're always saved alongside.
        if o.mode == Mode::Audio || o.subs_mode == SubsMode::Srt {
            push("--write-subs");
            push("--convert-subs");
            push("srt");
        }
        if o.auto_subs {
            push("--write-auto-subs");
        }
        push("--sub-langs");
        push(if o.sub_langs.trim().is_empty() { DEFAULT_SUB_LANGS } else { o.sub_langs.trim() });
    }
    let embeds_cover = o.embed_thumbnail
        && match o.mode {
            Mode::Video => o.container != "webm",
            Mode::Audio => o.audio_format != "wav",
        };
    if embeds_cover && o.square_cover {
        push("--convert-thumbnails");
        push("jpg");
        push("--ppa");
        push("ThumbnailsConvertor+FFmpeg_o:-c:v mjpeg -vf \"crop='min(iw,ih)':'min(iw,ih)'\"");
    }
    if o.embed_metadata {
        push("--embed-metadata");
    }
    let split = o.split_chapters && req.trim.is_none() && !o.playlist;
    if split {
        push("--split-chapters");
    }
    if o.remove_sponsors {
        push("--sponsorblock-remove");
        push("sponsor,selfpromo,interaction");
    }
    if let Some(archive) = &req.archive {
        a.push("--download-archive".into());
        a.push(archive.display().to_string());
    }
    let mut push = |s: &str| a.push(s.to_owned());
    if let Some(t) = &req.trim {
        push("--download-sections");
        push(&t.section());
        if t.precise {
            push("--force-keyframes-at-cuts");
        }
    }

    push("-P");
    a.push(req.out_dir.display().to_string());
    a.push("-o".into());
    a.push(match (&req.trim, o.playlist) {
        (_, true) => {
            "%(playlist_title,playlist|Playlist)s/%(playlist_index|0)03d - %(title)s.%(ext)s".into()
        }
        (Some(t), false) => format!("%(title)s [%(id)s] {}.%(ext)s", t.label()),
        (None, false) => "%(title)s [%(id)s].%(ext)s".into(),
    });
    if split {
        a.push("-o".into());
        a.push(
            "chapter:%(title)s [%(id)s] - chapters/%(section_number)02d - %(section_title)s.%(ext)s"
                .into(),
        );
    }
    a.push("--".into());
    a.push(req.url.clone());
    a
}

#[derive(Debug, PartialEq)]
pub enum Line {
    Progress { percent: Option<f32>, speed: String, eta: String },
    PostProcess(String),
    Title(String),
    /// The file about to be downloaded, before any conversion.
    Name(PathBuf),
    File(PathBuf),
    /// An item was skipped because it's in the download archive.
    Archived,
    Other,
}

pub fn parse_line(line: &str) -> Line {
    if let Some(rest) = line.strip_prefix("RL|") {
        let mut parts = rest.split('|').map(str::trim);
        let pct = parts.next().unwrap_or("");
        let speed = parts.next().unwrap_or("").to_owned();
        let eta = parts.next().unwrap_or("").to_owned();
        let percent = pct
            .trim_end_matches('%')
            .trim()
            .parse::<f32>()
            .ok()
            .map(|p| p / 100.0);
        let clean = |s: String| if s == "NA" || s.contains("Unknown") { String::new() } else { s };
        Line::Progress {
            percent,
            speed: clean(speed),
            eta: clean(eta),
        }
    } else if let Some(rest) = line.strip_prefix("RLPP|") {
        Line::PostProcess(rest.trim().to_owned())
    } else if let Some(rest) = line.strip_prefix("RLTITLE|") {
        Line::Title(rest.trim().to_owned())
    } else if let Some(rest) = line.strip_prefix("RLNAME|") {
        Line::Name(PathBuf::from(rest.trim()))
    } else if let Some(rest) = line.strip_prefix("RLFILE|") {
        Line::File(PathBuf::from(rest.trim()))
    } else if line.contains("has already been recorded in the archive") {
        Line::Archived
    } else {
        Line::Other
    }
}

fn postprocessor_label(name: &str) -> String {
    match name {
        "Merger" => "Merging video and audio…".into(),
        "ExtractAudio" => "Extracting audio…".into(),
        "EmbedThumbnail" => "Embedding cover art…".into(),
        "Metadata" | "FFmpegMetadata" => "Writing metadata…".into(),
        "EmbedSubtitle" => "Embedding subtitles…".into(),
        "MoveFiles" => "Finishing…".into(),
        "SponsorBlock" | "ModifyChapters" => "Removing sponsor segments…".into(),
        "SplitChapters" | "FFmpegSplitChapters" => "Splitting chapters…".into(),
        "FFmpegSubtitlesConvertor" | "SubtitlesConvertor" => "Converting subtitles…".into(),
        "ThumbnailsConvertor" | "FFmpegThumbnailsConvertor" => "Preparing cover art…".into(),
        other => format!("Processing ({other})…"),
    }
}

/// The finished file `name` (what yt-dlp downloads to) becomes.
fn final_name(name: &Path, o: &DownloadOptions) -> PathBuf {
    match o.mode {
        Mode::Audio => name.with_extension(&o.audio_format),
        Mode::Video => name.to_path_buf(),
    }
}

/// A file is there that we may not write to, such as one saved by an earlier install of the
/// app: Android gives those to nobody else.
fn is_locked(path: &Path) -> bool {
    let denied = |e: std::io::Error| e.kind() == std::io::ErrorKind::PermissionDenied;
    path.is_file() && std::fs::OpenOptions::new().append(true).open(path).is_err_and(denied)
}

/// `name` with " (n)" before its extension.
fn numbered(name: &Path, n: u32) -> PathBuf {
    let ext = name.extension().unwrap_or_default().to_string_lossy();
    let stem = name.file_stem().unwrap_or_default().to_string_lossy();
    name.with_file_name(format!("{stem} ({n}).{ext}"))
}

/// Removes what a failed run left beside `name` (the untouched audio, a cover).
fn remove_leftovers(name: &Path, since: std::time::SystemTime) {
    let (Some(dir), Some(stem)) = (name.parent(), name.file_stem()) else { return };
    let prefix = format!("{}.", stem.to_string_lossy());
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let ours = entry.file_name().to_string_lossy().starts_with(&prefix)
            && entry.metadata().and_then(|m| m.modified()).is_ok_and(|t| t >= since);
        if ours {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

pub fn download(
    tools: &ToolPaths,
    req: &DownloadRequest,
    cancel: &CancelHandle,
    rep: &Reporter,
) -> Result<Option<PathBuf>> {
    let since = std::time::SystemTime::now();
    let mut name = None;
    let result = download_as(tools, req, build_args(req), &mut name, cancel, rep);
    let locked = name.filter(|n| !req.options.playlist && is_locked(&final_name(n, &req.options)));
    let Some(name) = locked else { return result };
    if result.as_ref().is_err_and(|e| e.is::<crate::jobs::Cancelled>()) {
        return result;
    }
    // Save under the next free name instead.
    remove_leftovers(&name, since);
    let n = (1..).find(|n| !is_locked(&final_name(&numbered(&name, *n), &req.options))).unwrap_or(1);
    let args = build_args(req)
        .into_iter()
        .map(|a| if a.ends_with(".%(ext)s") { a.replace(".%(ext)s", &format!(" ({n}).%(ext)s")) } else { a })
        .collect();
    download_as(tools, req, args, &mut None, cancel, rep)
}

fn download_as(
    tools: &ToolPaths,
    req: &DownloadRequest,
    args: Vec<String>,
    name: &mut Option<PathBuf>,
    cancel: &CancelHandle,
    rep: &Reporter,
) -> Result<Option<PathBuf>> {
    std::fs::create_dir_all(&req.out_dir)
        .with_context(|| format!("can't create {}", req.out_dir.display()))?;
    let mut cmd = base_command(tools, &req.network)?;
    cmd.args(args);

    let mut last_file: Option<PathBuf> = None;
    let mut items = 0usize;
    let mut archived = 0usize;
    run_streaming(cmd, cancel, |line| match parse_line(line) {
        Line::Progress { percent, speed, eta } => {
            let mut detail = Vec::new();
            if let Some(p) = percent {
                detail.push(format!("{:.0}%", p * 100.0));
            }
            if !speed.is_empty() {
                detail.push(speed);
            }
            if !eta.is_empty() {
                detail.push(format!("{eta} left"));
            }
            if req.options.playlist && items > 0 {
                detail.insert(0, format!("Item {items}"));
            }
            rep.progress(percent, detail.join(" · "));
        }
        Line::PostProcess(name) => rep.processing(postprocessor_label(&name)),
        Line::Title(t) => {
            items += 1;
            rep.title(t);
        }
        Line::Name(p) => *name = Some(p),
        Line::File(p) => last_file = Some(p),
        Line::Archived => archived += 1,
        Line::Other => {}
    })
    .map_err(|e| {
        if e.is::<crate::jobs::Cancelled>() {
            e
        } else {
            anyhow!(friendly_error(&format!("{e:#}")))
        }
    })?;

    // `--print` makes yt-dlp quiet, so the "already recorded" line usually isn't shown; a run
    // with an archive that started nothing and wrote nothing means everything was skipped.
    if last_file.is_none() && (archived > 0 || req.archive.is_some() && items == 0) {
        return Err(AlreadyDownloaded.into());
    }
    if let (Some(tags), Some(file)) = (&req.tags, &last_file)
        && !req.options.playlist
    {
        rep.processing("Writing tags…");
        write_tags(tools, file, tags, cancel)?;
    }
    // For playlists, point "open" at the playlist folder rather than the last track.
    Ok(match (req.options.playlist && items > 1, last_file) {
        (true, Some(f)) => f.parent().map(Path::to_path_buf),
        (_, f) => f,
    })
}

/// ffmpeg arguments that copy `input` to `output` with new title/artist/album tags.
fn tag_args(input: &Path, output: &Path, tags: &Tags, has_cover: bool) -> Vec<String> {
    let mut a: Vec<String> = ["-hide_banner", "-nostdin", "-y", "-loglevel", "error", "-i"]
        .into_iter()
        .map(String::from)
        .collect();
    a.push(input.display().to_string());
    // Audio plus any cover image; data tracks (e.g. timed metadata) can break the muxer.
    a.extend(["-map", "0:a", "-map", "0:v?", "-map_metadata", "0", "-c", "copy"].map(String::from));
    let ext = input
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        // Keep the cover as cover art rather than a video track.
        "m4a" | "mp4" if has_cover => {
            a.extend(["-disposition:v", "attached_pic"].map(String::from))
        }
        "mp3" => a.extend(["-id3v2_version", "3"].map(String::from)),
        _ => {}
    }
    for (key, value) in [("title", &tags.title), ("artist", &tags.artist), ("album", &tags.album)] {
        if !value.trim().is_empty() {
            a.push("-metadata".into());
            a.push(format!("{key}={}", value.trim()));
        }
    }
    a.push(output.display().to_string());
    a
}

fn write_tags(tools: &ToolPaths, file: &Path, tags: &Tags, cancel: &CancelHandle) -> Result<()> {
    let ffmpeg = tools
        .ffmpeg
        .as_ref()
        .ok_or_else(|| anyhow!("ffmpeg is not installed"))?;
    let ext = file.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default();
    let tmp = file.with_extension(format!("tagging.{ext}"));
    let has_cover = tools.ffprobe.as_ref().is_some_and(|p| {
        command(p)
            .args(["-v", "error", "-select_streams", "v", "-show_entries", "stream=index", "-of", "csv=p=0"])
            .arg(file)
            .output()
            .is_ok_and(|o| !o.stdout.trim_ascii().is_empty())
    });
    let mut cmd = command(ffmpeg);
    cmd.args(tag_args(file, &tmp, tags, has_cover));
    if let Err(e) = run_streaming(cmd, cancel, |_| {}) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e.context("couldn't write tags"));
    }
    std::fs::rename(&tmp, file).context("couldn't replace the file with the tagged copy")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_progress_lines() {
        assert_eq!(
            parse_line("RL| 62.5%|   2.10MiB/s|00:12"),
            Line::Progress {
                percent: Some(0.625),
                speed: "2.10MiB/s".into(),
                eta: "00:12".into()
            }
        );
        assert_eq!(
            parse_line("RL|  N/A|Unknown B/s|NA"),
            Line::Progress {
                percent: None,
                speed: String::new(),
                eta: String::new()
            }
        );
        assert_eq!(parse_line("RLPP|Merger"), Line::PostProcess("Merger".into()));
        assert_eq!(parse_line("RLTITLE|Some song"), Line::Title("Some song".into()));
        assert_eq!(
            parse_line("RLFILE|C:\\out\\a [x].mp4"),
            Line::File(PathBuf::from("C:\\out\\a [x].mp4"))
        );
        assert_eq!(parse_line("[youtube] abc: Downloading webpage"), Line::Other);
        assert_eq!(
            parse_line("[download] Song has already been recorded in the archive"),
            Line::Archived
        );
    }

    fn req(options: DownloadOptions) -> DownloadRequest {
        DownloadRequest {
            url: "https://example.com/v".into(),
            options,
            out_dir: PathBuf::from("out"),
            ..Default::default()
        }
    }

    #[test]
    fn names_around_a_locked_file() {
        let name = Path::new("out/A song [x.y].webm");
        let audio = DownloadOptions { mode: Mode::Audio, audio_format: "mp3".into(), ..Default::default() };
        assert_eq!(final_name(name, &audio), Path::new("out/A song [x.y].mp3"));
        assert_eq!(numbered(name, 2), Path::new("out/A song [x.y] (2).webm"));

        let dir = std::env::temp_dir().join(format!("redline-locked-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (song, old, other) = (dir.join("a [1].mp3"), dir.join("a [1].webm"), dir.join("a [1] live.mp3"));
        std::fs::write(&old, "x").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(30));
        let since = std::time::SystemTime::now();
        std::thread::sleep(std::time::Duration::from_millis(30));
        for f in [&song, &other] {
            std::fs::write(f, "x").unwrap();
        }
        assert!(!is_locked(&song) && !is_locked(&dir.join("none.mp3")));
        remove_leftovers(&song, since);
        assert!(!song.exists() && old.exists() && other.exists(), "only what this run wrote");
        let mut p = std::fs::metadata(&other).unwrap().permissions();
        p.set_readonly(true);
        std::fs::set_permissions(&other, p.clone()).unwrap();
        assert!(is_locked(&other));
        #[allow(clippy::permissions_set_readonly_false)]
        p.set_readonly(false);
        std::fs::set_permissions(&other, p).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn format_subs_chapter_args() {
        let mut r = req(DownloadOptions::default());
        r.format = Some("137+140".into());
        let a = build_args(&r);
        assert!(has_pair(&a, "-f", "137+140"));
        assert!(!a.contains(&"-S".to_string()));
        assert!(!a.contains(&"--sub-langs".to_string()));

        r.options.embed_subs = true;
        r.options.sub_langs = "de,fr".into();
        let a = build_args(&r);
        assert!(a.contains(&"--embed-subs".to_string()));
        assert!(has_pair(&a, "--sub-langs", "de,fr"));
        assert!(!a.contains(&"--write-subs".to_string()));

        r.options.subs_mode = SubsMode::Srt;
        r.options.auto_subs = true;
        let a = build_args(&r);
        assert!(!a.contains(&"--embed-subs".to_string()));
        assert!(has_pair(&a, "--convert-subs", "srt"));
        assert!(a.contains(&"--write-auto-subs".to_string()));

        r.options.split_chapters = true;
        let a = build_args(&r);
        assert!(a.contains(&"--split-chapters".to_string()));
        assert!(a.iter().any(|s| s.starts_with("chapter:")));
        r.trim = Some(Trim { start: 1.0, end: None, precise: false });
        assert!(!build_args(&r).contains(&"--split-chapters".to_string()));

        let mut audio = req(DownloadOptions {
            mode: Mode::Audio,
            square_cover: true,
            ..Default::default()
        });
        audio.format = Some("251".into());
        let a = build_args(&audio);
        assert!(has_pair(&a, "-f", "251"));
        assert!(has_pair(&a, "--convert-thumbnails", "jpg"));
        assert!(a.iter().any(|s| s.contains("crop='min(iw,ih)'")));
    }

    #[test]
    fn tag_args_copy_and_set_metadata() {
        let tags = Tags {
            title: " New ".into(),
            artist: "Band".into(),
            album: String::new(),
        };
        let a = tag_args(Path::new("a.m4a"), Path::new("a.tagging.m4a"), &tags, true).join(" ");
        assert!(a.contains("-map 0:a -map 0:v? -map_metadata 0 -c copy -disposition:v attached_pic"));
        assert!(a.contains("-metadata title=New -metadata artist=Band"));
        assert!(!a.contains("album="));
        assert!(a.ends_with("a.tagging.m4a"));
        let mp3 = tag_args(Path::new("a.mp3"), Path::new("o.mp3"), &tags, true).join(" ");
        assert!(mp3.contains("-id3v2_version 3") && !mp3.contains("disposition"));
    }

    #[test]
    fn height_choices_estimate_sizes() {
        let f = |id: &str, h: Option<u32>, v: bool, a: bool, tbr: f64, size: Option<u64>| FormatInfo {
            id: id.into(),
            height: h,
            fps: h.map(|_| 30.0),
            vcodec: v.then(|| "avc1".into()),
            acodec: a.then(|| "mp4a".into()),
            tbr: Some(tbr),
            size,
            ..Default::default()
        };
        let formats = vec![
            f("140", None, false, true, 128.0, Some(1_000)),
            f("137", Some(1080), true, false, 4000.0, Some(50_000)),
            f("136", Some(720), true, false, 2000.0, None),
            f("18", Some(360), true, true, 500.0, Some(9_000)),
        ];
        let c = height_choices(&formats, Some(10.0));
        assert_eq!(c.iter().map(|c| c.height).collect::<Vec<_>>(), vec![1080, 720, 360]);
        assert_eq!(c[0].size, Some(51_000));
        assert_eq!(c[1].size, Some(2_500_000 + 1_000), "720 estimated from bitrate");
        assert_eq!(c[2].size, Some(9_000), "combined format needs no extra audio");
        assert_eq!(formats[1].quality_label(), "1080p");
    }

    #[test]
    fn network_args() {
        assert!(NetworkOptions::default().args().is_empty());
        let mut n = NetworkOptions {
            cookies_browser: Some("firefox".into()),
            cookies_file: Some(PathBuf::from("c.txt")),
            proxy: " socks5://h:1 ".into(),
            rate_limit: "2M".into(),
            retries: 5,
        };
        let a = n.args();
        assert!(has_pair(&a, "--cookies-from-browser", "firefox"));
        assert!(!a.contains(&"--cookies".to_string()), "browser wins over file");
        assert!(has_pair(&a, "--proxy", "socks5://h:1"));
        assert!(has_pair(&a, "-r", "2M"));
        assert!(has_pair(&a, "--retries", "5"));
        n.cookies_browser = None;
        assert!(has_pair(&n.args(), "--cookies", "c.txt"));
        assert!(friendly_error("ERROR: Could not copy Chrome cookie database").contains("Firefox"));
        assert!(friendly_error("Sign in to confirm your age").contains("cookies"));
    }

    #[test]
    fn bot_check_error_leads_with_plain_words() {
        // As yt-dlp words it, after error_line drops the `ERROR:`.
        let raw = "[youtube] 6ueeeG0TBjs: Sign in to confirm you\u{2019}re not a bot. Use --cookies-from-browser \
                   or --cookies for the authentication. See  https://github.com/yt-dlp/yt-dlp/wiki/FAQ#how-do-i-pass-cookies-to-yt-dlp  \
                   for how to manually pass cookies.";
        let msg = friendly_error(raw);
        let first = msg.lines().next().unwrap();
        assert!(first.starts_with("YouTube wants to confirm you're not a bot."), "{msg}");
        assert!(first.contains("try again later"), "{msg}");
        assert!(!msg.contains("--cookies") && !msg.contains("https://"), "{msg}");
        assert!(msg.contains("Settings > Network & sign-in"), "{msg}");
        assert!(friendly_error(&raw.replace('\u{2019}', "'")) == msg, "straight apostrophe");
        assert_eq!(friendly_error(&msg), msg, "the player may apply it again");
    }

    #[test]
    fn archive_args() {
        let mut r = req(DownloadOptions::default());
        assert!(!build_args(&r).contains(&"--download-archive".to_string()));
        r.archive = Some(PathBuf::from("arch.txt"));
        assert!(has_pair(&build_args(&r), "--download-archive", "arch.txt"));
    }

    /// A look-up that answers `err` when signed out, and records which way it was asked.
    fn fake(err: Option<&'static str>, asked: &std::cell::RefCell<Vec<bool>>) -> impl Fn(&NetworkOptions) -> Result<()> {
        move |net| {
            asked.borrow_mut().push(net.signs_in());
            match err {
                Some(e) if !net.signs_in() => bail!("{}", friendly_error(e)),
                _ => Ok(()),
            }
        }
    }

    #[test]
    fn account_look_ups_go_straight_to_the_sign_in() {
        let signed_in = NetworkOptions { cookies_file: Some("c.txt".into()), ..Default::default() };
        let ask = |net: &NetworkOptions, err: Option<&'static str>| {
            let asked = std::cell::Cell::new(0);
            let r = with_account(net, |n| {
                assert!(n.signs_in());
                asked.set(asked.get() + 1);
                err.map_or(Ok(()), |e| Err(anyhow::anyhow!(e)))
            });
            (r.map_err(|e| e.to_string()), asked.get())
        };
        assert_eq!(ask(&signed_in, None), (Ok(()), 1));
        assert_eq!(ask(&NetworkOptions::default(), None), (Err(advice::SIGN_IN.into()), 0), "nothing asked signed out");
        for expired in ["LM: YouTube said: The playlist does not exist.", "HTTP Error 401: Unauthorized"] {
            assert_eq!(ask(&signed_in, Some(expired)).0, Err(advice::SIGN_IN_AGAIN.into()));
        }
        assert_eq!(ask(&signed_in, Some("timed out")).0, Err("timed out".into()));
        // A private playlist's link is asked for signed out first, then with the account.
        assert_eq!(sign_in_helps("PL1: YouTube said: The playlist does not exist."), SignInHelps::ThisLink);
    }

    #[test]
    fn reads_the_accounts_playlists() {
        let feed = br#"{"_type":"playlist","id":"playlists","title":"playlists","entries":[
            {"_type":"url","ie_key":"YoutubeTab","id":"PL1","url":"https://www.youtube.com/playlist?list=PL1","title":"Road trip"},
            {"_type":"url","ie_key":"YoutubeTab","id":"LL","url":"https://www.youtube.com/playlist?list=LL","title":"Liked videos"},
            {"_type":"url","ie_key":"YoutubeTab","id":"PL1","url":"https://www.youtube.com/playlist?list=PL1","title":"Road trip"},
            {"_type":"url","ie_key":"Youtube","id":"dQw4w9WgXcQ","url":"https://www.youtube.com/watch?v=dQw4w9WgXcQ","title":"A video"}]}"#;
        let lists = account_lists(parse_info(feed).unwrap().items);
        let titles: Vec<&str> = lists.iter().map(|l| l.title.as_str()).collect();
        assert_eq!(titles, ["Liked music", "Road trip", "Liked videos"]);
        assert_eq!(lists[1].url, "https://www.youtube.com/playlist?list=PL1");
    }

    #[test]
    fn look_ups_sign_in_only_when_it_helps() {
        let signed_in = NetworkOptions { cookies_file: Some("c.txt".into()), proxy: "p".into(), ..Default::default() };
        assert!(signed_in.signs_in() && !signed_in.signed_out().signs_in());
        assert_eq!(signed_in.signed_out().proxy, "p", "the rest is kept");
        let until = Mutex::new(None);
        let now = Instant::now();
        let run = |err, at| {
            let asked = std::cell::RefCell::new(Vec::new());
            let r = signed_out_first_at(&until, at, &signed_in, fake(err, &asked));
            (r.is_ok(), asked.into_inner())
        };

        // Without a sign-in set there's only one way to ask.
        let asked = std::cell::RefCell::new(Vec::new());
        signed_out_first_at(&until, now, &NetworkOptions::default(), fake(None, &asked)).unwrap();
        assert_eq!(asked.into_inner(), [false]);

        assert_eq!(run(None, now), (true, vec![false]), "signed out works: no sign-in");
        assert_eq!(run(Some("ERROR: Video unavailable"), now), (false, vec![false]), "signing in wouldn't help");
        assert_eq!(run(Some("Sign in to confirm your age"), now), (true, vec![false, true]), "this link needs it");
        assert_eq!(until.lock().unwrap().is_some(), false, "only for that link");

        let bot = "[youtube] x: Sign in to confirm you're not a bot. Use --cookies-from-browser";
        assert_eq!(run(Some(bot), now), (true, vec![false, true]), "bot check: signed in");
        let later = now + Duration::from_secs(60);
        assert_eq!(run(Some(bot), later), (true, vec![true]), "then straight away");
        let after = now + BOT_CHECK_SIGN_IN + Duration::from_secs(1);
        assert_eq!(run(None, after), (true, vec![false]), "until the window ends");
    }

    fn has_pair(args: &[String], a: &str, b: &str) -> bool {
        args.windows(2).any(|w| w[0] == a && w[1] == b)
    }

    #[test]
    fn video_args() {
        let args = build_args(&req(DownloadOptions {
            max_height: 720,
            container: "mp4".into(),
            ..Default::default()
        }));
        assert!(has_pair(&args, "-S", "res:720,vcodec:h264,acodec:m4a"));
        assert!(has_pair(&args, "--merge-output-format", "mp4"));
        assert!(args.contains(&"--no-playlist".to_string()));
        assert_eq!(args.last().unwrap(), "https://example.com/v");
        assert!(!args.contains(&"-x".to_string()));
    }

    #[test]
    fn audio_args() {
        let args = build_args(&req(DownloadOptions {
            mode: Mode::Audio,
            audio_format: "mp3".into(),
            audio_bitrate: "192K".into(),
            ..Default::default()
        }));
        assert!(args.contains(&"-x".to_string()));
        assert!(has_pair(&args, "--audio-format", "mp3"));
        assert!(has_pair(&args, "--audio-quality", "192K"));

        let flac = build_args(&req(DownloadOptions {
            mode: Mode::Audio,
            audio_format: "flac".into(),
            ..Default::default()
        }));
        assert!(!flac.contains(&"--audio-quality".to_string()));
    }

    #[test]
    fn trim_args() {
        let mut r = req(DownloadOptions::default());
        r.trim = Some(Trim {
            start: 5.0,
            end: Some(80.5),
            precise: true,
        });
        let args = build_args(&r);
        assert!(has_pair(&args, "--download-sections", "*5-80.5"));
        assert!(args.contains(&"--force-keyframes-at-cuts".to_string()));
        assert!(has_pair(&args, "-o", "%(title)s [%(id)s] 0m05s-1m21s.%(ext)s"));

        r.trim = Some(Trim {
            start: 3700.0,
            end: None,
            precise: false,
        });
        let args = build_args(&r);
        assert!(has_pair(&args, "--download-sections", "*3700-inf"));
        assert!(!args.contains(&"--force-keyframes-at-cuts".to_string()));
        assert!(has_pair(&args, "-o", "%(title)s [%(id)s] 1h01m40s-end.%(ext)s"));

        assert!(!build_args(&req(DownloadOptions::default())).contains(&"--download-sections".to_string()));
    }

    #[test]
    fn stream_lookups_skip_youtube_js_challenges() {
        let tools = ToolPaths { ytdlp: Some(PathBuf::from("yt-dlp")), ..Default::default() };
        let cmd = stream_command(&tools, &NetworkOptions::default()).unwrap();
        let args: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert!(
            args.windows(2).any(|w| w[0] == "--extractor-args" && w[1] == YOUTUBE_CLIENTS),
            "{args:?}"
        );
        assert!(args.contains(&"-J".to_string()) && args.contains(&"bestaudio/best".to_string()));
    }

    #[test]
    fn info_lookups_skip_youtube_js_challenges() {
        let tools = ToolPaths { ytdlp: Some(PathBuf::from("yt-dlp")), ..Default::default() };
        let cmd = info_command(&tools, &NetworkOptions::default(), "https://youtu.be/x").unwrap();
        let args: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert!(
            args.windows(2).any(|w| w[0] == "--extractor-args" && w[1] == YOUTUBE_CLIENTS),
            "{args:?}"
        );
        assert!(args.contains(&"-J".to_string()) && args.contains(&"--flat-playlist".to_string()));
    }

    #[test]
    fn parses_stream_json() {
        let s = parse_stream(
            br#"{"title":"Me at the zoo","uploader":"jawed","duration":19,"url":"https://cdn/a",
                "http_headers":{"User-Agent":"UA","Accept":"*/*"},"thumbnails":[{"url":"t1"},{"url":"t2"}]}"#,
        )
        .unwrap();
        assert_eq!(s.url, "https://cdn/a");
        assert_eq!(s.headers.as_deref(), Some("Accept: */*\r\nUser-Agent: UA\r\n"));
        assert_eq!(s.artist.as_deref(), Some("jawed"));
        assert_eq!(s.duration, Some(19.0));
        assert_eq!(s.thumbnail.as_deref(), Some("t2"));

        let merged = parse_stream(
            br#"{"title":"T","track":"Song","requested_formats":[{"url":"v"},{"url":"a","http_headers":{"X":"1"}}]}"#,
        )
        .unwrap();
        assert_eq!(merged.url, "a");
        assert_eq!(merged.title, "Song");
        assert_eq!(merged.headers.as_deref(), Some("X: 1\r\n"));
        assert!(parse_stream(br#"{"title":"T"}"#).is_err());
    }

    #[test]
    fn parses_info_json() {
        let info = parse_info(
            br#"{"_type":"video","title":"T","channel":"C","duration":61.0,"thumbnails":[{"url":"a"},{"url":"b"}]}"#,
        )
        .unwrap();
        assert_eq!(info.title, "T");
        assert_eq!(info.uploader.as_deref(), Some("C"));
        assert_eq!(info.thumbnail.as_deref(), Some("b"));
        assert!(!info.is_playlist);

        let full = parse_info(
            br#"{"title":"T","formats":[{"format_id":"sb0","vcodec":"none","acodec":"none"},
                {"format_id":"137","ext":"mp4","height":1080,"fps":60,"vcodec":"avc1","acodec":"none","filesize_approx":5e7},
                {"format_id":"140","ext":"m4a","vcodec":"none","acodec":"mp4a.40.2","tbr":129.5}],
                "subtitles":{"de":[],"live_chat":[]},"automatic_captions":{"en":[]},
                "chapters":[{},{}],"artist":"A"}"#,
        )
        .unwrap();
        assert_eq!(full.formats.len(), 2, "storyboard dropped");
        assert_eq!(full.formats[0].size, Some(50_000_000));
        assert_eq!(full.formats[0].quality_label(), "1080p60");
        assert!(!full.formats[1].has_video() && full.formats[1].has_audio());
        assert_eq!(full.subtitle_langs, vec!["de".to_string()]);
        assert!(full.has_auto_captions);
        assert_eq!(full.chapters, 2);
        assert_eq!(full.artist.as_deref(), Some("A"));

        let pl = parse_info(br#"{"_type":"playlist","title":"P","entries":[{},{},{}]}"#).unwrap();
        assert!(pl.is_playlist);
        assert_eq!(pl.entries, 3);
        assert!(pl.items.is_empty(), "entries without links are skipped");
    }

    #[test]
    fn parses_flat_playlist_entries() {
        let pl = parse_info(
            br#"{"_type":"playlist","title":"Mix","playlist_count":4,"entries":[
                {"_type":"url","ie_key":"Youtube","id":"abc","url":"https://www.youtube.com/watch?v=abc",
                 "title":"One","channel":"Band","duration":201.0,"thumbnails":[{"url":"s"},{"url":"l"}]},
                {"_type":"url","ie_key":"Youtube","id":"def","url":"def","title":"Two"},
                {"_type":"url","url":"https://soundcloud.com/a/b","title":"Three","uploader":"A"},
                {"_type":"url","ie_key":"Other","id":"zzz"}]}"#,
        )
        .unwrap();
        assert_eq!(pl.entries, 4);
        let urls: Vec<_> = pl.items.iter().map(|i| i.url.as_str()).collect();
        assert_eq!(
            urls,
            ["https://www.youtube.com/watch?v=abc", "https://www.youtube.com/watch?v=def", "https://soundcloud.com/a/b"]
        );
        assert_eq!(pl.items[0].uploader.as_deref(), Some("Band"));
        assert_eq!(pl.items[0].duration, Some(201.0));
        assert_eq!(pl.items[0].thumbnail.as_deref(), Some("l"));
        assert_eq!(pl.items[2].uploader.as_deref(), Some("A"));
    }

    #[test]
    fn flat_entries_mark_deleted_and_private_videos() {
        use crate::linkcheck::LinkStatus;
        let info = parse_info(
            br#"{"_type":"playlist","title":"Mix","entries":[
                {"_type":"url","ie_key":"Youtube","id":"a","url":"https://www.youtube.com/watch?v=a","title":"One"},
                {"_type":"url","ie_key":"Youtube","id":"b","url":"https://www.youtube.com/watch?v=b","title":"[Deleted video]"},
                {"_type":"url","ie_key":"Youtube","id":"c","url":"https://www.youtube.com/watch?v=c","title":"Three",
                 "availability":"private"}]}"#,
        )
        .unwrap();
        let availability: Vec<_> = info.items.iter().map(|i| i.availability).collect();
        assert_eq!(availability, [None, Some(LinkStatus::Dead), Some(LinkStatus::Restricted)]);
        let tracks = crate::library::tracks_from_info("https://www.youtube.com/playlist?list=x", &info);
        let titles: Vec<_> = tracks.iter().map(|t| t.title.as_str()).collect();
        assert_eq!(titles, ["One", "[Deleted video]", "Three"], "kept in place, for the import to mark dead");
    }

    #[test]
    fn untitled_soundcloud_entries_get_titles_from_their_links() {
        let pl = parse_info(
            br#"{"_type":"playlist","title":"Soulhack","entries":[
                {"ie_key":"Soundcloud","url":"https://soundcloud.com/forss/city-ports","id":"290"},
                {"ie_key":"Soundcloud","url":"https://soundcloud.com/forss/funk-for-nerds?in=forss/sets/soulhack",
                 "id":"292","album_artist":"Forss"},
                {"ie_key":"Soundcloud","url":"https://on.soundcloud.com/AbCdE","id":"293"}]}"#,
        )
        .unwrap();
        let titles: Vec<_> = pl.items.iter().map(|i| i.title.as_str()).collect();
        assert_eq!(titles, ["City Ports", "Funk For Nerds", "https://on.soundcloud.com/AbCdE"]);
        assert_eq!(pl.items[0].uploader, None);
        assert_eq!(pl.items[1].uploader.as_deref(), Some("Forss"));
    }

    #[test]
    fn titles_from_links() {
        let t = |u: &str| title_from_link(u);
        assert_eq!(t("https://soundcloud.com/forss/city-ports/").as_deref(), Some("City Ports"));
        assert_eq!(t("https://m.soundcloud.com/a/über_track-2#t=1").as_deref(), Some("Über Track 2"));
        assert_eq!(t("https://soundcloud.com/forss/sets/soulhack"), None);
        assert_eq!(t("https://soundcloud.com/forss"), None);
        assert_eq!(t("https://www.youtube.com/watch?v=abc"), None);
        assert_eq!(t("https://api-v2.soundcloud.com/tracks/295"), None);
    }

    #[test]
    fn parses_resolved_titles() {
        let r = parse_resolved(
            "https://api-v2.soundcloud.com/tracks/295\tForss\t409.033\tJourneyman\r\n\
             https://x/1\tNA\tNA\tTab\there\n\
             https://x/2\tA\t1\tNA\n\
             garbage\n",
        );
        assert_eq!(r.len(), 2);
        assert_eq!(
            r["https://api-v2.soundcloud.com/tracks/295"],
            Resolved {
                title: "Journeyman".into(),
                uploader: Some("Forss".into()),
                duration: Some(409.033),
            }
        );
        assert_eq!(r["https://x/1"].title, "Tab\there");
        assert_eq!(r["https://x/1"].uploader, None);
    }

    fn program_and_args(cmd: &std::process::Command) -> (String, Vec<String>) {
        let s = |o: &std::ffi::OsStr| o.to_string_lossy().into_owned();
        (s(cmd.get_program()), cmd.get_args().map(s).collect())
    }

    #[test]
    fn base_command_desktop_shape() {
        let bin = PathBuf::from("bin");
        let tools = ToolPaths {
            ytdlp: Some(bin.join("yt-dlp.exe")),
            ffmpeg: Some(bin.join("ffmpeg.exe")),
            js_runtime: Some(crate::tools::JsRuntime { name: "deno".into(), path: bin.join("deno.exe") }),
            ..Default::default()
        };
        let (program, args) = program_and_args(&base_command(&tools, &NetworkOptions::default()).unwrap());
        assert_eq!(program, bin.join("yt-dlp.exe").to_string_lossy());
        assert_eq!(args[..4], ["--encoding", "utf-8", "--no-warnings", "--ignore-config"]);
        assert!(has_pair(&args, "--ffmpeg-location", &bin.to_string_lossy()));
        assert!(has_pair(&args, "--js-runtimes", &format!("deno:{}", bin.join("deno.exe").display())));

        assert!(base_command(&ToolPaths::default(), &NetworkOptions::default()).is_err());
    }

    #[test]
    fn base_command_through_launcher() {
        let lib = PathBuf::from("/data/app/lib/x86_64");
        let script = PathBuf::from("/data/user/0/app/no_backup/youtubedl-android/yt-dlp/yt-dlp");
        let bin = PathBuf::from("/data/user/0/app/files/bin");
        let tools = ToolPaths {
            ytdlp: Some(script.clone()),
            ytdlp_launcher: Some(lib.join("libpython.so")),
            ffmpeg: Some(bin.join("ffmpeg")),
            ffprobe: Some(bin.join("ffprobe")),
            js_runtime: Some(crate::tools::JsRuntime { name: "quickjs".into(), path: lib.join("libqjs.so") }),
        };
        let (program, args) = program_and_args(&base_command(&tools, &NetworkOptions::default()).unwrap());
        assert_eq!(program, lib.join("libpython.so").to_string_lossy());
        // The script comes first, then yt-dlp's own arguments.
        assert_eq!(args[0], script.to_string_lossy());
        assert_eq!(args[1..5], ["--encoding", "utf-8", "--no-warnings", "--ignore-config"]);
        assert!(has_pair(&args, "--ffmpeg-location", &bin.to_string_lossy()));
        assert!(has_pair(&args, "--js-runtimes", &format!("quickjs:{}", lib.join("libqjs.so").display())));
    }
}

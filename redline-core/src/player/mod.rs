//! Music player. An engine thread owns the audio output and the decoder; the UI sends it
//! [`Command`]s and reads a [`PlayerState`] snapshot each frame.
//!
//! Decoding is ffmpeg writing raw stereo samples to a pipe. A reader thread copies them into a
//! lock-free ring buffer that the audio callback ([`render::Renderer`]) drains. Seeking starts
//! a fresh ffmpeg at the new offset with its own ring buffer.
//!
//! Links are resolved to a stream URL with yt-dlp when they're played, never earlier: the
//! URLs expire after a few hours. The one queued next is looked up (and its URL warmed) while
//! the current track plays, so it starts without waiting on yt-dlp; if that look-up fails,
//! [`PlayerState::next_failed`] says so before the track's turn. Skipping to it while it's
//! still being looked up waits for that answer rather than running yt-dlp again.
//!
//! A link's audio is kept on disk while it's the current track ([`cache`]), so A-B loops,
//! repeat one and seeking back play from there instead of opening the stream again. Played
//! links' downloaded audio and their stream URLs are also kept between runs ([`disk`]), so a
//! song played before starts without a look-up.

pub mod ab_loop;
#[cfg(target_os = "android")]
mod aaudio;
mod cache;
pub mod decode;
mod disk;
pub mod dsp;
pub mod output;
pub mod render;

use std::collections::HashMap;
use std::io::Read;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};

pub use ab_loop::AbLoop;
use crate::Wake;
use crate::tools::ToolPaths;
use crate::tools::ytdlp::{self, NetworkOptions};
use decode::{Input, Pcm};
use output::{OpenOutput, Output};
use cache::TrackCache;
use render::{RenderMsg, Renderer, Shared, Stream};

/// What to play.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Source {
    Local(PathBuf),
    /// A page URL (YouTube, SoundCloud…), resolved to a stream at play time.
    Link(String),
}

impl Source {
    /// A name to show before the real title is known.
    pub fn label(&self) -> String {
        match self {
            Source::Local(p) => p
                .file_stem()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| p.display().to_string()),
            Source::Link(url) => url.clone(),
        }
    }
}

/// What's known about the loaded track.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TrackInfo {
    pub title: String,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub duration: Option<f64>,
    /// Image URL or file path.
    pub thumbnail: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Idle,
    Loading,
    Playing,
    Paused,
    /// Played to the end; a playlist moves on from here.
    Ended,
    Error(String),
}

/// Snapshot of the player for the UI.
#[derive(Clone, Debug)]
pub struct PlayerState {
    pub status: Status,
    pub source: Option<Source>,
    pub track: Option<TrackInfo>,
    /// Seconds into the track.
    pub position: f64,
    pub duration: Option<f64>,
    /// Waiting on the decoder or the network; the output is silent.
    pub buffering: bool,
    pub volume: f32,
    /// Counts loads, so the UI can tell one `Ended` from the next.
    pub load_id: u64,
    /// How many times a track ended and the player moved on to the `SetNext` source by
    /// itself, so the app can move its queue along.
    pub advances: u64,
    /// A-B loop markers on the current track; a new track clears them.
    pub ab_loop: AbLoop,
    /// The last `SetNext` link that failed to look up ahead of time: its URL and the error.
    pub next_failed: Option<(String, String)>,
}

impl Default for PlayerState {
    fn default() -> Self {
        Self {
            status: Status::Idle,
            source: None,
            track: None,
            position: 0.0,
            duration: None,
            buffering: false,
            volume: 1.0,
            load_id: 0,
            advances: 0,
            ab_loop: AbLoop::default(),
            next_failed: None,
        }
    }
}

impl PlayerState {
    /// A track is loaded (or loading), so the player bar shows.
    pub fn is_active(&self) -> bool {
        self.source.is_some()
    }

    pub fn is_playing(&self) -> bool {
        matches!(self.status, Status::Playing | Status::Loading)
    }
}

#[derive(Debug)]
pub enum Command {
    /// Loads `source` and starts playing it `start_at` seconds in.
    Load(Source, f64),
    Play,
    Pause,
    Toggle,
    Seek(f64),
    SetVolume(f32),
    /// 0.5 to 2; pitch follows.
    SetSpeed(f32),
    SetEq(dsp::EqSettings),
    Stop,
    /// The tools moved, e.g. after the installer ran.
    SetTools(ToolPaths),
    /// Cookies, proxy and so on for resolving links.
    SetNetwork(NetworkOptions),
    /// What to play when the current track ends. The engine moves on by itself, so a
    /// playlist keeps going however rarely the UI runs (minimized, say).
    SetNext(Option<Source>),
    /// Puts the loop's A marker at these seconds into the current track.
    SetLoopA(f64),
    /// Puts the loop's B marker here; from then on reaching B goes back to A.
    SetLoopB(f64),
    ClearLoop,
}

/// The player's saved controls.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(default)]
pub struct PlayerSettings {
    pub volume: f32,
    pub speed: f32,
    /// Go back to 1× whenever a new track loads.
    pub reset_speed: bool,
    pub eq: dsp::EqSettings,
    /// Draw the current track's waveform (off by default; analyzing a link needs a download).
    pub waveform: bool,
}

impl Default for PlayerSettings {
    fn default() -> Self {
        Self {
            volume: 0.8,
            speed: 1.0,
            reset_speed: false,
            eq: dsp::EqSettings::default(),
            waveform: false,
        }
    }
}

/// What the player needs from the app's settings to find and decode audio.
#[derive(Clone, Debug, Default)]
pub struct Env {
    pub tools: ToolPaths,
    pub network: NetworkOptions,
}

/// Where a source's audio comes from, once it's been looked at.
#[derive(Clone, Debug)]
pub struct Resolved {
    pub input: Input,
    pub info: TrackInfo,
}

/// Turns sources into audio. The real one runs ffprobe and ffmpeg; tests use a fake.
pub trait Media: Send + Sync + 'static {
    /// Works out where to read `source` from, and what it is. May block for a while.
    fn resolve(&self, env: &Env, source: &Source) -> Result<Resolved>;
    /// Starts decoding `input` from `start` seconds, as interleaved stereo `f32` at `rate`.
    fn decode(&self, env: &Env, input: &Input, start: f64, rate: u32) -> Result<Pcm>;
}

/// The real thing: ffprobe for tags, yt-dlp for links, ffmpeg for audio.
pub struct Ffmpeg;

impl Media for Ffmpeg {
    fn resolve(&self, env: &Env, source: &Source) -> Result<Resolved> {
        let tools = &env.tools;
        match source {
            Source::Link(url) => {
                if let Some(r) = disk::stored_audio(url) {
                    return Ok(r);
                }
                if let Some(r) = disk::stored_link(url, &env.network) {
                    disk::keep_audio(url, &r, &env.network);
                    return Ok(r);
                }
                let s = ytdlp::resolve_stream(tools, &env.network, url)?;
                let r = Resolved {
                    input: Input {
                        location: s.url,
                        headers: s.headers,
                    },
                    info: TrackInfo {
                        title: s.title,
                        artist: s.artist,
                        album: s.album,
                        duration: s.duration,
                        thumbnail: s.thumbnail,
                    },
                };
                disk::remember(url, &r, &env.network);
                Ok(r)
            }
            Source::Local(path) => {
                if !path.is_file() {
                    return Err(anyhow!("{} was moved or deleted", path.display()));
                }
                let probe = tools
                    .ffprobe
                    .as_deref()
                    .and_then(|p| decode::probe(p, path))
                    .unwrap_or_default();
                if tools.ffprobe.is_some() && !probe.has_audio && probe.duration.is_some() {
                    return Err(anyhow!("{} has no sound to play", source.label()));
                }
                Ok(Resolved {
                    input: Input {
                        location: path.display().to_string(),
                        headers: None,
                    },
                    info: TrackInfo {
                        title: probe.title.unwrap_or_else(|| source.label()),
                        artist: probe.artist,
                        album: probe.album,
                        duration: probe.duration,
                        thumbnail: None,
                    },
                })
            }
        }
    }

    fn decode(&self, env: &Env, input: &Input, start: f64, rate: u32) -> Result<Pcm> {
        decode::ffmpeg(&env.tools, input, start, rate)
    }
}

/// Where to read all of `source` from: a link's kept audio if it can be kept, else its stream.
/// YouTube throttles a second open-ended read of a song that's playing, so analysis reads the
/// copy the player keeps. May block while that downloads.
pub(crate) fn whole_audio(env: &Env, source: &Source) -> Result<Resolved> {
    let r = Ffmpeg.resolve(env, source)?;
    Ok(match source {
        Source::Link(url) => disk::finished_audio(url).unwrap_or(r),
        Source::Local(_) => r,
    })
}

enum Msg {
    Cmd(Command),
    Resolved(u64, Result<Resolved, String>),
    DecodeEnded(u64, Result<(), String>),
    /// A link looked up ahead of time, with the network settings it was looked up with.
    Prefetched(String, NetworkOptions, Result<Resolved, String>),
    Shutdown,
}

/// Handle to the engine thread. Dropping it stops playback.
pub struct Player {
    tx: Sender<Msg>,
    state: Arc<Mutex<PlayerState>>,
}

impl Player {
    /// Starts the engine. Nothing opens the audio device until the first load.
    pub fn spawn(tools: ToolPaths, media: Arc<dyn Media>, open_output: OpenOutput, wake: Wake) -> Self {
        let (tx, rx) = channel();
        let state = Arc::new(Mutex::new(PlayerState::default()));
        let (engine_state, engine_tx) = (state.clone(), tx.clone());
        // Built on its own thread: audio streams can't always move between threads.
        thread::Builder::new()
            .name("player".into())
            .spawn(move || {
                Engine {
                    media,
                    env: Env {
                        tools,
                        network: NetworkOptions::default(),
                    },
                    links: HashMap::new(),
                    cache: None,
                    open_output,
                    output: None,
                    render_tx: None,
                    rate: 0,
                    shared: Arc::new(Shared::default()),
                    state: engine_state,
                    wake,
                    tx: engine_tx,
                    load_id: 0,
                    current: None,
                    next_stream: 1,
                    want_play: false,
                    next: None,
                    prefetching: None,
                    in_flight: None,
                    prefetch_error: None,
                    last_wake: Instant::now(),
                    lost_at: None,
                    idle_since: None,
                    resting: false,
                }
                .run(rx)
            })
            .expect("spawn player thread");
        Self { tx, state }
    }

    /// The real player: ffmpeg into the default sound device.
    pub fn system(tools: ToolPaths, wake: Wake) -> Self {
        Self::spawn(tools, Arc::new(Ffmpeg), output::system(), wake)
    }

    pub fn send(&self, cmd: Command) {
        let _ = self.tx.send(Msg::Cmd(cmd));
    }

    pub fn state(&self) -> PlayerState {
        self.state.lock().unwrap().clone()
    }
}

impl Player {
    /// A handle for sending commands from another thread.
    pub fn remote(&self) -> PlayerRemote {
        PlayerRemote(self.tx.clone())
    }
}

/// Sends commands to the player from anywhere, e.g. the media-key callback.
#[derive(Clone)]
pub struct PlayerRemote(Sender<Msg>);

impl PlayerRemote {
    pub fn send(&self, cmd: Command) {
        let _ = self.0.send(Msg::Cmd(cmd));
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.tx.send(Msg::Shutdown);
    }
}

struct Current {
    source: Source,
    load_id: u64,
    /// A stream URL already failed with 403/410 and was looked up again.
    refreshed: bool,
    /// Times the current stream URL was refused before any audio came.
    refusals: u32,
    /// When to open the refused stream URL again, from `start_at`.
    retry_at: Option<Instant>,
    resolved: Option<Resolved>,
    /// Where to start once resolved.
    start_at: f64,
    /// Loaded while its look-up ahead of time was running, so it waits for that answer
    /// instead of starting yt-dlp a second time.
    awaits_prefetch: bool,
    stream: Option<ActiveStream>,
}

struct ActiveStream {
    id: u64,
    /// Source seconds where this stream begins.
    start: f64,
    stop: Arc<AtomicBool>,
    kill: Arc<dyn Fn() + Send + Sync>,
}

struct Engine {
    media: Arc<dyn Media>,
    env: Env,
    /// Resolved links and when, so replays and seeks skip yt-dlp.
    links: HashMap<String, (Resolved, Instant)>,
    /// The current link's decoded audio, until another track loads.
    cache: Option<TrackCache>,
    open_output: OpenOutput,
    output: Option<Box<dyn Output>>,
    render_tx: Option<rtrb::Producer<RenderMsg>>,
    rate: u32,
    shared: Arc<Shared>,
    state: Arc<Mutex<PlayerState>>,
    wake: Wake,
    tx: Sender<Msg>,
    load_id: u64,
    current: Option<Current>,
    next_stream: u64,
    /// The user wants sound (as opposed to paused).
    want_play: bool,
    /// Plays after the current track ends.
    next: Option<Source>,
    /// The next link being looked up ahead of time. Kept after a failure so it isn't tried
    /// over and over; playing it shows the error.
    prefetching: Option<String>,
    /// The link a look-up ahead of time is running for right now, and its network settings.
    in_flight: Option<(String, NetworkOptions)>,
    /// The link whose look-up ahead of time failed, and the error.
    prefetch_error: Option<(String, String)>,
    last_wake: Instant,
    /// While the output device is gone: when to try opening it again.
    lost_at: Option<Instant>,
    /// Since when there's been nothing to play, and whether the output rests because of it.
    idle_since: Option<Instant>,
    resting: bool,
}

/// How long nothing plays before the output rests: enough for the fade-out, and for a paused
/// seek's messages to reach the renderer.
const REST_AFTER: Duration = Duration::from_millis(500);

/// How often the UI is woken while the position moves.
const WAKE_EVERY: Duration = Duration::from_millis(100);

/// How long a resolved stream URL is reused. YouTube's last about six hours; stay well
/// inside that, since a stale one costs a failed request before the refresh.
const LINK_TTL: Duration = Duration::from_secs(60 * 60);

/// A fresh YouTube stream URL often answers 403 for its first few seconds, then works
/// (seen with browser cookies). Looking it up again just gets another cold URL, so a
/// refusal before any audio waits and tries the same URL again, this many times.
const MAX_REFUSALS: u32 = 8;
const REFUSAL_WAIT: Duration = Duration::from_secs(1);

/// Whether a decoder error means the stream URL went stale.
fn is_expired(err: &str) -> bool {
    let e = err.to_lowercase();
    ["403", "410"].iter().any(|code| e.contains(code)) && (e.contains("http") || e.contains("server returned"))
}

/// Opens a fresh stream URL and reads a little, again after each refusal, until audio comes
/// or it was refused [`MAX_REFUSALS`] times. Playing it afterwards starts straight away.
fn warm(media: &dyn Media, env: &Env, input: &Input, rate: u32) {
    for _ in 0..MAX_REFUSALS {
        let Ok(mut pcm) = media.decode(env, input, 0.0, rate) else { return };
        let got_audio = pcm.reader.read(&mut [0u8; 4096]).is_ok_and(|n| n > 0);
        (pcm.kill)();
        let result = (pcm.finish)();
        match result {
            Err(e) if !got_audio && is_expired(&format!("{e:#}")) => thread::sleep(REFUSAL_WAIT),
            _ => return,
        }
    }
}

impl Engine {
    fn run(&mut self, rx: Receiver<Msg>) {
        loop {
            let tick = if self.current.is_some() {
                Duration::from_millis(25)
            } else {
                Duration::from_millis(500)
            };
            let changed = match rx.recv_timeout(tick) {
                Ok(Msg::Shutdown) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(msg) => {
                    self.handle(msg);
                    true
                }
                Err(RecvTimeoutError::Timeout) => false,
            };
            let changed = self.poll() || changed;
            let moving = self.state.lock().unwrap().status == Status::Playing;
            if changed || moving && self.last_wake.elapsed() >= WAKE_EVERY {
                self.last_wake = Instant::now();
                (self.wake)();
            }
        }
        self.stop_stream();
    }

    fn set_state(&self, f: impl FnOnce(&mut PlayerState)) {
        f(&mut self.state.lock().unwrap());
    }

    fn status(&self) -> Status {
        self.state.lock().unwrap().status.clone()
    }

    fn handle(&mut self, msg: Msg) {
        match msg {
            Msg::Cmd(cmd) => self.command(cmd),
            Msg::Resolved(load_id, result) => {
                let Some(cur) = self.current.as_mut().filter(|c| c.load_id == load_id) else {
                    return;
                };
                match result {
                    Ok(r) => {
                        let start = cur.start_at;
                        let info = r.info.clone();
                        if let Source::Link(url) = &cur.source {
                            self.links.insert(url.clone(), (r.clone(), Instant::now()));
                        }
                        cur.resolved = Some(r);
                        self.set_state(|s| {
                            s.duration = info.duration;
                            s.track = Some(info);
                        });
                        self.start_stream(start);
                    }
                    // A link's error already has friendly_error's hint (resolve_stream adds
                    // it); adding it here too printed some hints twice.
                    Err(e) => self.fail(e),
                }
            }
            Msg::DecodeEnded(id, result) => {
                let current = self
                    .current
                    .as_ref()
                    .and_then(|c| c.stream.as_ref())
                    .is_some_and(|s| s.id == id);
                if current && self.cache.as_ref().is_some_and(TrackCache::is_broken) {
                    // Carry on straight from the stream (track_cache won't hand it out again).
                    let pos = self.state.lock().unwrap().position;
                    self.start_stream(pos);
                } else if let (true, Err(e)) = (current, result)
                    && !self.retry_refused(id, &e)
                    && !self.refresh_link(&e)
                {
                    self.fail(e);
                }
            }
            Msg::Prefetched(url, network, result) => {
                if self.prefetching.as_ref() == Some(&url) && result.is_ok() {
                    self.prefetching = None;
                }
                if self.in_flight.as_ref().is_some_and(|(u, _)| *u == url) {
                    self.in_flight = None;
                }
                // Skipped to while it was being looked up: this is its answer.
                if let Some(cur) = self
                    .current
                    .as_mut()
                    .filter(|c| c.awaits_prefetch && c.source == Source::Link(url.clone()))
                {
                    cur.awaits_prefetch = false;
                    let (source, load_id) = (cur.source.clone(), cur.load_id);
                    if network == self.env.network {
                        self.handle(Msg::Resolved(load_id, result));
                    } else {
                        self.resolve(source, load_id);
                    }
                    return;
                }
                // The queue or the cookies may have changed while it was looked up.
                let wanted = self.next.as_ref() == Some(&Source::Link(url.clone())) && network == self.env.network;
                match (wanted, result) {
                    (true, Ok(r)) => {
                        self.links.insert(url, (r, Instant::now()));
                    }
                    // Told now, so the app can mark the track before its turn comes.
                    (true, Err(e)) => {
                        self.set_state(|s| s.next_failed = Some((url.clone(), e.clone())));
                        self.prefetch_error = Some((url, e));
                    }
                    _ => {}
                }
            }
            Msg::Shutdown => {}
        }
    }

    fn command(&mut self, cmd: Command) {
        match cmd {
            Command::Load(source, start_at) => {
                // A new pick; the app says what follows it.
                self.next = None;
                self.set_state(|s| s.ab_loop.clear());
                self.load(source, start_at.max(0.0))
            }
            Command::Play => self.play(),
            Command::Pause => self.pause(),
            Command::Toggle => {
                if self.want_play && self.status() != Status::Ended {
                    self.pause();
                } else {
                    self.play();
                }
            }
            Command::Seek(secs) => {
                let secs = self.state.lock().unwrap().ab_loop.hold(secs);
                self.seek(secs)
            }
            Command::SetVolume(v) => {
                let v = v.clamp(0.0, 1.0);
                self.shared.volume.set(v);
                self.set_state(|s| s.volume = v);
            }
            Command::SetSpeed(speed) => self.shared.speed.set(speed.clamp(dsp::MIN_SPEED, dsp::MAX_SPEED)),
            Command::SetEq(eq) => self.shared.set_eq(&eq),
            Command::Stop => {
                self.stop_stream();
                self.current = None;
                self.cache = None;
                self.next = None;
                self.want_play = false;
                self.shared.playing.store(false, Ordering::Relaxed);
                self.set_state(|s| {
                    s.status = Status::Idle;
                    s.source = None;
                    s.track = None;
                    s.position = 0.0;
                    s.duration = None;
                    s.buffering = false;
                    s.ab_loop.clear();
                });
            }
            Command::SetNext(next) => self.next = next,
            Command::SetLoopA(secs) => {
                if self.current.is_some() {
                    self.set_state(|s| s.ab_loop.set_a(secs));
                }
            }
            Command::SetLoopB(secs) => {
                if self.current.is_some() {
                    self.set_state(|s| {
                        s.ab_loop.set_b(secs, s.duration);
                    });
                }
            }
            Command::ClearLoop => self.set_state(|s| s.ab_loop.clear()),
            Command::SetTools(tools) => self.env.tools = tools,
            Command::SetNetwork(network) => {
                // Different cookies or proxy can resolve differently.
                if network != self.env.network {
                    self.links.clear();
                }
                self.env.network = network;
            }
        }
    }

    fn load(&mut self, source: Source, start_at: f64) {
        self.stop_stream();
        // Another track: its audio won't be needed again. The same one (repeat one) keeps it.
        if self.cache.as_ref().is_some_and(|c| c.source != source) {
            self.cache = None;
        }
        self.load_id += 1;
        let load_id = self.load_id;
        self.want_play = true;
        self.shared.playing.store(true, Ordering::Relaxed);
        self.set_state(|s| {
            s.status = Status::Loading;
            s.source = Some(source.clone());
            s.track = Some(TrackInfo {
                title: source.label(),
                ..Default::default()
            });
            s.position = start_at;
            s.duration = None;
            s.buffering = false;
            s.load_id = load_id;
        });
        self.current = Some(Current {
            source: source.clone(),
            load_id,
            refreshed: false,
            refusals: 0,
            retry_at: None,
            resolved: None,
            start_at,
            awaits_prefetch: false,
            stream: None,
        });
        // A link whose look-up ahead of time already failed for good (it's gone, or private)
        // fails now with that, rather than after asking yt-dlp again. Once: playing it again
        // asks.
        if let Source::Link(url) = &source
            && let Some((_, e)) = self
                .prefetch_error
                .take_if(|(u, e)| u == url && crate::linkcheck::status_for_ytdlp_error(e) != crate::linkcheck::LinkStatus::Unknown)
        {
            self.fail(e);
            return;
        }
        let cached = match &source {
            Source::Link(url) => self.cached(url),
            Source::Local(_) => None,
        };
        let in_flight = match &source {
            Source::Link(url) => self.in_flight.as_ref().is_some_and(|(u, n)| u == url && *n == self.env.network),
            Source::Local(_) => false,
        };
        match cached {
            Some(r) => self.handle(Msg::Resolved(load_id, Ok(r))),
            // Its look-up ahead of time answers when it's done (Msg::Prefetched).
            None if in_flight => {
                if let Some(cur) = self.current.as_mut() {
                    cur.awaits_prefetch = true;
                }
            }
            None => self.resolve(source, load_id),
        }
    }

    fn cached(&self, url: &str) -> Option<Resolved> {
        // Kept past its time while its audio is: a stale URL only matters if more of the
        // track needs decoding, and an expired one gets looked up again then (refresh_link).
        let kept = self.cache.as_ref().is_some_and(|c| c.source == Source::Link(url.to_owned()));
        self.links
            .get(url)
            .filter(|(_, at)| kept || at.elapsed() < LINK_TTL)
            .map(|(r, _)| r.clone())
    }

    /// While a track plays, looks the next link up on a worker and opens its stream URL until
    /// it stops refusing, so the next track skips yt-dlp and YouTube's cold-URL wait.
    fn prefetch(&mut self) {
        let Some(Source::Link(url)) = &self.next else { return };
        if self.prefetching.as_ref() == Some(url) || self.cached(url).is_some() {
            return;
        }
        self.prefetching = Some(url.clone());
        self.in_flight = Some((url.clone(), self.env.network.clone()));
        let (media, env, tx, rate) = (self.media.clone(), self.env.clone(), self.tx.clone(), self.rate);
        let (url, source) = (url.clone(), Source::Link(url.clone()));
        thread::spawn(move || {
            let result = media.resolve(&env, &source).map_err(|e| format!("{e:#}"));
            let input = result.as_ref().ok().map(|r| r.input.clone());
            // Handed over before the warming, so skipping to it now needn't wait for that.
            let _ = tx.send(Msg::Prefetched(url, env.network.clone(), result));
            if let Some(input) = input {
                warm(media.as_ref(), &env, &input, rate);
            }
        });
    }

    /// Looks `source` up on a worker; the answer comes back as `Msg::Resolved`.
    fn resolve(&self, source: Source, load_id: u64) {
        let media = self.media.clone();
        let env = self.env.clone();
        let tx = self.tx.clone();
        thread::spawn(move || {
            let result = media.resolve(&env, &source).map_err(|e| format!("{e:#}"));
            let _ = tx.send(Msg::Resolved(load_id, result));
        });
    }

    /// When a link's stream URL is refused before giving any audio, opens it again shortly
    /// from the same spot. Returns false if this isn't that case or it was refused too often.
    fn retry_refused(&mut self, id: u64, err: &str) -> bool {
        let got_audio = self.shared.ready_id.load(Ordering::Relaxed) >= id;
        let Some(cur) = self.current.as_mut() else { return false };
        if !matches!(cur.source, Source::Link(_)) || got_audio || !is_expired(err) || cur.refusals >= MAX_REFUSALS {
            return false;
        }
        cur.refusals += 1;
        cur.start_at = cur.stream.as_ref().map_or(cur.start_at, |s| s.start);
        cur.retry_at = Some(Instant::now() + REFUSAL_WAIT);
        self.stop_stream();
        self.set_state(|s| s.buffering = true);
        true
    }

    /// After a link's stream URL expires mid-play, looks it up again once and carries on
    /// from the same spot. Returns false if this isn't that case.
    fn refresh_link(&mut self, err: &str) -> bool {
        let pos = self.state.lock().unwrap().position;
        let Some(cur) = self.current.as_mut() else { return false };
        let Source::Link(url) = &cur.source else { return false };
        if cur.refreshed || !is_expired(err) {
            return false;
        }
        self.links.remove(url);
        cur.refreshed = true;
        cur.awaits_prefetch = false;
        cur.refusals = 0;
        cur.resolved = None;
        cur.start_at = pos;
        let (source, load_id) = (cur.source.clone(), cur.load_id);
        self.stop_stream();
        self.resolve(source, load_id);
        true
    }

    fn play(&mut self) {
        match self.status() {
            Status::Idle => return,
            Status::Ended => {
                self.want_play = true;
                self.shared.playing.store(true, Ordering::Relaxed);
                self.seek(0.0);
                self.set_state(|s| s.status = Status::Playing);
                return;
            }
            Status::Error(_) => {
                // Try again from where it stopped.
                if let Some(cur) = &self.current {
                    let (source, at) = (cur.source.clone(), self.state.lock().unwrap().position);
                    self.load(source, at);
                }
                return;
            }
            Status::Paused => self.set_state(|s| s.status = Status::Playing),
            Status::Loading | Status::Playing => {}
        }
        self.want_play = true;
        self.shared.playing.store(true, Ordering::Relaxed);
    }

    fn pause(&mut self) {
        self.want_play = false;
        self.shared.playing.store(false, Ordering::Relaxed);
        if self.status() == Status::Playing {
            self.set_state(|s| s.status = Status::Paused);
        }
    }

    fn seek(&mut self, secs: f64) {
        let Some(cur) = self.current.as_mut() else { return };
        let duration = cur.resolved.as_ref().and_then(|r| r.info.duration);
        let secs = duration.map_or(secs, |d| secs.min(d)).max(0.0);
        if cur.resolved.is_none() {
            cur.start_at = secs;
            self.set_state(|s| s.position = secs);
            return;
        }
        self.set_state(|s| s.position = secs);
        if self.status() == Status::Ended {
            let status = if self.want_play { Status::Playing } else { Status::Paused };
            self.set_state(|s| s.status = status);
        }
        self.start_stream(secs);
    }

    /// Stops the current decoder and silences the output.
    fn stop_stream(&mut self) {
        if let Some(s) = self.current.as_mut().and_then(|c| c.stream.take()) {
            s.stop.store(true, Ordering::Relaxed);
            // Killing a process tree on Windows takes a moment; don't hold up the next stream.
            let kill = s.kill.clone();
            thread::spawn(move || kill());
        }
        if let Some(tx) = &mut self.render_tx {
            let _ = tx.push(RenderMsg::Clear);
        }
    }

    fn ensure_output(&mut self) -> Result<()> {
        if self.output.is_some() {
            return Ok(());
        }
        let mut out = (self.open_output)()?;
        let rate = out.sample_rate();
        let (tx, renderer) = Renderer::new(self.shared.clone(), rate);
        out.start(renderer)?;
        self.rate = rate;
        self.render_tx = Some(tx);
        self.output = Some(out);
        self.resting = false;
        Ok(())
    }

    /// Lets the output rest once nothing has played for a moment, and wakes it to play.
    fn rest_output(&mut self) {
        if matches!(self.status(), Status::Loading | Status::Playing) {
            self.wake_output();
        } else if !self.resting
            && self.idle_since.get_or_insert_with(Instant::now).elapsed() >= REST_AFTER
            && let Some(out) = &mut self.output
        {
            out.rest();
            self.resting = true;
        }
    }

    fn wake_output(&mut self) {
        self.idle_since = None;
        if std::mem::take(&mut self.resting)
            && let Some(out) = &mut self.output
        {
            out.resume();
        }
    }

    /// Starts decoding the current track from `pos` seconds.
    fn start_stream(&mut self, pos: f64) {
        // Also for a seek while paused: only a running output takes the new stream.
        self.wake_output();
        self.stop_stream();
        if let Some(cur) = self.current.as_mut() {
            cur.retry_at = None;
        }
        if let Err(e) = self.ensure_output() {
            self.fail(format!("{e:#}"));
            return;
        }
        let Some(input) = self
            .current
            .as_ref()
            .and_then(|c| c.resolved.as_ref())
            .map(|r| r.input.clone())
        else {
            return;
        };
        let (media, env, rate) = (self.media.clone(), self.env.clone(), self.rate);
        let pcm = match self.track_cache() {
            Some(cache) => Ok(cache.reader(pos, Arc::new(move |start| media.decode(&env, &input, start, rate)))),
            None => self.media.decode(&self.env, &input, pos, self.rate),
        };
        let pcm = match pcm {
            Ok(p) => p,
            Err(e) => {
                self.fail(format!("{e:#}"));
                return;
            }
        };
        let id = self.next_stream;
        self.next_stream += 1;
        let (producer, consumer) = render::stream_buffer(self.rate);
        let eof = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        if let Some(tx) = &mut self.render_tx {
            let _ = tx.push(RenderMsg::Play(Stream {
                id,
                pcm: consumer,
                eof: eof.clone(),
            }));
        }
        let Pcm { reader, kill, finish } = pcm;
        let tx = self.tx.clone();
        let stop_reader = stop.clone();
        thread::spawn(move || {
            let pumped = decode::pump(reader, producer, &stop_reader, &eof);
            let result = finish()
                .and_then(|()| pumped.map_err(Into::into))
                .map_err(|e| format!("{e:#}"));
            // A stopped stream's errors (the kill) don't matter.
            if !stop_reader.load(Ordering::Relaxed) {
                let _ = tx.send(Msg::DecodeEnded(id, result));
            }
        });
        if let Some(cur) = self.current.as_mut() {
            cur.stream = Some(ActiveStream {
                id,
                start: pos,
                stop,
                kill: Arc::from(kill),
            });
        }
    }

    /// The cache for the current track, made if it's a link of a known, not too long
    /// duration (a live stream has none).
    fn track_cache(&mut self) -> Option<&TrackCache> {
        let cur = self.current.as_ref()?;
        let fits = self.cache.as_ref().is_some_and(|c| c.source == cur.source && c.rate == self.rate);
        if !fits {
            let duration = cur.resolved.as_ref().and_then(|r| r.info.duration);
            let wanted = matches!(cur.source, Source::Link(_)) && duration.is_some_and(|d| d <= cache::MAX_SECS);
            self.cache = None;
            if wanted {
                self.cache = TrackCache::new(cur.source.clone(), self.rate, &crate::tools::temp_dir());
            }
        }
        // One that couldn't be written to (a full disk) stays, so this track streams
        // directly from then on rather than trying a new file each time.
        self.cache.as_ref().filter(|c| !c.is_broken())
    }

    fn fail(&mut self, msg: String) {
        self.stop_stream();
        if let Some(cur) = self.current.as_mut() {
            cur.stream = None;
        }
        self.set_state(|s| {
            s.status = Status::Error(msg);
            s.buffering = false;
        });
    }

    /// Reads the audio callback's progress into the snapshot. Returns true if the status
    /// or buffering changed.
    fn poll(&mut self) -> bool {
        self.check_output();
        self.rest_output();
        if let Some(cur) = &self.current
            && cur.retry_at.is_some_and(|at| Instant::now() >= at)
        {
            self.start_stream(cur.start_at);
        }
        let Some(stream) = self.current.as_ref().and_then(|c| c.stream.as_ref()) else {
            return false;
        };
        let (id, start) = (stream.id, stream.start);
        let sh = &self.shared;
        let playing_this = sh.stream_id.load(Ordering::Relaxed) == id;
        let frames = if playing_this { sh.frames.load(Ordering::Relaxed) } else { 0 };
        let ready = sh.ready_id.load(Ordering::Relaxed) >= id;
        let drained = sh.drained_id.load(Ordering::Relaxed) >= id;
        let underrun = playing_this && sh.underrun.load(Ordering::Relaxed);
        let rate = self.rate.max(1) as f64;
        let lost = self.lost_at.is_some();
        let want_play = self.want_play;

        let mut st = self.state.lock().unwrap();
        let before = (st.status.clone(), st.buffering);
        let duration = st.duration;
        st.position = duration.map_or(start + frames as f64 / rate, |d| (start + frames as f64 / rate).min(d));
        if st.status == Status::Loading && ready {
            st.status = if want_play { Status::Playing } else { Status::Paused };
        }
        // Reaching B (or the end, when B is there) goes back to A instead of on.
        let loop_to = match st.ab_loop.wrap(st.position) {
            Some(a) if st.status == Status::Playing => Some(a),
            _ if drained && st.status == Status::Playing && st.ab_loop.is_active() => st.ab_loop.a,
            _ => None,
        };
        if let Some(a) = loop_to {
            drop(st);
            self.seek(a);
            return true;
        }
        if drained && st.status == Status::Playing {
            st.status = Status::Ended;
            if let Some(d) = duration {
                st.position = d;
            }
        }
        st.buffering = lost || st.status == Status::Loading || st.status == Status::Playing && (underrun || !ready);
        let changed = before != (st.status.clone(), st.buffering);
        drop(st);
        if self.status() == Status::Playing {
            self.prefetch();
        }
        if changed && self.status() == Status::Ended {
            match self.next.take() {
                Some(next) => {
                    self.set_state(|s| s.ab_loop.clear());
                    self.load(next, 0.0);
                    self.set_state(|s| s.advances += 1);
                }
                None => self.shared.playing.store(false, Ordering::Relaxed),
            }
        }
        changed
    }

    /// Reopens the default device after the current one goes away, and picks up where the
    /// track was.
    fn check_output(&mut self) {
        if self.output.as_ref().is_some_and(|o| o.lost()) {
            self.output = None;
            self.render_tx = None;
            self.lost_at = Some(Instant::now());
        }
        let Some(retry_at) = self.lost_at else { return };
        if Instant::now() < retry_at {
            return;
        }
        if self.ensure_output().is_err() {
            self.lost_at = Some(Instant::now() + Duration::from_secs(1));
            return;
        }
        self.lost_at = None;
        let pos = self.state.lock().unwrap().position;
        let has_stream = self.current.as_ref().is_some_and(|c| c.stream.is_some());
        if has_stream && self.status() != Status::Ended {
            self.start_stream(pos);
        }
    }
}

#[cfg(test)]
mod e2e;
#[cfg(test)]
mod tests;

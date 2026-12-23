//! Waveform peaks for the current track, made with ffmpeg and cached on disk.
//!
//! A track is analyzed once: the peaks go to waveforms/<hash>.json under Redline's data
//! folder. A downloaded/local copy is read directly; a link is read from the copy the player
//! keeps of it, or from its audio stream when it can't be kept (a long mix, a rate limit).

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::history::History;
use crate::library::{self, Track};
use crate::player::{self, Source};
use crate::settings;
use crate::tools::ytdlp::NetworkOptions;
use crate::tools::ToolPaths;

/// Bars to cache. Drawing maps them onto whatever width the UI has.
const BINS: usize = 1000;
/// Mono 8 kHz is plenty to see the shape and keeps ffmpeg's output small.
const SAMPLE_RATE: u32 = 8000;
/// Bump when the analysis changes so old cached peaks are redone (3: streams cut short were
/// cached as if whole).
const CACHE_VERSION: u32 = 3;
/// RMS is averaged over this many neighbouring bins (~half a second) so the strip shows
/// sections rather than individual drum hits.
const SMOOTH_BINS: usize = 3;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Waveform {
    pub peaks: Vec<f32>,
    pub duration: Option<f64>,
}

#[derive(Serialize, Deserialize)]
struct Cached {
    #[serde(default)]
    version: u32,
    key: String,
    peaks: Vec<f32>,
    duration: Option<f64>,
}

/// The source a track will play from, and the key that tells one analysis of it from another.
pub fn source_and_key(track: &Track, history: &History) -> (Source, String) {
    let source = library::playable_source(track, history);
    let key = match &source {
        Source::Local(p) => {
            let meta = std::fs::metadata(p).ok();
            format!(
                "file:{}|{}|{}",
                p.display(),
                meta.as_ref().map_or(0, |m| m.len()),
                meta.and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_secs()),
            )
        }
        Source::Link(url) => format!("link:{url}|{}", track.duration.unwrap_or(0.0)),
    };
    (source, key)
}

pub fn for_track(
    tools: &ToolPaths,
    net: &NetworkOptions,
    track: &Track,
    history: &History,
) -> Result<Waveform> {
    let (source, key) = source_and_key(track, history);
    for_source(tools, net, &source, &key, track.duration)
}

/// Peaks for the source, from the cache or by decoding it now.
pub fn for_source(
    tools: &ToolPaths,
    net: &NetworkOptions,
    source: &Source,
    key: &str,
    duration: Option<f64>,
) -> Result<Waveform> {
    let cache = cache_path(key);
    if let Some(cached) = read_cache(&cache, key) {
        return Ok(cached);
    }
    let ffmpeg = tools.ffmpeg.as_ref().context("Waveforms need ffmpeg.")?;
    let (input, headers, expected) = match source {
        Source::Local(p) => {
            if !p.is_file() {
                bail!("The file for this track is gone.");
            }
            (p.to_string_lossy().into_owned(), None, None)
        }
        Source::Link(_) => {
            let env = player::Env { tools: tools.clone(), network: net.clone() };
            let r = player::whole_audio(&env, source)?;
            (r.input.location, r.input.headers, r.info.duration)
        }
    };

    // The same environment as Redline's other ffmpeg runs (Android needs its libraries).
    let mut cmd = crate::tools::command(ffmpeg);
    cmd.args(["-v", "error", "-nostdin"]);
    if let Some(headers) = headers.as_deref() {
        cmd.args(["-headers", headers]);
    }
    if input.starts_with("http") {
        cmd.args(["-reconnect", "1", "-reconnect_streamed", "1", "-reconnect_delay_max", "5"]);
    }
    cmd.args(["-i", &input, "-vn", "-ac", "1", "-ar", "8000", "-f", "s16le", "pipe:1"]);
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().context("couldn't start ffmpeg")?;
    let mut pcm = Vec::new();
    child
        .stdout
        .take()
        .context("ffmpeg has no output")?
        .read_to_end(&mut pcm)
        .context("couldn't read ffmpeg's output")?;
    let out = child.wait_with_output().context("ffmpeg didn't finish")?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        bail!("Couldn't read the waveform: {}", err.lines().next().unwrap_or("ffmpeg failed"));
    }
    // ffmpeg calls a stream that was cut off a success.
    if cut_short(&pcm, expected) {
        bail!("The track's audio stopped early.");
    }
    let peaks = peaks_from_pcm(&pcm, BINS);
    if peaks.is_empty() {
        bail!("That track has no audio to show.");
    }
    let decoded = if pcm.len() >= 2 {
        Some(pcm.len() as f64 / 2.0 / SAMPLE_RATE as f64)
    } else {
        duration
    };
    let wave = Waveform { peaks, duration: decoded };
    write_cache(&cache, key, &wave);
    Ok(wave)
}

/// Whether decoded audio is clearly shorter than the track (stated lengths are a bit off).
fn cut_short(pcm: &[u8], expected: Option<f64>) -> bool {
    let secs = pcm.len() as f64 / 2.0 / SAMPLE_RATE as f64;
    expected.is_some_and(|d| secs < d * 0.95 - 1.0)
}

/// A short-term RMS envelope, gently smoothed and stretched between its 2nd and 98th
/// percentiles.
///
/// Peak-per-bucket looks right in theory but flattens almost every modern master: a bucket
/// of a few hundred milliseconds nearly always contains one full-scale transient, so every
/// bar normalizes to the top. RMS tracks how loud a section actually is, which is the shape
/// people read in a waveform. The percentile stretch keeps quiet intros and breakdowns
/// visible without letting one stray loud bucket squash everything else; the top and bottom
/// 2% are the only parts that sit at full height or on the baseline.
pub fn peaks_from_pcm(pcm: &[u8], bins: usize) -> Vec<f32> {
    let samples: Vec<i16> = pcm
        .chunks_exact(2)
        .map(|c| i16::from_le_bytes([c[0], c[1]]))
        .collect();
    if samples.is_empty() || bins == 0 {
        return Vec::new();
    }
    let bins = bins.min(samples.len());
    let mut energy = vec![0.0f64; bins];
    let mut counts = vec![0usize; bins];
    for (i, sample) in samples.iter().enumerate() {
        let bin = i * bins / samples.len();
        let v = *sample as f64 / i16::MAX as f64;
        energy[bin] += v * v;
        counts[bin] += 1;
    }
    let rms: Vec<f32> = energy
        .iter()
        .zip(&counts)
        .map(|(e, n)| if *n == 0 { 0.0 } else { (e / *n as f64).sqrt() as f32 })
        .collect();

    // ~0.5 s at BINS over a typical song: wide enough to show sections, narrow enough to
    // keep a drop or a stop where it is.
    let mut smooth = vec![0.0f32; bins];
    for (i, value) in smooth.iter_mut().enumerate() {
        let from = i.saturating_sub(SMOOTH_BINS / 2);
        let to = (i + SMOOTH_BINS / 2 + 1).min(bins);
        *value = rms[from..to].iter().sum::<f32>() / (to - from) as f32;
    }

    let mut sorted = smooth.clone();
    sorted.sort_by(f32::total_cmp);
    let lo = percentile(&sorted, 0.02);
    let hi = percentile(&sorted, 0.98);
    if hi <= lo + 0.02 {
        // A flat or near-flat track: show its level rather than amplifying the noise.
        return smooth
            .iter()
            .map(|v| if hi > 0.0 { (v / hi).clamp(0.0, 1.0) } else { 0.0 })
            .collect();
    }
    smooth
        .iter()
        .map(|v| ((v - lo) / (hi - lo)).clamp(0.0, 1.0))
        .collect()
}

fn percentile(sorted: &[f32], p: f32) -> f32 {
    if sorted.is_empty() {
        return 0.0;
    }
    let index = (p * (sorted.len() - 1) as f32).round() as usize;
    sorted[index.min(sorted.len() - 1)]
}

fn hash(text: &str) -> String {
    let mut h = 0xcbf29ce484222325u64;
    for b in text.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

fn cache_path(key: &str) -> PathBuf {
    settings::data_dir().join("waveforms").join(format!("{}.json", hash(key)))
}

fn read_cache(path: &Path, key: &str) -> Option<Waveform> {
    let text = std::fs::read_to_string(path).ok()?;
    let cached: Cached = serde_json::from_str(&text).ok()?;
    if !cache_hit(&cached, key) {
        return None;
    }
    Some(Waveform { peaks: cached.peaks, duration: cached.duration })
}

/// Old caches have no version and must not be shown with the new maths.
fn cache_hit(cached: &Cached, key: &str) -> bool {
    cached.version == CACHE_VERSION && cached.key == key && !cached.peaks.is_empty()
}

fn write_cache(path: &Path, key: &str, wave: &Waveform) {
    let cached
 = Cached {
        version: CACHE_VERSION,
        key: key.to_owned(),
        peaks: wave.peaks.clone(),
        duration: wave.duration,
    };
    if let Ok(json) = serde_json::to_string(&cached) {
        let _ = crate::write_atomic(path, json.as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pcm(amplitude: impl Fn(usize) -> f32, samples: usize) -> Vec<u8> {
        (0..samples)
            .flat_map(|i| ((amplitude(i) * i16::MAX as f32) as i16).to_le_bytes())
            .collect()
    }

    #[test]
    fn quiet_and_loud_sections_keep_their_shape() {
        // Half at a tenth of full scale, half near full scale. Peak-per-bucket would put both
        // halves near the top; the envelope has to leave the quiet half near the baseline.
        let pcm = pcm(|i| if i < 10_000 { 0.1 } else { 0.9 }, 20_000);
        let peaks = peaks_from_pcm(&pcm, 100);
        assert_eq!(peaks.len(), 100);
        assert!(peaks[10] < 0.05, "quiet half was {}", peaks[10]);
        assert!(peaks[90] > 0.95, "loud half was {}", peaks[90]);
        assert!(peaks[45] < peaks[55], "the boundary should climb");
    }

    #[test]
    fn a_steady_tone_is_still_a_solid_bar() {
        let pcm = pcm(|_| 0.25, 8_000);
        let peaks = peaks_from_pcm(&pcm, 50);
        assert!(peaks.iter().all(|p| (p - 1.0).abs() < 0.001));
    }

    #[test]
    fn silence_is_flat() {
        let pcm = pcm(|_| 0.0, 8_000);
        let peaks = peaks_from_pcm(&pcm, 50);
        assert!(peaks.iter().all(|p| *p == 0.0));
    }

    #[test]
    fn empty_audio_has_no_peaks() {
        assert!(peaks_from_pcm(&[], 10).is_empty());
    }

    #[test]
    fn a_stream_that_stopped_early_is_noticed() {
        let forty_secs = vec![0u8; 40 * 2 * SAMPLE_RATE as usize];
        assert!(cut_short(&forty_secs, Some(120.0)));
        assert!(!cut_short(&forty_secs, Some(40.9)));
        assert!(!cut_short(&forty_secs, None));
    }

    /// A link's waveform covers the whole song and comes quickly, also while the song plays.
    #[test]
    #[ignore = "network"]
    fn live_link_waveform() {
        let tools = crate::tools::e2e::ensure_tools();
        let source = Source::Link("https://www.youtube.com/watch?v=OPf0YbXqDm0".into());
        let key = format!("test:{}", std::process::id());
        let start = std::time::Instant::now();
        let wave = for_source(&tools, &NetworkOptions::default(), &source, &key, None);
        let _ = std::fs::remove_file(cache_path(&key));
        let wave = wave.unwrap();
        println!("{:?} s in {:?}", wave.duration, start.elapsed());
        assert_eq!(wave.peaks.len(), BINS);
        assert!((wave.duration.unwrap() - 270.0).abs() < 5.0, "{:?}", wave.duration);
        assert!(start.elapsed().as_secs() < 20);
    }

    #[test]
    fn an_unversioned_cache_is_ignored() {
        let old: Cached =
            serde_json::from_str(r#"{"key":"k","peaks":[0.5],"duration":1.0}"#).unwrap();
        assert!(!cache_hit(&old, "k"));
        let new = Cached {
            version: CACHE_VERSION,
            key: "k".into(),
            peaks: vec![0.5],
            duration: Some(1.0),
        };
        assert!(cache_hit(&new, "k"));
        assert!(!cache_hit(&new, "other"));
    }
}

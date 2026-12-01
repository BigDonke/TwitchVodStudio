//! Builds VOD playlist URLs straight from the CDN folder in `seekPreviewsURL`.
//! This is what makes sub-only VODs work without a token.
//!
//! Ported from TwitchNoSub by besuper (https://github.com/besuper/TwitchNoSub, Apache-2.0)
//! and rewritten in Rust.

use anyhow::{anyhow, bail, Context, Result};
use chrono::Utc;
use futures::future::join_all;
use url::Url;

use crate::gql::{BroadcastType, VideoInfo};

/// Quality folders on the CDN, best first. Which ones exist differs per VOD.
pub const QUALITY_FOLDERS: &[(&str, &str)] = &[
    ("chunked", "Source"),
    ("1440p60", "1440p60"),
    ("1080p60", "1080p60"),
    ("1080p30", "1080p30"),
    ("720p60", "720p60"),
    ("720p30", "720p30"),
    ("480p30", "480p30"),
    ("360p30", "360p30"),
    ("160p30", "160p30"),
    ("audio_only", "Audio only"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Container {
    /// MPEG-TS segments, H.264.
    Ts,
    /// Fragmented MP4 segments with an init file. Can be HEVC.
    Fmp4 { hevc: bool },
}

#[derive(Debug, Clone)]
pub struct Quality {
    pub folder: String,
    pub label: String,
    pub playlist_url: String,
    pub container: Container,
    /// Measured from the first segment. None when the probe failed.
    pub details: Option<QualityDetails>,
    /// Length of the playlist in seconds.
    pub duration: f64,
}

#[derive(Debug, Clone)]
pub struct QualityDetails {
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub codec: String,
    /// Average bits per second of the first segment.
    pub bitrate: Option<f64>,
}

impl Quality {
    /// For example `Source · 1920x1080 · 60 fps · h264 · 7.5 Mbps · ~28.6 GB`.
    /// The size estimate is for `seconds` of video.
    pub fn describe(&self, seconds: f64) -> String {
        let mut s = self.label.clone();
        if let Some(d) = &self.details {
            if d.width > 0 {
                s += &format!(" · {}x{} · {:.0} fps · {}", d.width, d.height, d.fps, d.codec);
            }
            if let Some(b) = d.bitrate {
                s += &format!(" · {:.1} Mbps · ~{}", b / 1e6, human_size(b / 8.0 * seconds));
            }
        }
        s
    }
}

pub fn human_size(bytes: f64) -> String {
    if bytes >= 1e9 { format!("{:.1} GB", bytes / 1e9) } else { format!("{:.0} MB", bytes / 1e6) }
}

/// Host and VOD folder taken from `seekPreviewsURL`. The folder is the path
/// segment right before the one that contains `storyboards`.
pub fn cdn_location(seek_previews_url: &str) -> Result<(String, String)> {
    let url = Url::parse(seek_previews_url).context("bad seekPreviewsURL")?;
    let host = url.host_str().ok_or_else(|| anyhow!("seekPreviewsURL has no host"))?;
    let segments: Vec<&str> = url.path_segments().map(|s| s.collect()).unwrap_or_default();
    let idx = segments
        .iter()
        .position(|s| s.contains("storyboards"))
        .filter(|&i| i > 0)
        .ok_or_else(|| anyhow!("no storyboards folder in {seek_previews_url}"))?;
    Ok((host.to_string(), segments[idx - 1].to_string()))
}

pub fn playlist_url(info: &VideoInfo, folder: &str) -> Result<String> {
    let Some(seek) = info.seek_previews_url.as_deref() else {
        bail!("Twitch returned no seekPreviewsURL for this VOD (storyboards disabled?)");
    };
    let (host, special) = cdn_location(seek)?;
    let age_days = (Utc::now() - info.created_at).num_hours() as f64 / 24.0;
    Ok(match info.broadcast_type {
        BroadcastType::Highlight => {
            format!("https://{host}/{special}/{folder}/highlight-{}.m3u8", info.id)
        }
        BroadcastType::Upload if age_days > 7.0 => {
            let login = info.owner.as_ref().map(|o| o.login.as_str()).unwrap_or_default();
            format!("https://{host}/{login}/{}/{special}/{folder}/index-dvr.m3u8", info.id)
        }
        _ => format!("https://{host}/{special}/{folder}/index-dvr.m3u8"),
    })
}

/// Checks every quality folder in parallel and returns the ones that exist.
pub async fn probe_qualities(http: &reqwest::Client, info: &VideoInfo) -> Result<Vec<Quality>> {
    let probes = QUALITY_FOLDERS.iter().map(|&(folder, label)| async move {
        let url = playlist_url(info, folder).ok()?;
        let (container, details, duration) = probe_one(http, &url).await.ok()??;
        Some(Quality { folder: folder.into(), label: label.into(), playlist_url: url, container, details, duration })
    });
    let found: Vec<Quality> = join_all(probes).await.into_iter().flatten().collect();
    if found.is_empty() {
        playlist_url(info, "chunked")?; // surfaces the seekPreviewsURL error, if that is the cause
        bail!("no quality found on the CDN, the VOD may be deleted or the CDN layout changed");
    }
    Ok(found)
}

async fn probe_one(http: &reqwest::Client, url: &str) -> Result<Option<(Container, Option<QualityDetails>, f64)>> {
    let resp = http.get(url).send().await?;
    if !resp.status().is_success() {
        return Ok(None);
    }
    let text = resp.text().await?;
    let pl = parse_media_playlist(&text);
    let Some(first) = pl.segments.first() else { return Ok(None) };
    let mut init_bytes = Vec::new();
    let container = match &pl.init {
        None => Container::Ts,
        Some(init) => {
            init_bytes = http.get(resolve(url, init)?).send().await?.error_for_status()?.bytes().await?.to_vec();
            let hevc = init_bytes.windows(4).any(|w| w == b"hev1" || w == b"hvc1");
            Container::Fmp4 { hevc }
        }
    };
    let details = segment_details(http, url, first, init_bytes).await.ok();
    Ok(Some((container, details, pl.duration())))
}

/// Reads the start of a segment for resolution and frame rate. The total size
/// from `Content-Range` gives the bitrate without downloading the whole segment.
async fn segment_details(
    http: &reqwest::Client,
    playlist: &str,
    seg: &Segment,
    mut head: Vec<u8>,
) -> Result<QualityDetails> {
    const PROBE_BYTES: u64 = 512 * 1024;
    let mut resp = None;
    for url in segment_candidates(playlist, &seg.uri)? {
        let r = http.get(&url).header("Range", format!("bytes=0-{}", PROBE_BYTES - 1)).send().await?;
        if r.status().is_success() {
            resp = Some(r);
            break;
        }
    }
    let resp = resp.ok_or_else(|| anyhow!("first segment not reachable"))?;
    let total = resp
        .headers()
        .get(reqwest::header::CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.rsplit('/').next()?.parse::<f64>().ok())
        .or_else(|| resp.content_length().map(|l| l as f64));
    head.extend_from_slice(&resp.bytes().await?);
    // Audio-only has no video stream, keep the bitrate anyway
    let info = crate::ffmpeg::probe_bytes(head).await.unwrap_or_default();
    Ok(QualityDetails {
        width: info.width,
        height: info.height,
        fps: info.fps,
        codec: info.codec,
        bitrate: total.filter(|_| seg.duration > 0.5).map(|t| t * 8.0 / seg.duration),
    })
}

/// URLs to try for a segment. `-unmuted` segments return 403 on the CDN, the `-muted` copy is public.
pub fn segment_candidates(playlist_url: &str, uri: &str) -> Result<Vec<String>> {
    let mut list = Vec::new();
    if uri.contains("-unmuted") {
        list.push(resolve(playlist_url, &uri.replace("-unmuted", "-muted"))?);
    }
    list.push(resolve(playlist_url, uri)?);
    Ok(list)
}

#[derive(Debug, Clone)]
pub struct Segment {
    pub uri: String,
    pub duration: f64,
    /// Start time from the beginning of the VOD, in seconds.
    pub start: f64,
}

#[derive(Debug, Clone, Default)]
pub struct MediaPlaylist {
    /// `EXT-X-MAP` URI, present for fMP4.
    pub init: Option<String>,
    pub segments: Vec<Segment>,
    /// `EXT-X-ENDLIST` seen. False while the stream is still live.
    pub ended: bool,
}

impl MediaPlaylist {
    pub fn duration(&self) -> f64 {
        self.segments.last().map(|s| s.start + s.duration).unwrap_or(0.0)
    }
}

pub fn parse_media_playlist(text: &str) -> MediaPlaylist {
    let mut pl = MediaPlaylist::default();
    let mut pending: Option<f64> = None;
    let mut t = 0.0;
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if let Some(rest) = line.strip_prefix("#EXTINF:") {
            pending = rest.split(',').next().and_then(|d| d.trim().parse().ok());
        } else if let Some(rest) = line.strip_prefix("#EXT-X-MAP:") {
            pl.init = attr(rest, "URI");
        } else if line == "#EXT-X-ENDLIST" {
            pl.ended = true;
        } else if !line.starts_with('#') {
            let duration = pending.take().unwrap_or(0.0);
            pl.segments.push(Segment { uri: line.to_string(), duration, start: t });
            t += duration;
        }
    }
    pl
}

fn attr(list: &str, key: &str) -> Option<String> {
    let start = list.find(&format!("{key}="))? + key.len() + 1;
    let rest = &list[start..];
    Some(match rest.strip_prefix('"') {
        Some(q) => q.split('"').next()?.to_string(),
        None => rest.split(',').next()?.to_string(),
    })
}

/// Resolves a segment URI against the playlist URL.
pub fn resolve(playlist_url: &str, uri: &str) -> Result<String> {
    Ok(Url::parse(playlist_url)?.join(uri)?.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cdn_folder() {
        let (host, id) = cdn_location(
            "https://d2vi6trrdongqn.cloudfront.net/477410d390ea5e9b3833_zackrawrr_321666152928_1795978146/storyboards/2944551787-info.json",
        )
        .unwrap();
        assert_eq!(host, "d2vi6trrdongqn.cloudfront.net");
        assert_eq!(id, "477410d390ea5e9b3833_zackrawrr_321666152928_1795978146");
    }

    #[test]
    fn parses_playlist() {
        let pl = parse_media_playlist(
            "#EXTM3U\n#EXT-X-MAP:URI=\"init-0.mp4\"\n#EXTINF:10.000,\n0.mp4\n#EXTINF:4.5,\n1-unmuted.mp4\n#EXT-X-ENDLIST\n",
        );
        assert_eq!(pl.init.as_deref(), Some("init-0.mp4"));
        assert_eq!(pl.segments.len(), 2);
        assert_eq!(pl.segments[1].start, 10.0);
        assert_eq!(pl.duration(), 14.5);
        assert!(pl.ended);
    }
}

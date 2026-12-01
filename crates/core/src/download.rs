//! VOD download. Segments come down in parallel into a parts folder next to
//! the output, then ffmpeg remuxes them with `-c copy`. Nothing is re-encoded.
//! Finished segments are kept on failure, so running the same job again resumes.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use futures::{stream, StreamExt, TryStreamExt};
use tokio_util::sync::CancellationToken;

use crate::ffmpeg;
use crate::playlist::{parse_media_playlist, resolve, segment_candidates, Segment};

#[derive(Debug, Clone)]
pub struct VodJob {
    pub playlist_url: String,
    pub output: PathBuf,
    /// Trim start and end in seconds from the start of the VOD.
    pub start: Option<f64>,
    pub end: Option<f64>,
    pub threads: usize,
    pub title: Option<String>,
}

#[derive(Debug, Clone)]
pub enum VodProgress {
    Playlist,
    Segments { done: usize, total: usize, bytes: u64 },
    Remux { seconds: f64, total: f64 },
    Done,
}

const RETRIES: u32 = 5;

pub async fn download_vod(
    http: &reqwest::Client,
    job: &VodJob,
    cancel: &CancellationToken,
    on_progress: impl Fn(VodProgress) + Send + Sync,
) -> Result<()> {
    on_progress(VodProgress::Playlist);
    let text = http
        .get(&job.playlist_url)
        .send()
        .await?
        .error_for_status()
        .context("playlist request failed")?
        .text()
        .await?;
    let pl = parse_media_playlist(&text);
    let (start, end) = (job.start.unwrap_or(0.0), job.end.unwrap_or(f64::INFINITY));
    if end <= start {
        bail!("end time must be after start time");
    }
    let segments: Vec<Segment> = pl
        .segments
        .iter()
        .filter(|s| s.start + s.duration > start && s.start < end)
        .cloned()
        .collect();
    let Some(first) = segments.first() else { bail!("no segments in the selected range") };
    let offset = (start - first.start).max(0.0);
    let length = end.min(pl.duration()) - start.max(first.start);

    let parts = parts_dir(&job.output);
    tokio::fs::create_dir_all(&parts).await?;
    let ext = |uri: &str| if uri.split('?').next().unwrap_or(uri).ends_with(".mp4") { "mp4" } else { "ts" };

    let mut local = String::from("#EXTM3U\n#EXT-X-VERSION:6\n#EXT-X-PLAYLIST-TYPE:VOD\n#EXT-X-MEDIA-SEQUENCE:0\n");
    local += &format!("#EXT-X-TARGETDURATION:{}\n", segments.iter().map(|s| s.duration.ceil() as u64).max().unwrap_or(10));
    if let Some(init) = &pl.init {
        let url = resolve(&job.playlist_url, init)?;
        fetch_to_file(http, &[url], &parts.join("init.mp4"), cancel).await?;
        local += "#EXT-X-MAP:URI=\"init.mp4\"\n";
    }
    for (i, s) in segments.iter().enumerate() {
        local += &format!("#EXTINF:{:.3},\n{i:06}.{}\n", s.duration, ext(&s.uri));
    }
    local += "#EXT-X-ENDLIST\n";
    let local_playlist = parts.join("local.m3u8");
    tokio::fs::write(&local_playlist, local).await?;

    let total = segments.len();
    let done = AtomicUsize::new(0);
    let bytes = AtomicU64::new(0);
    on_progress(VodProgress::Segments { done: 0, total, bytes: 0 });
    stream::iter(segments.iter().enumerate())
        .map(|(i, s)| {
            let (done, bytes, on_progress, parts) = (&done, &bytes, &on_progress, &parts);
            async move {
                let path = parts.join(format!("{i:06}.{}", ext(&s.uri)));
                let n = match tokio::fs::metadata(&path).await {
                    Ok(m) if m.len() > 0 => m.len(),
                    _ => fetch_to_file(http, &segment_candidates(&job.playlist_url, &s.uri)?, &path, cancel).await?,
                };
                let d = done.fetch_add(1, Ordering::Relaxed) + 1;
                let b = bytes.fetch_add(n, Ordering::Relaxed) + n;
                on_progress(VodProgress::Segments { done: d, total, bytes: b });
                anyhow::Ok(())
            }
        })
        .buffer_unordered(job.threads.max(1))
        .try_collect::<()>()
        .await?;

    let mut args: Vec<String> = Vec::new();
    if offset > 0.0 {
        args.extend(["-ss".into(), format!("{offset:.3}")]);
    }
    args.extend(["-i".into(), local_playlist.to_string_lossy().into_owned()]);
    if length.is_finite() {
        args.extend(["-t".into(), format!("{length:.3}")]);
    }
    // Video and audio only. Twitch TS also carries an ID3 data stream that MKV rejects
    args.extend(["-map", "0:v?", "-map", "0:a?", "-c", "copy"].map(String::from));
    args.extend(ffmpeg::OutputFormat::from_path(&job.output).mux_args());
    if let Some(title) = &job.title {
        args.extend(["-metadata".into(), format!("title={title}")]);
    }
    args.push(job.output.to_string_lossy().into_owned());
    let total_secs = if length.is_finite() { length } else { pl.duration() - start };
    ffmpeg::run(&args, cancel, |t| on_progress(VodProgress::Remux { seconds: t, total: total_secs }))
        .await?;

    tokio::fs::remove_dir_all(&parts).await.ok();
    on_progress(VodProgress::Done);
    Ok(())
}

/// Parts folder next to the output, so large VODs stay on the same drive.
pub fn parts_dir(output: &Path) -> PathBuf {
    let name = output.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    output.with_file_name(format!(".{name}.parts"))
}

/// Downloads the first candidate URL that works, with retries. Returns bytes written.
async fn fetch_to_file(
    http: &reqwest::Client,
    urls: &[String],
    path: &Path,
    cancel: &CancellationToken,
) -> Result<u64> {
    let mut last_err = anyhow!("no URL to download");
    for url in urls {
        for attempt in 0..RETRIES {
            if cancel.is_cancelled() {
                bail!("cancelled");
            }
            let result = async {
                let resp = http.get(url).send().await?;
                let status = resp.status();
                if status.is_client_error() {
                    return Ok(Err(anyhow!("{status} for {url}")));
                }
                let mut stream = resp.error_for_status()?.bytes_stream();
                let mut body = Vec::new();
                while let Some(chunk) = stream.next().await {
                    let chunk = chunk?;
                    crate::throttle::take(chunk.len() as u64).await;
                    body.extend_from_slice(&chunk);
                }
                anyhow::Ok(Ok(body))
            }
            .await;
            match result {
                Ok(Ok(body)) => {
                    let tmp = path.with_extension("part");
                    tokio::fs::write(&tmp, &body).await?;
                    tokio::fs::rename(&tmp, path).await?;
                    return Ok(body.len() as u64);
                }
                // 403 or 404, retrying the same URL will not help
                Ok(Err(e)) => {
                    last_err = e;
                    break;
                }
                Err(e) => {
                    last_err = e;
                    tokio::time::sleep(Duration::from_millis(500 * 2u64.pow(attempt))).await;
                }
            }
        }
    }
    Err(last_err.context(format!("could not download {}", path.display())))
}

//! ffmpeg process wrappers. The release build carries its own minimal ffmpeg
//! (`vendor/ffmpeg`), unpacked once to the local app data folder. ffprobe is not
//! needed, `probe` reads the stream info that `ffmpeg -i` prints.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;

use anyhow::{anyhow, bail, Context, Result};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

#[cfg(embedded_ffmpeg)]
static FFMPEG_ZST: &[u8] = include_bytes!(env!("TVS_FFMPEG_ZST"));

/// True when this build carries its own ffmpeg.
pub const EMBEDDED: bool = cfg!(embedded_ffmpeg);

/// The ffmpeg to run. `TVS_FFMPEG` wins, then the embedded copy, then `ffmpeg` from PATH.
pub fn ffmpeg_path() -> Result<PathBuf> {
    static PATH: OnceLock<Result<PathBuf, String>> = OnceLock::new();
    PATH.get_or_init(|| resolve().map_err(|e| format!("could not unpack ffmpeg: {e:#}"))).clone().map_err(|e| anyhow!(e))
}

fn resolve() -> Result<PathBuf> {
    if let Some(p) = std::env::var_os("TVS_FFMPEG").filter(|p| !p.is_empty()) {
        return Ok(p.into());
    }
    #[cfg(embedded_ffmpeg)]
    return unpack();
    #[allow(unreachable_code)]
    Ok(PathBuf::from("ffmpeg"))
}

/// Unpacks the embedded ffmpeg once per build. The file name carries a hash of
/// the packed bytes, older copies are deleted.
#[cfg(embedded_ffmpeg)]
fn unpack() -> Result<PathBuf> {
    use std::io::Write;
    let dir = dirs::data_local_dir().ok_or_else(|| anyhow!("no local app data folder"))?.join("TwitchVodStudio");
    let name = format!("ffmpeg-{}.exe", env!("TVS_FFMPEG_HASH"));
    let path = dir.join(&name);
    if !path.exists() {
        std::fs::create_dir_all(&dir)?;
        // Written under a temporary name and renamed, so a half-written file is never run
        let tmp = dir.join(format!("{name}.{}.tmp", std::process::id()));
        let mut source = FFMPEG_ZST;
        let mut decoder = ruzstd::decoding::StreamingDecoder::new(&mut source).map_err(|e| anyhow!("{e}"))?;
        let mut file = std::fs::File::create(&tmp)?;
        std::io::copy(&mut decoder, &mut file)?;
        file.flush()?;
        drop(file);
        if let Err(e) = std::fs::rename(&tmp, &path) {
            std::fs::remove_file(&tmp).ok();
            // Another instance got there first
            if !path.exists() {
                return Err(e.into());
            }
        }
    }
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for e in entries.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if n.starts_with("ffmpeg-") && n.ends_with(".exe") && n != name {
                std::fs::remove_file(e.path()).ok(); // fails while an old copy runs, fine
            }
        }
    }
    Ok(path)
}

/// Async ffmpeg command, no console window, killed when dropped.
pub fn ffmpeg() -> Result<Command> {
    let mut cmd = Command::new(ffmpeg_path()?);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW, no console flash from the GUI
    cmd.kill_on_drop(true);
    Ok(cmd)
}

/// Blocking version for code that runs on its own thread, like the renderer.
pub fn ffmpeg_std() -> Result<std::process::Command> {
    let mut cmd = std::process::Command::new(ffmpeg_path()?);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    Ok(cmd)
}

/// Runs ffmpeg and reports the output position in seconds as it goes.
pub async fn run(
    args: &[String],
    cancel: &CancellationToken,
    mut on_time: impl FnMut(f64),
) -> Result<()> {
    let mut child = ffmpeg()?
        .args(["-hide_banner", "-nostats", "-loglevel", "error", "-progress", "pipe:1", "-y"])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("could not start ffmpeg")?;

    let mut stderr = child.stderr.take().unwrap();
    let err_task = tokio::spawn(async move {
        let mut s = String::new();
        let _ = stderr.read_to_string(&mut s).await;
        s
    });
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();

    loop {
        tokio::select! {
            _ = cancel.cancelled() => {
                let _ = child.kill().await;
                bail!("cancelled");
            }
            line = lines.next_line() => match line? {
                Some(l) => {
                    if let Some(us) = l.strip_prefix("out_time_us=").and_then(|v| v.parse::<i64>().ok()) {
                        on_time(us.max(0) as f64 / 1e6);
                    }
                }
                None => break,
            }
        }
    }
    let status = child.wait().await?;
    let err = err_task.await.unwrap_or_default();
    if !status.success() {
        bail!("ffmpeg failed ({status}): {}", err.trim());
    }
    Ok(())
}

/// Container of the files we write. Streams are the same, only the wrapper differs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OutputFormat {
    #[default]
    Mp4,
    Mkv,
    Mov,
}

impl OutputFormat {
    pub const ALL: [OutputFormat; 3] = [OutputFormat::Mp4, OutputFormat::Mkv, OutputFormat::Mov];

    pub fn ext(self) -> &'static str {
        match self {
            OutputFormat::Mp4 => "mp4",
            OutputFormat::Mkv => "mkv",
            OutputFormat::Mov => "mov",
        }
    }

    /// Format from a file extension, MP4 when unknown.
    pub fn from_path(path: &Path) -> Self {
        match path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref() {
            Some("mkv") => OutputFormat::Mkv,
            Some("mov") => OutputFormat::Mov,
            _ => OutputFormat::Mp4,
        }
    }

    /// Muxer options for this container. MP4 and MOV get the index at the front,
    /// so players can start before the whole file is read.
    pub fn mux_args(self) -> Vec<String> {
        match self {
            OutputFormat::Mp4 | OutputFormat::Mov => vec!["-movflags".into(), "+faststart".into()],
            OutputFormat::Mkv => Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct MediaInfo {
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub duration: f64,
    pub codec: String,
}

pub async fn probe(path: &Path) -> Result<MediaInfo> {
    // With no output file ffmpeg prints the input info and exits with an error, that is expected
    let out = ffmpeg()?.args(["-hide_banner", "-i"]).arg(path).stdin(Stdio::null()).output().await.context("could not start ffmpeg")?;
    let text = String::from_utf8_lossy(&out.stderr);
    parse_info(&text).with_context(|| format!("probing {}: {}", path.display(), last_line(&text)))
}

/// Probes media held in memory, for example the start of a segment.
pub async fn probe_bytes(bytes: Vec<u8>) -> Result<MediaInfo> {
    use tokio::io::AsyncWriteExt;
    let mut child = ffmpeg()?
        .args(["-hide_banner", "-i", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .context("could not start ffmpeg")?;
    let mut stdin = child.stdin.take().unwrap();
    // ffmpeg may stop reading early, a broken pipe here is fine
    let writer = tokio::spawn(async move {
        let _ = stdin.write_all(&bytes).await;
    });
    let out = child.wait_with_output().await?;
    let _ = writer.await;
    parse_info(&String::from_utf8_lossy(&out.stderr))
}

fn last_line(text: &str) -> &str {
    text.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim()
}

/// Reads `Duration:` and the first video stream from what `ffmpeg -i` prints, e.g.
/// `Stream #0:0[0x100]: Video: h264 (High) ([27][0][0][0] / 0x001B), yuv420p(tv, bt709, progressive), 1920x1080 [SAR 1:1 DAR 16:9], 60 fps, 60 tbr, 90k tbn`
fn parse_info(text: &str) -> Result<MediaInfo> {
    let duration = text
        .lines()
        .find_map(|l| l.trim().strip_prefix("Duration: "))
        .and_then(|d| d.split(',').next())
        .and_then(|d| {
            let p: Vec<f64> = d.trim().split(':').map(|x| x.parse().ok()).collect::<Option<_>>()?;
            (p.len() == 3).then(|| p[0] * 3600.0 + p[1] * 60.0 + p[2])
        })
        .unwrap_or(0.0);
    let video = text
        .lines()
        .filter(|l| l.trim_start().starts_with("Stream #"))
        .find_map(|l| l.split_once(": Video: ").map(|(_, v)| v))
        .ok_or_else(|| anyhow!("no video stream"))?;
    let codec = video.split([' ', ',']).next().unwrap_or_default().to_string();
    // Split on commas outside brackets, then look for `WxH` and `N fps`
    let mut parts = Vec::new();
    let (mut depth, mut start) = (0i32, 0);
    for (i, c) in video.char_indices() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(video[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(video[start..].trim());
    let size = parts.iter().find_map(|p| {
        let (w, h) = p.split_whitespace().next()?.split_once('x')?;
        Some((w.parse::<u32>().ok()?, h.parse::<u32>().ok()?))
    });
    let rate = |unit: &str| {
        parts.iter().find_map(|p| {
            let n = p.strip_suffix(unit)?.trim();
            let (n, k) = n.strip_suffix('k').map_or((n, 1.0), |n| (n, 1000.0));
            n.parse::<f64>().ok().map(|v| v * k).filter(|v| v.is_finite() && *v > 0.0)
        })
    };
    let (width, height) = size.unwrap_or((0, 0));
    Ok(MediaInfo { width, height, fps: rate(" fps").or_else(|| rate(" tbr")).unwrap_or(30.0), duration, codec })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn info_from_ffmpeg() {
        let text = "Input #0, mpegts, from 'x.ts':\n  Duration: 00:15:00.03, start: 1.400000, bitrate: 7337 kb/s\n  \
            Program 1\n  Stream #0:0[0x100]: Audio: aac (LC) ([15][0][0][0] / 0x000F), 48000 Hz, stereo, fltp, 160 kb/s\n  \
            Stream #0:1[0x101]: Video: h264 (High) ([27][0][0][0] / 0x001B), yuv420p(tv, bt709, progressive), 1920x1080 [SAR 1:1 DAR 16:9], 59.94 fps, 60 tbr, 90k tbn\n";
        let i = parse_info(text).unwrap();
        assert_eq!((i.width, i.height, i.codec.as_str()), (1920, 1080, "h264"));
        assert!((i.fps - 59.94).abs() < 1e-9);
        assert!((i.duration - 900.03).abs() < 1e-9);
        let mov = "  Duration: N/A, bitrate: N/A\n  Stream #0:0[0x1](und): Video: hevc (Main) (hvc1 / 0x31637668), yuv420p(tv, progressive), 400x1080, 1k tbr, 90k tbn (default)\n";
        let i = parse_info(mov).unwrap();
        assert_eq!((i.width, i.height, i.codec.as_str(), i.duration), (400, 1080, "hevc", 0.0));
        assert_eq!(i.fps, 1000.0);
        assert!(parse_info("Stream #0:0: Audio: aac").is_err());
    }
}

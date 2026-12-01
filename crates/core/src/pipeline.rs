//! One job from VOD to finished files: video and chat download in parallel,
//! then emotes, chat render and stitching. The GUI runs jobs through this.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{anyhow, bail, Result};
use tokio_util::sync::CancellationToken;

use crate::chat::assets::{load_assets, AssetOptions};
use crate::chat::{download_chat, ChatFile, ChatProgress};
use crate::clip::{download_clip, ClipProgress};
use crate::download::{download_vod, VodJob, VodProgress};
use crate::ffmpeg::OutputFormat;
use crate::gql::{Gql, VideoInfo};
use crate::playlist::Quality;
use crate::render::{render_to, RenderOptions, RenderProgress, RenderTarget};
use crate::stitch::{ChatSide, Overlay};
use crate::util::sanitize_filename;

/// Where the video comes from.
#[derive(Debug, Clone)]
pub enum VideoSource {
    Vod { quality: Quality, start: Option<f64>, end: Option<f64> },
    /// Signed clip link from `ClipInfo::download_url`.
    Clip { url: String, height: u32 },
}

impl VideoSource {
    /// Height from the quality name, for when the file is not there to probe.
    fn height(&self) -> Option<u32> {
        match self {
            VideoSource::Vod { quality, .. } => quality.details.as_ref().map(|d| d.height).filter(|&h| h > 0).or_else(|| {
                quality.folder.split('p').next()?.parse().ok()
            }),
            VideoSource::Clip { height, .. } => Some(*height),
        }
    }
}

/// Chat of a VOD over a range. For a clip this is the clip's range in its VOD.
#[derive(Debug, Clone)]
pub struct ChatSource {
    pub video: VideoInfo,
    pub start: Option<f64>,
    pub end: Option<f64>,
}

impl ChatSource {
    /// Chat for a clip, None when the clip's VOD is gone.
    pub async fn for_clip(gql: &Gql, clip: &crate::clip::ClipInfo) -> Result<Option<ChatSource>> {
        let Some((id, start, end)) = clip.vod_range() else { return Ok(None) };
        let video = gql.video_info(&id).await?;
        Ok(Some(ChatSource { video, start: Some(start), end: Some(end) }))
    }
}

#[derive(Debug, Clone)]
pub struct Job {
    /// VOD or clip title, written into the file metadata.
    pub title: String,
    /// None skips the video download.
    pub video: Option<VideoSource>,
    /// None skips the chat. Needed for `render`.
    pub chat: Option<ChatSource>,
    pub output_dir: PathBuf,
    /// File name without extension. Empty means the title.
    pub name: String,
    /// Container for every video file the job writes.
    pub format: OutputFormat,
    /// Write a separate chat video.
    pub render: bool,
    /// Put the chat onto the stream in one file. Needs `video` and `chat`.
    pub stitch: bool,
    pub side: ChatSide,
    /// Box for `ChatSide::Overlay`.
    pub overlay: Overlay,
    /// Keep the plain VOD after stitching.
    pub keep_parts: bool,
    pub render_opts: RenderOptions,
    pub asset_opts: AssetOptions,
    pub video_threads: usize,
    pub chat_parallel: usize,
}

#[derive(Debug, Clone)]
pub enum Stage {
    Video(VodProgress),
    Clip(ClipProgress),
    Chat(ChatProgress),
    Assets { done: usize, total: usize },
    Render(RenderProgress),
    Stitch { seconds: f64, total: f64 },
    Warning(String),
}

#[derive(Debug, Clone, Default)]
pub struct Outputs {
    pub video: Option<PathBuf>,
    pub chat_json: Option<PathBuf>,
    pub chat_video: Option<PathBuf>,
    pub stitched: Option<PathBuf>,
}

pub type ProgressFn = Arc<dyn Fn(Stage) + Send + Sync>;

pub async fn run(gql: &Gql, job: &Job, cancel: &CancellationToken, progress: ProgressFn) -> Result<Outputs> {
    if job.stitch && (job.video.is_none() || job.chat.is_none()) {
        bail!("stitching needs the video and the chat");
    }
    let name = if job.name.trim().is_empty() { sanitize_filename(&job.title) } else { sanitize_filename(&job.name) };
    let file = |suffix: &str| job.output_dir.join(format!("{name}{suffix}"));
    let ext = job.format.ext();
    std::fs::create_dir_all(&job.output_dir)?;
    let mut out = Outputs::default();

    let video_task = async {
        let Some(source) = &job.video else { return Ok(None) };
        let path = file(&format!(".{ext}"));
        let p = progress.clone();
        match source {
            VideoSource::Vod { quality, start, end } => {
                let vod = VodJob {
                    playlist_url: quality.playlist_url.clone(),
                    output: path.clone(),
                    start: *start,
                    end: *end,
                    threads: job.video_threads,
                    title: Some(job.title.clone()),
                };
                download_vod(gql.http(), &vod, cancel, move |v| p(Stage::Video(v))).await?;
            }
            VideoSource::Clip { url, .. } => {
                download_clip(gql.http(), url, &path, Some(&job.title), cancel, move |c| p(Stage::Clip(c))).await?;
            }
        }
        anyhow::Ok(Some(path))
    };
    let chat_task = async {
        let Some(src) = &job.chat else { return Ok(None) };
        let p = progress.clone();
        let chat = download_chat(gql, &src.video, src.start, src.end, job.chat_parallel, cancel, move |c| p(Stage::Chat(c))).await?;
        let path = file(".chat.json");
        chat.save(&path)?;
        anyhow::Ok(Some((chat, path)))
    };
    let (video, chat) = tokio::try_join!(video_task, chat_task)?;
    out.video = video;
    let chat: Option<ChatFile> = chat.map(|(c, p)| {
        out.chat_json = Some(p);
        c
    });

    let (Some(chat), true) = (chat, job.render || job.stitch) else { return Ok(out) };
    let p = progress.clone();
    let assets = load_assets(gql, &chat, &job.asset_opts, move |done, total| p(Stage::Assets { done, total })).await?;
    for w in &assets.warnings {
        progress(Stage::Warning(w.clone()));
    }
    let (chat, assets) = (Arc::new(chat), Arc::new(assets));
    let video_info = match &out.video {
        Some(v) => Some(crate::ffmpeg::probe(v).await?),
        None => None,
    };

    if job.render {
        let mut opts = job.render_opts.clone();
        if let Some(i) = &video_info {
            opts.height = i.height;
        } else if let Some(h) = job.video.as_ref().and_then(VideoSource::height) {
            opts.height = h;
        }
        opts.start = Some(chat.video.start);
        opts.end = Some(chat.video.end);
        opts.background_alpha = 255;
        let chat_video = file(&format!(".chat.{ext}"));
        opts.output = chat_video.clone();
        let p = progress.clone();
        render_to(chat.clone(), assets.clone(), opts, RenderTarget::File, cancel.clone(), move |r| p(Stage::Render(r)))
            .await?;
        out.chat_video = Some(chat_video);
    }

    if job.stitch {
        let vod = out.video.clone().unwrap();
        let info = video_info.unwrap_or_default();
        if info.width == 0 || info.height == 0 {
            bail!("could not read the video size of {}", vod.display());
        }
        let (cw, ch, filter) = crate::stitch::layout(job.side, &job.overlay, job.render_opts.width, info.width, info.height);
        let mut opts = job.render_opts.clone();
        opts.width = cw;
        opts.height = ch;
        opts.start = Some(chat.video.start);
        // Not past the end of the video, the chat range can be a little longer
        let end = if info.duration > 0.0 { chat.video.end.min(chat.video.start + info.duration) } else { chat.video.end };
        opts.end = Some(end);
        if job.side == ChatSide::Overlay {
            opts.background_alpha = (job.overlay.opacity.clamp(0.0, 100.0) * 2.55).round() as u8;
            opts.outline = if job.overlay.outline { (opts.font_size / 10.0).max(1.5) } else { 0.0 };
        } else {
            opts.background_alpha = 255;
        }
        let stitched = file(&format!(".with-chat.{ext}"));
        opts.output = stitched.clone();
        let fps = opts.fps.max(1) as f64;
        let p = progress.clone();
        let target = RenderTarget::Compose { video: vod.clone(), filter };
        render_to(chat.clone(), assets.clone(), opts, target, cancel.clone(), move |r| {
            p(Stage::Stitch { seconds: r.frame as f64 / fps, total: r.total as f64 / fps })
        })
        .await?;
        if !job.keep_parts {
            std::fs::remove_file(&vod).ok();
            out.video = None;
        }
        out.stitched = Some(stitched);
    }
    Ok(out)
}

/// A VOD id or a clip slug, read from user input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Vod(String),
    Clip(String),
}

impl Target {
    pub fn parse(input: &str) -> Option<Self> {
        if let Some(slug) = crate::util::parse_clip_slug(input) {
            return Some(Self::Clip(slug));
        }
        crate::util::parse_video_id(input).map(Self::Vod)
    }
}

/// Everything about a job except what it downloads. The GUI settings and the
/// CLI flags both turn into this.
#[derive(Debug, Clone)]
pub struct JobOptions {
    pub output_dir: PathBuf,
    /// File name template, see `TEMPLATE_KEYS`.
    pub template: String,
    pub format: OutputFormat,
    pub video: bool,
    pub chat: bool,
    pub render: bool,
    pub stitch: bool,
    pub side: ChatSide,
    pub overlay: Overlay,
    pub keep_parts: bool,
    pub quality: QualityPref,
    /// VOD trim. Not used for clips.
    pub start: Option<f64>,
    pub end: Option<f64>,
    pub render_opts: RenderOptions,
    pub asset_opts: AssetOptions,
    pub video_threads: usize,
    pub chat_parallel: usize,
}

impl JobOptions {
    /// Builds the job. Turns stitching off when a part is missing.
    pub fn job(&self, title: String, name: String, video: Option<VideoSource>, chat: Option<ChatSource>) -> Job {
        let video = video.filter(|_| self.video || self.stitch);
        let chat = chat.filter(|_| self.chat || self.render || self.stitch);
        let render = self.render && chat.is_some();
        let stitch = self.stitch && video.is_some() && chat.is_some();
        Job {
            title,
            video,
            chat,
            output_dir: self.output_dir.clone(),
            name,
            format: self.format,
            render,
            stitch,
            side: self.side,
            overlay: self.overlay,
            keep_parts: self.keep_parts,
            render_opts: self.render_opts.clone(),
            asset_opts: self.asset_opts.clone(),
            video_threads: self.video_threads,
            chat_parallel: self.chat_parallel,
        }
    }
}

/// Looks the target up and builds its job with `opts.quality`. Returns warnings,
/// for example when a clip has no chat because its VOD is gone.
pub async fn prepare(gql: &Gql, target: &Target, opts: &JobOptions) -> Result<(Job, Vec<String>)> {
    let mut warnings = Vec::new();
    let want_video = opts.video || opts.stitch;
    let want_chat = opts.chat || opts.render || opts.stitch;
    match target {
        Target::Vod(id) => {
            let info = gql.video_info(id).await?;
            let video = if want_video {
                let qualities = crate::playlist::probe_qualities(gql.http(), &info).await?;
                let q = opts.quality.pick_vod(&qualities).cloned().ok_or_else(|| anyhow!("no quality found"))?;
                Some(VideoSource::Vod { quality: q, start: opts.start, end: opts.end })
            } else {
                None
            };
            let chat = want_chat.then(|| ChatSource { video: info.clone(), start: opts.start, end: opts.end });
            let name = NameFields::from_video(&info).fill(&opts.template);
            Ok((opts.job(info.title.clone(), name, video, chat), warnings))
        }
        Target::Clip(slug) => {
            let clip = gql.clip_info(slug).await?;
            let video = if want_video {
                let q = opts.quality.pick_clip(&clip.video_qualities).ok_or_else(|| anyhow!("clip has no video"))?;
                Some(VideoSource::Clip { url: clip.download_url(q)?, height: q.quality.parse().unwrap_or(1080) })
            } else {
                None
            };
            let chat = if want_chat { ChatSource::for_clip(gql, &clip).await? } else { None };
            if want_chat && chat.is_none() {
                warnings.push("The VOD of this clip is gone, so there is no chat.".into());
            }
            let name = NameFields::from_clip(&clip).fill(&opts.template);
            Ok((opts.job(clip.title.clone(), name, video, chat), warnings))
        }
    }
}

/// Quality rule for jobs added without picking a quality by hand.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum QualityPref {
    #[default]
    Best,
    /// Best quality with at most this height.
    MaxHeight(u32),
    AudioOnly,
}

impl QualityPref {
    /// `best`, `audio`, or a height like `720` or `720p`.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().as_str() {
            "best" | "source" | "" => Some(Self::Best),
            "audio" | "audio_only" => Some(Self::AudioOnly),
            other => other.trim_end_matches('p').parse().ok().map(Self::MaxHeight),
        }
    }

    pub fn as_string(self) -> String {
        match self {
            Self::Best => "best".into(),
            Self::AudioOnly => "audio".into(),
            Self::MaxHeight(h) => h.to_string(),
        }
    }

    /// Index into a best-first list of (height, is_audio). Falls back to the
    /// smallest video when nothing fits.
    fn pick(self, list: &[(Option<u32>, bool)]) -> Option<usize> {
        let video: Vec<usize> = (0..list.len()).filter(|&i| !list[i].1).collect();
        match self {
            Self::Best => video.first().copied(),
            Self::AudioOnly => (0..list.len()).find(|&i| list[i].1).or(video.last().copied()),
            Self::MaxHeight(h) => {
                video.iter().copied().find(|&i| list[i].0.is_some_and(|x| x <= h)).or(video.last().copied())
            }
        }
        .or((!list.is_empty()).then_some(0))
    }

    pub fn pick_vod(self, qualities: &[Quality]) -> Option<&Quality> {
        let list: Vec<(Option<u32>, bool)> = qualities
            .iter()
            .map(|q| {
                let h = q.details.as_ref().map(|d| d.height).filter(|&h| h > 0);
                let h = h.or_else(|| q.folder.split('p').next()?.parse().ok());
                (h, q.folder == "audio_only")
            })
            .collect();
        self.pick(&list).map(|i| &qualities[i])
    }

    pub fn pick_clip(self, qualities: &[crate::clip::ClipQuality]) -> Option<&crate::clip::ClipQuality> {
        let list: Vec<(Option<u32>, bool)> = qualities.iter().map(|q| (q.quality.parse().ok(), false)).collect();
        self.pick(&list).map(|i| &qualities[i])
    }
}

/// Values for a file name template like `{date} {channel} - {title}`.
#[derive(Debug, Clone, Default)]
pub struct NameFields {
    pub title: String,
    pub channel: String,
    pub date: String,
    pub id: String,
    /// `vod`, `highlight`, `upload` or `clip`.
    pub kind: String,
}

pub const TEMPLATE_KEYS: &str = "{title} {channel} {date} {time} {id} {type}";
pub const DEFAULT_TEMPLATE: &str = "{title}";

impl NameFields {
    pub fn from_video(v: &VideoInfo) -> Self {
        Self {
            title: v.title.clone(),
            channel: v.owner.as_ref().map(|o| o.display_name.clone()).unwrap_or_default(),
            date: v.created_at.to_rfc3339(),
            id: v.id.clone(),
            kind: match v.broadcast_type {
                crate::BroadcastType::Highlight => "highlight",
                crate::BroadcastType::Upload => "upload",
                _ => "vod",
            }
            .into(),
        }
    }

    pub fn from_clip(c: &crate::clip::ClipInfo) -> Self {
        Self {
            title: c.title.clone(),
            channel: c.broadcaster.as_ref().map(|o| o.display_name.clone()).unwrap_or_default(),
            date: c.created_at.to_rfc3339(),
            id: c.slug.clone(),
            kind: "clip".into(),
        }
    }

    /// Fills the template and makes the result safe as a file name.
    pub fn fill(&self, template: &str) -> String {
        let t = if template.trim().is_empty() { DEFAULT_TEMPLATE } else { template };
        let date = chrono::DateTime::parse_from_rfc3339(&self.date).ok();
        let fmt = |f: &str| date.map(|d| d.format(f).to_string()).unwrap_or_default();
        let filled = t
            .replace("{title}", &self.title)
            .replace("{channel}", &self.channel)
            .replace("{date}", &fmt("%Y-%m-%d"))
            .replace("{time}", &fmt("%H-%M"))
            .replace("{id}", &self.id)
            .replace("{type}", &self.kind);
        sanitize_filename(&filled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quality_pick() {
        let list = [(Some(1080), false), (Some(720), false), (Some(360), false), (None, true)];
        assert_eq!(QualityPref::Best.pick(&list), Some(0));
        assert_eq!(QualityPref::MaxHeight(900).pick(&list), Some(1));
        assert_eq!(QualityPref::MaxHeight(100).pick(&list), Some(2));
        assert_eq!(QualityPref::AudioOnly.pick(&list), Some(3));
        assert_eq!(QualityPref::AudioOnly.pick(&list[..2]), Some(1));
        assert_eq!(QualityPref::parse("720p"), Some(QualityPref::MaxHeight(720)));
    }

    #[test]
    fn template() {
        let f = NameFields {
            title: "Hi: there".into(),
            channel: "zack".into(),
            date: "2026-11-27T21:09:30Z".into(),
            id: "123".into(),
            kind: "vod".into(),
        };
        assert_eq!(f.fill("{date} {channel} - {title} [{id}]"), "2026-11-27 zack - Hi there [123]");
        assert_eq!(f.fill(""), "Hi there");
    }
}

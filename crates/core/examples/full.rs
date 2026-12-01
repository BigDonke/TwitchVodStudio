//! Dev test of the whole pipeline:
//! cargo run --release -p tvs-core --example full -- <vod> <quality folder> <start> <end> <out dir> [left|right|overlay] [x264]
//! cargo run --release -p tvs-core --example full -- <clip link> <height> - - <out dir> [left|right|overlay] [x264]

use std::sync::Arc;

use anyhow::anyhow;
use tvs_core::encode::EncoderSpec;
use tvs_core::pipeline::{self, ChatSource, Job, Stage, VideoSource};
use tvs_core::render::RenderOptions;
use tvs_core::stitch::{ChatSide, Overlay};
use tvs_core::{playlist, util, Gql};
use tokio_util::sync::CancellationToken;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let gql = Gql::new(tvs_core::http_client());
    let (title, video, chat) = if let Some(slug) = util::parse_clip_slug(&a[0]) {
        let clip = gql.clip_info(&slug).await?;
        let q = clip.video_qualities.iter().find(|q| q.quality == a[1]).ok_or_else(|| anyhow!("no clip quality {}", a[1]))?;
        let video = VideoSource::Clip { url: clip.download_url(q)?, height: q.quality.parse()? };
        let chat = ChatSource::for_clip(&gql, &clip).await?;
        (clip.title.clone(), video, chat)
    } else {
        let info = gql.video_info(&util::parse_video_id(&a[0]).unwrap()).await?;
        let qualities = playlist::probe_qualities(gql.http(), &info).await?;
        let quality = qualities.into_iter().find(|q| q.folder == a[1]).ok_or_else(|| anyhow!("no quality {}", a[1]))?;
        let (start, end) = (util::parse_time(&a[2]), util::parse_time(&a[3]));
        let chat = ChatSource { video: info.clone(), start, end };
        (info.title.clone(), VideoSource::Vod { quality, start, end }, Some(chat))
    };
    let has_chat = chat.is_some();
    let encoder = if a.get(6).is_some_and(|s| s == "x264") { EncoderSpec::cpu() } else { EncoderSpec::default() };
    let job = Job {
        title,
        video: Some(video),
        chat,
        output_dir: a[4].clone().into(),
        name: String::new(),
        format: Default::default(),
        render: std::env::var("TVS_CHAT_VIDEO").is_ok() && has_chat,
        stitch: has_chat,
        side: match a.get(5).map(String::as_str) {
            Some("left") => ChatSide::Left,
            Some("overlay") => ChatSide::Overlay,
            _ => ChatSide::Right,
        },
        overlay: Overlay::default(),
        keep_parts: true,
        // TVS_HIDE="nightbot,streamelements" hides users
        render_opts: RenderOptions {
            encoder,
            ignore_users: tvs_core::render::parse_user_list(&std::env::var("TVS_HIDE").unwrap_or_default()),
            ..Default::default()
        },
        asset_opts: Default::default(),
        video_threads: 16,
        chat_parallel: 4,
    };
    let t0 = std::time::Instant::now();
    let last = std::sync::Mutex::new(String::new());
    // TVS_CANCEL_STITCH=<seconds> cancels that long after combining starts
    let cancel = CancellationToken::new();
    let cancel_after: Option<f64> = std::env::var("TVS_CANCEL_STITCH").ok().and_then(|v| v.parse().ok());
    let armed = std::sync::atomic::AtomicBool::new(false);
    let c2 = cancel.clone();
    let progress: pipeline::ProgressFn = Arc::new(move |s: Stage| {
        if let (Stage::Stitch { .. }, Some(after)) = (&s, cancel_after) {
            if !armed.swap(true, std::sync::atomic::Ordering::Relaxed) {
                let c = c2.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_secs_f64(after));
                    println!("[{:6.1}s] cancel", t0.elapsed().as_secs_f64());
                    c.cancel();
                });
            }
        }
        let name = match &s {
            Stage::Video(_) | Stage::Clip(_) => "video",
            Stage::Chat(_) => "chat",
            Stage::Assets { .. } => "assets",
            Stage::Render(_) => "render",
            Stage::Stitch { .. } => "stitch",
            Stage::Warning(w) => {
                println!("warning: {w}");
                return;
            }
        };
        let mut l = last.lock().unwrap();
        if *l != name {
            println!("[{:6.1}s] {name}", t0.elapsed().as_secs_f64());
            *l = name.to_string();
        }
    });
    let out = pipeline::run(&gql, &job, &cancel, progress).await;
    println!("[{:6.1}s] returned", t0.elapsed().as_secs_f64());
    let out = out?;
    println!("[{:6.1}s] done {out:#?}", t0.elapsed().as_secs_f64());
    Ok(())
}

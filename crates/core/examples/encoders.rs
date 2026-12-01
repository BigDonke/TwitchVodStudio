//! Dev test: cargo run --release --example encoders -- [<vod> <chat.json> <out dir>]
//! Lists the encoders that work here. With files, puts the chat beside the VOD once per encoder and container.

use std::path::PathBuf;
use std::sync::Arc;

use tvs_core::chat::{assets, ChatFile};
use tvs_core::encode::{self, EncoderSpec};
use tvs_core::ffmpeg::{self, OutputFormat};
use tvs_core::render::{render_to, RenderOptions, RenderTarget};
use tvs_core::stitch::{layout, ChatSide, Overlay};
use tvs_core::Gql;
use tokio_util::sync::CancellationToken;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let found = encode::detect().await;
    for (c, d) in &found {
        println!("works: {} on {} ({})", c.label(), d.label(), encode::encoder_name(*c, *d));
    }
    let [vod, chat, dir] = &a[..] else { return Ok(()) };
    let chat = Arc::new(ChatFile::load(chat.as_ref())?);
    let gql = Gql::new(tvs_core::http_client());
    let assets = Arc::new(assets::load_assets(&gql, &chat, &Default::default(), |_, _| {}).await?);
    let info = ffmpeg::probe(vod.as_ref()).await?;
    let (cw, ch, filter) = layout(ChatSide::Right, &Overlay::default(), 400, info.width, info.height);
    for (codec, device) in found {
        for format in OutputFormat::ALL {
            let spec = EncoderSpec { codec, device, ..Default::default() };
            if spec.check_format(format).is_some() {
                continue;
            }
            let out = PathBuf::from(dir).join(format!("{}.{}", spec.name(), format.ext()));
            let opts = RenderOptions {
                width: cw,
                height: ch,
                start: Some(chat.video.start),
                end: Some(chat.video.end.min(chat.video.start + info.duration)),
                encoder: spec.clone(),
                output: out.clone(),
                ..Default::default()
            };
            let target = RenderTarget::Compose { video: vod.into(), filter: filter.clone() };
            let t = std::time::Instant::now();
            let r = render_to(chat.clone(), assets.clone(), opts, target, CancellationToken::new(), |_| {}).await;
            let size = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
            println!("{:<12} {:<4} {:>5.1}s {:>6.1} MB {:?}", spec.name(), format.ext(), t.elapsed().as_secs_f64(), size as f64 / 1e6, r.err());
        }
    }
    Ok(())
}

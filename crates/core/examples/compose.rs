//! Dev test: cargo run --release -p tvs-core --example compose -- <video> <chat.json> <out> [left|right|overlay]
//! Puts the chat beside or inside the video with the default look, like the GUI does.

use std::sync::Arc;

use tvs_core::chat::{assets, ChatFile};
use tvs_core::ffmpeg;
use tvs_core::render::{render_to, RenderOptions, RenderTarget};
use tvs_core::stitch::{layout, ChatSide, Overlay};
use tvs_core::Gql;
use tokio_util::sync::CancellationToken;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let side = match a.get(3).map(String::as_str) {
        Some("left") => ChatSide::Left,
        Some("overlay") => ChatSide::Overlay,
        _ => ChatSide::Right,
    };
    let chat = Arc::new(ChatFile::load(a[1].as_ref())?);
    let gql = Gql::new(tvs_core::http_client());
    let assets = assets::load_assets(&gql, &chat, &Default::default(), |_, _| {}).await?;
    for w in &assets.warnings {
        println!("warning: {w}");
    }
    let info = ffmpeg::probe(a[0].as_ref()).await?;
    let overlay = Overlay::default();
    let mut opts = RenderOptions::default();
    let (cw, ch, filter) = layout(side, &overlay, opts.width, info.width, info.height);
    opts.width = cw;
    opts.height = ch;
    opts.start = Some(chat.video.start);
    opts.end = Some(chat.video.end.min(chat.video.start + info.duration));
    opts.output = a[2].clone().into();
    if side == ChatSide::Overlay {
        opts.background_alpha = (overlay.opacity * 2.55).round() as u8;
        opts.outline = (opts.font_size / 10.0).max(1.5);
    }
    let target = RenderTarget::Compose { video: a[0].clone().into(), filter };
    render_to(chat, Arc::new(assets), opts, target, CancellationToken::new(), |_| {}).await
}

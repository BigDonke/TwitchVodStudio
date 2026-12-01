//! Dev test: cargo run --release -p tvs-core --example render -- <chat.json> <out.mp4> [start] [end] [x264]

use std::sync::Arc;

use tvs_core::chat::{assets, ChatFile};
use tvs_core::encode::EncoderSpec;
use tvs_core::render::{self, RenderOptions};
use tvs_core::{util, Gql};
use tokio_util::sync::CancellationToken;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let chat = Arc::new(ChatFile::load(args[0].as_ref())?);
    let gql = Gql::new(tvs_core::http_client());
    let t0 = std::time::Instant::now();
    let a = assets::load_assets(&gql, &chat, &assets::AssetOptions::default(), |_, _| {}).await?;
    println!("assets in {:.1}s, {} warnings", t0.elapsed().as_secs_f64(), a.warnings.len());
    let opts = RenderOptions {
        output: args[1].clone().into(),
        start: args.get(2).and_then(|s| util::parse_time(s)),
        end: args.get(3).and_then(|s| util::parse_time(s)),
        encoder: if args.get(4).is_some_and(|s| s == "x264") { EncoderSpec::cpu() } else { EncoderSpec::default() },
        ..Default::default()
    };
    let t1 = std::time::Instant::now();
    render::render_chat(chat, Arc::new(a), opts, CancellationToken::new(), |p| {
        if p.frame % 1800 == 1 || p.frame == p.total {
            println!("frame {}/{}", p.frame, p.total);
        }
    })
    .await?;
    println!("render in {:.1}s", t1.elapsed().as_secs_f64());
    Ok(())
}

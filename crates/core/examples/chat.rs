//! Dev test: cargo run -p tvs-core --example chat -- <vod url or id> [start] [end] [output.json]

use tvs_core::{chat, util, Gql};
use tokio_util::sync::CancellationToken;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let id = util::parse_video_id(&args[0]).ok_or_else(|| anyhow::anyhow!("bad VOD"))?;
    let gql = Gql::new(tvs_core::http_client());
    let info = gql.video_info(&id).await?;
    let t0 = std::time::Instant::now();
    let last = std::sync::Mutex::new(0usize);
    let file = chat::download_chat(
        &gql,
        &info,
        args.get(1).and_then(|s| util::parse_time(s)),
        args.get(2).and_then(|s| util::parse_time(s)),
        std::env::var("TVS_PAR").ok().and_then(|v| v.parse().ok()).unwrap_or(4),
        &CancellationToken::new(),
        |p| {
            let mut l = last.lock().unwrap();
            if p.comments >= *l + 2000 {
                *l = p.comments;
                println!("{} comments, {:.0}%", p.comments, p.fraction * 100.0);
            }
        },
    )
    .await?;
    println!("{} comments in {:.1}s", file.comments.len(), t0.elapsed().as_secs_f64());
    for c in file.comments.iter().take(5) {
        println!("[{}] {} ({:?}, {:?}): {}", util::format_hms(c.offset), c.user_name, c.color, c.badges.iter().map(|b| &b.set_id).collect::<Vec<_>>(), c.text());
    }
    let emotes = file.comments.iter().flat_map(|c| &c.fragments).filter(|f| f.emote.is_some()).count();
    println!("twitch emote fragments: {emotes}");
    if let Some(out) = args.get(3) {
        file.save(out.as_ref())?;
        println!("saved {out}");
    }
    Ok(())
}

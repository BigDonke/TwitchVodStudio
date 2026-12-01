//! Dev test: cargo run -p tvs-core --example assets -- <chat.json>

use tvs_core::chat::{assets, ChatFile};
use tvs_core::Gql;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let path = std::env::args().nth(1).expect("chat.json");
    let chat = ChatFile::load(path.as_ref())?;
    let gql = Gql::new(tvs_core::http_client());
    let t0 = std::time::Instant::now();
    let a = assets::load_assets(&gql, &chat, &assets::AssetOptions::default(), |_, _| {}).await?;
    let animated = a.named.values().chain(a.twitch.values()).filter(|e| e.image.is_animated()).count();
    println!(
        "{:.1}s: {} third-party, {} twitch emotes ({} animated), {} badges, zero-width {:?}",
        t0.elapsed().as_secs_f64(),
        a.named.len(),
        a.twitch.len(),
        animated,
        a.badges.len(),
        a.named.iter().filter(|(_, e)| e.zero_width).map(|(n, _)| n).collect::<Vec<_>>()
    );
    for w in &a.warnings {
        println!("warning: {w}");
    }
    Ok(())
}

//! Dev test: cargo run -p tvs-core --example list -- <channel> [ARCHIVE|HIGHLIGHT|UPLOAD]

use tvs_core::Gql;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let gql = Gql::new(tvs_core::http_client());
    let videos = gql.channel_videos(&args[0], args.get(1).map(String::as_str), 5, None).await?.items;
    for v in videos {
        println!("{} {:?} {} {}s {}", v.id, v.broadcast_type, v.created_at, v.length_seconds, v.title);
    }
    Ok(())
}

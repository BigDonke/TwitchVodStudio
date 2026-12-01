//! Dev test: cargo run -p tvs-core --example vod -- <vod url or id> [quality] [start] [end] [output]

use std::path::PathBuf;

use tvs_core::{download, playlist, util, Gql};
use tokio_util::sync::CancellationToken;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let id = util::parse_video_id(args.first().map(String::as_str).unwrap_or_default())
        .ok_or_else(|| anyhow::anyhow!("pass a VOD URL or ID"))?;
    let http = tvs_core::http_client();
    let gql = Gql::new(http.clone());

    let info = gql.video_info(&id).await?;
    println!("{} | {:?} | {} | {}s", info.title, info.broadcast_type, info.created_at, info.length_seconds);
    let qualities = playlist::probe_qualities(&http, &info).await?;
    for q in &qualities {
        println!("  {:<10} {:?} {}", q.folder, q.container, q.describe(q.duration));
    }
    let Some(wanted) = args.get(1) else { return Ok(()) };
    let q = qualities.iter().find(|q| &q.folder == wanted).ok_or_else(|| anyhow::anyhow!("no quality {wanted}"))?;

    let job = download::VodJob {
        playlist_url: q.playlist_url.clone(),
        output: args.get(4).map(PathBuf::from).unwrap_or_else(|| format!("{}.mp4", util::sanitize_filename(&info.title)).into()),
        start: args.get(2).and_then(|s| util::parse_time(s)),
        end: args.get(3).and_then(|s| util::parse_time(s)),
        threads: 16,
        title: Some(info.title.clone()),
    };
    let t0 = std::time::Instant::now();
    download::download_vod(&http, &job, &CancellationToken::new(), |p| match p {
        download::VodProgress::Segments { done, total, bytes } if done == total || done % 20 == 0 => {
            println!("segments {done}/{total} {:.1} MB", bytes as f64 / 1e6)
        }
        download::VodProgress::Remux { .. } | download::VodProgress::Segments { .. } => {}
        other => println!("{other:?}"),
    })
    .await?;
    println!("done in {:.1}s -> {}", t0.elapsed().as_secs_f64(), job.output.display());
    Ok(())
}

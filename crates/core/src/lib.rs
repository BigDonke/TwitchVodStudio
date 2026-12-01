pub mod chat;
pub mod clip;
pub mod download;
pub mod encode;
pub mod ffmpeg;
pub mod gql;
pub mod playlist;
pub mod pipeline;
pub mod render;
pub mod stitch;
pub mod throttle;
pub mod util;

pub use gql::{BroadcastType, Gql, VideoInfo};

/// Shared HTTP client with sane timeouts.
pub fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(60))
        .pool_max_idle_per_host(32)
        .build()
        .expect("reqwest client")
}

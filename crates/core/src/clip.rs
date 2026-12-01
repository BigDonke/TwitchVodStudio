//! Clips. GQL gives signed MP4 links without a user token. Clip chat is the
//! chat of the VOD the clip was cut from, over the clip's range.

use std::path::Path;

use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Utc};
use futures::StreamExt;
use serde::Deserialize;
use serde_json::json;
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

use crate::ffmpeg::{self, OutputFormat};
use crate::gql::{list_client, next_cursor, Game, Gql, Owner, Page, WEB_CLIENT_ID};

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipQuality {
    /// Height as text, for example `1080`.
    pub quality: String,
    pub frame_rate: f64,
    #[serde(rename = "sourceURL")]
    pub source_url: String,
}

impl ClipQuality {
    pub fn label(&self) -> String {
        format!("{}p{:.0}", self.quality, self.frame_rate)
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct AccessToken {
    pub signature: String,
    pub value: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ClipVideo {
    pub id: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipInfo {
    pub id: String,
    pub slug: String,
    pub title: String,
    pub created_at: DateTime<Utc>,
    pub duration_seconds: f64,
    pub view_count: Option<u64>,
    #[serde(rename = "thumbnailURL")]
    pub thumbnail_url: Option<String>,
    pub broadcaster: Option<Owner>,
    pub game: Option<Game>,
    /// The VOD the clip comes from. None once that VOD is deleted.
    pub video: Option<ClipVideo>,
    pub video_offset_seconds: Option<f64>,
    /// Best first.
    #[serde(default)]
    pub video_qualities: Vec<ClipQuality>,
    pub playback_access_token: Option<AccessToken>,
}

impl ClipInfo {
    /// Signed download link for one quality. Without the signature the CDN answers 401.
    pub fn download_url(&self, quality: &ClipQuality) -> Result<String> {
        let token = self.playback_access_token.as_ref().ok_or_else(|| anyhow!("clip has no access token"))?;
        let mut url = url::Url::parse(&quality.source_url)?;
        url.query_pairs_mut().append_pair("sig", &token.signature).append_pair("token", &token.value);
        Ok(url.into())
    }

    /// VOD id and the clip's range inside it, when the VOD still exists.
    pub fn vod_range(&self) -> Option<(String, f64, f64)> {
        let (video, offset) = (self.video.as_ref()?, self.video_offset_seconds?);
        Some((video.id.clone(), offset, offset + self.duration_seconds))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ClipPeriod {
    LastDay,
    #[default]
    LastWeek,
    LastMonth,
    AllTime,
}

impl ClipPeriod {
    pub const ALL: [ClipPeriod; 4] = [ClipPeriod::LastDay, ClipPeriod::LastWeek, ClipPeriod::LastMonth, ClipPeriod::AllTime];
    pub fn gql(self) -> &'static str {
        match self {
            ClipPeriod::LastDay => "LAST_DAY",
            ClipPeriod::LastWeek => "LAST_WEEK",
            ClipPeriod::LastMonth => "LAST_MONTH",
            ClipPeriod::AllTime => "ALL_TIME",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            ClipPeriod::LastDay => "Last day",
            ClipPeriod::LastWeek => "Last week",
            ClipPeriod::LastMonth => "Last month",
            ClipPeriod::AllTime => "All time",
        }
    }
}

const CLIP_FIELDS: &str = "id slug title createdAt durationSeconds viewCount thumbnailURL \
     broadcaster { id login displayName } game { name } video { id } videoOffsetSeconds \
     videoQualities { quality frameRate sourceURL } \
     playbackAccessToken(params: {platform: \"web\", playerBackend: \"mediaplayer\", playerType: \"site\"}) { signature value }";

impl Gql {
    pub async fn clip_info(&self, slug: &str) -> Result<ClipInfo> {
        let body = json!({
            "query": format!("query($slug: ID!) {{ clip(slug: $slug) {{ {CLIP_FIELDS} }} }}"),
            "variables": { "slug": slug },
        });
        let data = self.request(WEB_CLIENT_ID, &body).await?;
        let clip = data.get("clip").filter(|v| !v.is_null()).ok_or_else(|| anyhow!("clip {slug} not found"))?;
        serde_json::from_value(clip.clone()).context("unexpected clip info shape")
    }

    /// Most viewed clips of a channel in a period. Twitch only accepts the views
    /// sort here. `first` is at most 100. `offset` is how many came before, it
    /// stands in for the cursor Twitch often leaves out.
    pub async fn channel_clips(
        &self,
        login: &str,
        period: ClipPeriod,
        first: u32,
        after: Option<&str>,
        offset: usize,
    ) -> Result<Page<ClipInfo>> {
        let body = json!({
            "query": format!(
                "query($login: String!, $first: Int!, $period: ClipsPeriod, $after: Cursor) {{ user(login: $login) {{ \
                 clips(first: $first, after: $after, criteria: {{period: $period, sort: VIEWS_DESC}}) {{ \
                 pageInfo {{ hasNextPage }} edges {{ cursor node {{ {CLIP_FIELDS} }} }} }} }} }}"
            ),
            "variables": { "login": login, "first": first, "period": period.gql(), "after": after },
        });
        let data = self.request(list_client(after), &body).await?;
        let user = data.get("user").filter(|v| !v.is_null()).ok_or_else(|| anyhow!("channel {login} not found"))?;
        let edges = user["clips"]["edges"].as_array().cloned().unwrap_or_default();
        let items = edges
            .into_iter()
            .map(|e| serde_json::from_value(e["node"].clone()).context("unexpected clip shape"))
            .collect::<Result<Vec<ClipInfo>>>()?;
        Ok(Page { next: next_cursor(&user["clips"], offset + items.len()), items })
    }
}

#[derive(Debug, Clone)]
pub enum ClipProgress {
    Download { bytes: u64, total: Option<u64> },
    Remux,
    Done,
}

/// Downloads the clip and remuxes it into `output`'s container. Nothing is re-encoded.
pub async fn download_clip(
    http: &reqwest::Client,
    url: &str,
    output: &Path,
    title: Option<&str>,
    cancel: &CancellationToken,
    on_progress: impl Fn(ClipProgress),
) -> Result<()> {
    let name = output.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let part = output.with_file_name(format!(".{name}.part.mp4"));
    let resp = http.get(url).send().await?.error_for_status().context("clip download failed")?;
    let total = resp.content_length();
    let mut file = tokio::fs::File::create(&part).await?;
    let mut body = resp.bytes_stream();
    let mut bytes = 0u64;
    on_progress(ClipProgress::Download { bytes, total });
    loop {
        let chunk = tokio::select! {
            _ = cancel.cancelled() => {
                drop(file);
                tokio::fs::remove_file(&part).await.ok();
                bail!("cancelled");
            }
            c = body.next() => c,
        };
        let Some(chunk) = chunk else { break };
        let chunk = chunk.context("clip download broke off")?;
        file.write_all(&chunk).await?;
        bytes += chunk.len() as u64;
        on_progress(ClipProgress::Download { bytes, total });
        crate::throttle::take(chunk.len() as u64).await;
    }
    file.flush().await?;
    drop(file);

    on_progress(ClipProgress::Remux);
    let mut args: Vec<String> = vec!["-i".into(), part.to_string_lossy().into_owned()];
    args.extend(["-map", "0:v?", "-map", "0:a?", "-c", "copy"].map(String::from));
    args.extend(OutputFormat::from_path(output).mux_args());
    if let Some(t) = title {
        args.extend(["-metadata".into(), format!("title={t}")]);
    }
    args.push(output.to_string_lossy().into_owned());
    let result = ffmpeg::run(&args, cancel, |_| {}).await;
    tokio::fs::remove_file(&part).await.ok();
    result?;
    on_progress(ClipProgress::Done);
    Ok(())
}

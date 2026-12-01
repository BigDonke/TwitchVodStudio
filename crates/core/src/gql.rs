//! Twitch GQL calls. No user token, only public client IDs.

use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{json, Value};

pub const GQL_URL: &str = "https://gql.twitch.tv/gql";
/// Twitch web client ID. Used for video info, VOD lists and badges.
pub const WEB_CLIENT_ID: &str = "kimne78kx3ncx6brgo4mv6wki5h1ko";
/// Cursor pages fail the integrity check with the web ID, this one passes.
/// Used for chat pages and for later pages of the video and clip lists.
pub const CHAT_CLIENT_ID: &str = "kd1unb4b3q4t58fwlpcbzcbnm76a8fp";

/// One page of a list. `next` is the cursor for the following page.
#[derive(Debug, Clone)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next: Option<String>,
}

/// Errors worth sending the same request again for. Integrity and query errors are not.
fn is_transient(e: &anyhow::Error) -> bool {
    let text = format!("{e:#}").to_lowercase();
    ["service error", "server error", "service unavailable", "timeout", "timed out", "gql request failed", "502", "503", "504"]
        .iter()
        .any(|k| text.contains(k))
}

/// Client ID for a list request. First pages work with the web ID, cursor pages need the other one.
pub fn list_client(after: Option<&str>) -> &'static str {
    if after.is_some() { CHAT_CLIENT_ID } else { WEB_CLIENT_ID }
}

/// Cursor after the last edge. Twitch leaves most clip cursors null, then the
/// offset works, base64 of the item count (`MTAw` is `100`).
pub fn next_cursor(list: &Value, offset: usize) -> Option<String> {
    if !list["pageInfo"]["hasNextPage"].as_bool().unwrap_or(false) {
        return None;
    }
    let edges = list["edges"].as_array()?;
    let last = edges.last()?["cursor"].as_str().map(String::from);
    Some(last.unwrap_or_else(|| base64(offset.to_string().as_bytes())))
}

fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn cursor_base64() {
        assert_eq!(super::base64(b"100"), "MTAw");
        assert_eq!(super::base64(b"1100"), "MTEwMA==");
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum BroadcastType {
    Archive,
    Highlight,
    Upload,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Owner {
    pub id: String,
    pub login: String,
    pub display_name: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Game {
    pub name: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoInfo {
    pub id: String,
    pub title: String,
    pub broadcast_type: BroadcastType,
    pub created_at: DateTime<Utc>,
    pub length_seconds: u64,
    #[serde(rename = "seekPreviewsURL")]
    pub seek_previews_url: Option<String>,
    #[serde(rename = "previewThumbnailURL")]
    pub preview_thumbnail_url: Option<String>,
    pub view_count: Option<u64>,
    pub owner: Option<Owner>,
    pub game: Option<Game>,
}

const VIDEO_FIELDS: &str = "id title broadcastType createdAt lengthSeconds seekPreviewsURL \
     previewThumbnailURL(width: 320, height: 180) viewCount \
     owner { id login displayName } game { name }";

#[derive(Clone)]
pub struct Gql {
    http: reqwest::Client,
}

impl Gql {
    pub fn new(http: reqwest::Client) -> Self {
        Self { http }
    }

    pub fn http(&self) -> &reqwest::Client {
        &self.http
    }

    /// Sends one GQL request and returns `data`. GQL errors become `Err`.
    /// Like `request_once`, but retries errors that Twitch throws now and then.
    /// Paging a channel with 1100 clips hit "service error" on about one page in thirty,
    /// and the same page worked when sent again.
    pub async fn request(&self, client_id: &str, body: &Value) -> Result<Value> {
        let mut attempt = 0;
        loop {
            match self.request_once(client_id, body).await {
                Err(e) if attempt < 4 && is_transient(&e) => {
                    attempt += 1;
                    tokio::time::sleep(std::time::Duration::from_millis(400 * attempt)).await;
                }
                r => return r,
            }
        }
    }

    /// Sends one GQL request and returns `data`. GQL errors become `Err`.
    pub async fn request_once(&self, client_id: &str, body: &Value) -> Result<Value> {
        let resp: Value = self
            .http
            .post(GQL_URL)
            .header("Client-ID", client_id)
            .json(body)
            .send()
            .await
            .context("GQL request failed")?
            .error_for_status()?
            .json()
            .await
            .context("GQL response is not JSON")?;
        if let Some(errors) = resp.get("errors").and_then(Value::as_array) {
            if !errors.is_empty() {
                bail!("GQL error: {}", Value::Array(errors.clone()));
            }
        }
        resp.get("data").cloned().ok_or_else(|| anyhow!("GQL response has no data"))
    }

    pub async fn video_info(&self, video_id: &str) -> Result<VideoInfo> {
        let body = json!({
            "query": format!("query($id: ID!) {{ video(id: $id) {{ {VIDEO_FIELDS} }} }}"),
            "variables": { "id": video_id },
        });
        let data = self.request(WEB_CLIENT_ID, &body).await?;
        let video = data.get("video").filter(|v| !v.is_null());
        let video = video.ok_or_else(|| anyhow!("VOD {video_id} not found"))?;
        serde_json::from_value(video.clone()).context("unexpected video info shape")
    }

    /// Videos of a channel, newest first. `kind` None means all types. `first` is at most 100.
    pub async fn channel_videos(
        &self,
        login: &str,
        kind: Option<&str>,
        first: u32,
        after: Option<&str>,
    ) -> Result<Page<VideoInfo>> {
        let body = json!({
            "query": format!(
                "query($login: String!, $first: Int!, $type: BroadcastType, $after: Cursor) {{ \
                 user(login: $login) {{ videos(first: $first, type: $type, sort: TIME, after: $after) {{ \
                 pageInfo {{ hasNextPage }} edges {{ cursor node {{ {VIDEO_FIELDS} }} }} }} }} }}"
            ),
            "variables": { "login": login, "first": first, "type": kind, "after": after },
        });
        let data = self.request(list_client(after), &body).await?;
        let user = data.get("user").filter(|v| !v.is_null());
        let user = user.ok_or_else(|| anyhow!("channel {login} not found"))?;
        let edges = user["videos"]["edges"].as_array().cloned().unwrap_or_default();
        let items = edges
            .into_iter()
            .map(|e| serde_json::from_value(e["node"].clone()).context("unexpected video shape"))
            .collect::<Result<Vec<VideoInfo>>>()?;
        Ok(Page { next: next_cursor(&user["videos"], items.len()), items })
    }
}

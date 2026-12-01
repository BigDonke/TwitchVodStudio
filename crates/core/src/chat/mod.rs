//! VOD chat download and the JSON file format we save it in.

pub mod assets;

use std::collections::HashSet;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use futures::future::try_join_all;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use crate::gql::{Gql, VideoInfo, CHAT_CLIENT_ID};

const COMMENTS_HASH: &str = "b70a3591ff0f4e0313d126c6a1502d79a1c02baebb288227c582044aa76adf6a";
/// Ranges shorter than this are not split further.
const MIN_RANGE_SECS: f64 = 600.0;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatFile {
    pub version: u32,
    pub video: ChatVideo,
    pub comments: Vec<Comment>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatVideo {
    pub id: String,
    pub title: String,
    pub channel_id: String,
    pub channel_login: String,
    pub channel_name: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub length: f64,
    /// Downloaded range, seconds from the VOD start.
    pub start: f64,
    pub end: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Comment {
    pub id: String,
    /// Seconds from the VOD start.
    pub offset: f64,
    pub user_id: String,
    pub user_login: String,
    pub user_name: String,
    /// `#RRGGBB`, None when the user never picked one.
    pub color: Option<String>,
    pub badges: Vec<Badge>,
    pub fragments: Vec<Fragment>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Badge {
    pub set_id: String,
    pub version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Fragment {
    pub text: String,
    /// Twitch emote ID when this fragment is a Twitch emote.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub emote: Option<String>,
}

impl Comment {
    pub fn text(&self) -> String {
        self.fragments.iter().map(|f| f.text.as_str()).collect()
    }
}

impl ChatFile {
    pub fn save(&self, path: &Path) -> Result<()> {
        let f = std::io::BufWriter::new(std::fs::File::create(path)?);
        serde_json::to_writer(f, self)?;
        Ok(())
    }

    pub fn load(path: &Path) -> Result<Self> {
        let f = std::io::BufReader::new(std::fs::File::open(path)?);
        serde_json::from_reader(f).with_context(|| format!("{} is not a chat file", path.display()))
    }
}

#[derive(Debug, Clone)]
pub struct ChatProgress {
    pub comments: usize,
    /// 0.0 to 1.0, how much of the time range is covered.
    pub fraction: f64,
}

/// Downloads chat for `[start, end]` (seconds). Long ranges are split and paged in parallel.
pub async fn download_chat(
    gql: &Gql,
    info: &VideoInfo,
    start: Option<f64>,
    end: Option<f64>,
    parallel: usize,
    cancel: &CancellationToken,
    on_progress: impl Fn(ChatProgress) + Send + Sync,
) -> Result<ChatFile> {
    let length = info.length_seconds as f64;
    let start = start.unwrap_or(0.0).max(0.0);
    let end = end.unwrap_or(length).min(length.max(start));
    if end <= start {
        bail!("end time must be after start time");
    }

    let chunks = (((end - start) / MIN_RANGE_SECS).ceil() as usize).clamp(1, parallel.max(1));
    let step = (end - start) / chunks as f64;
    let covered = Mutex::new(vec![0.0f64; chunks]);
    let count = Mutex::new(0usize);
    let report = |chunk: usize, secs: f64, new: usize| {
        let fraction = {
            let mut c = covered.lock().unwrap();
            c[chunk] = secs.min(step);
            c.iter().sum::<f64>() / (end - start)
        };
        let comments = {
            let mut n = count.lock().unwrap();
            *n += new;
            *n
        };
        on_progress(ChatProgress { comments, fraction });
    };

    let tasks = (0..chunks).map(|i| {
        let (from, to) = (start + step * i as f64, if i + 1 == chunks { end } else { start + step * (i + 1) as f64 });
        let report = &report;
        async move {
            download_range(gql, &info.id, from, to, cancel, |secs, n| report(i, secs - from, n)).await
        }
    });
    let parts = try_join_all(tasks).await?;

    let mut seen = HashSet::new();
    let mut comments: Vec<Comment> =
        parts.into_iter().flatten().filter(|c| seen.insert(c.id.clone())).collect();
    comments.sort_by(|a, b| a.offset.total_cmp(&b.offset));

    let owner = info.owner.clone();
    Ok(ChatFile {
        version: 1,
        video: ChatVideo {
            id: info.id.clone(),
            title: info.title.clone(),
            channel_id: owner.as_ref().map(|o| o.id.clone()).unwrap_or_default(),
            channel_login: owner.as_ref().map(|o| o.login.clone()).unwrap_or_default(),
            channel_name: owner.as_ref().map(|o| o.display_name.clone()).unwrap_or_default(),
            created_at: info.created_at,
            length,
            start,
            end,
        },
        comments,
    })
}

/// Pages one range. The first page is offset-based, the rest follow the cursor.
async fn download_range(
    gql: &Gql,
    video_id: &str,
    from: f64,
    to: f64,
    cancel: &CancellationToken,
    progress: impl Fn(f64, usize),
) -> Result<Vec<Comment>> {
    let mut out = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        if cancel.is_cancelled() {
            bail!("cancelled");
        }
        let variables = match &cursor {
            None => json!({ "videoID": video_id, "contentOffsetSeconds": from.floor() as u64 }),
            Some(c) => json!({ "videoID": video_id, "cursor": c }),
        };
        let body = json!({
            "operationName": "VideoCommentsByOffsetOrCursor",
            "variables": variables,
            "extensions": { "persistedQuery": { "version": 1, "sha256Hash": COMMENTS_HASH } },
        });
        // A cursor page only exists because the previous page said there is more
        let data = request_with_retry(gql, &body, cursor.is_some()).await?;
        let comments = &data["video"]["comments"];
        let edges = comments["edges"].as_array().cloned().unwrap_or_default();
        let Some(last) = edges.last() else { break };
        cursor = last["cursor"].as_str().map(String::from);

        let mut latest = from;
        let mut added = 0;
        for edge in &edges {
            let Some(c) = parse_comment(&edge["node"]) else { continue };
            latest = latest.max(c.offset);
            if c.offset >= from && c.offset < to {
                out.push(c);
                added += 1;
            }
        }
        progress(latest, added);
        if latest >= to || !comments["pageInfo"]["hasNextPage"].as_bool().unwrap_or(false) || cursor.is_none() {
            break;
        }
    }
    progress(to, 0);
    Ok(out)
}

/// Twitch answers some requests under load with a null comment list, or with an
/// empty page in the middle of the chat. Both are retried. Giving up is an error,
/// so the chat is never silently cut short.
async fn request_with_retry(gql: &Gql, body: &Value, expect_comments: bool) -> Result<Value> {
    let mut last = None;
    for attempt in 0..8u32 {
        match gql.request_once(CHAT_CLIENT_ID, body).await {
            Ok(data) => {
                let comments = &data["video"]["comments"];
                let empty = comments["edges"].as_array().is_none_or(|e| e.is_empty());
                if comments.is_null() {
                    last = Some(anyhow::anyhow!("null comment list"));
                } else if expect_comments && empty {
                    last = Some(anyhow::anyhow!("empty page in the middle of the chat"));
                } else {
                    return Ok(data);
                }
            }
            Err(e) => last = Some(e),
        }
        if std::env::var_os("TVS_DEBUG").is_some() {
            eprintln!("chat retry {attempt}: {:?}", last);
        }
        tokio::time::sleep(Duration::from_millis(500 * 2u64.pow(attempt.min(4)))).await;
    }
    Err(last.unwrap().context("chat request kept failing"))
}

fn parse_comment(node: &Value) -> Option<Comment> {
    let commenter = &node["commenter"];
    let msg = &node["message"];
    let s = |v: &Value| v.as_str().unwrap_or_default().to_string();
    Some(Comment {
        id: node["id"].as_str()?.to_string(),
        offset: node["contentOffsetSeconds"].as_f64()?,
        user_id: s(&commenter["id"]),
        user_login: s(&commenter["login"]),
        user_name: commenter["displayName"].as_str().map(String::from).unwrap_or_else(|| "[deleted]".into()),
        color: msg["userColor"].as_str().filter(|c| !c.is_empty()).map(String::from),
        badges: msg["userBadges"]
            .as_array()
            .map(|b| {
                b.iter()
                    .filter(|b| b["setID"].is_string())
                    .map(|b| Badge { set_id: s(&b["setID"]), version: s(&b["version"]) })
                    .collect()
            })
            .unwrap_or_default(),
        fragments: msg["fragments"]
            .as_array()
            .map(|f| {
                f.iter()
                    .map(|f| Fragment {
                        text: s(&f["text"]),
                        emote: f["emote"]["emoteID"].as_str().map(String::from),
                    })
                    .collect()
            })
            .unwrap_or_default(),
    })
}

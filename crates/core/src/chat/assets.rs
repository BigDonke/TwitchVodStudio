//! Emotes (Twitch, BTTV, FFZ, 7TV) and Twitch badges for a chat file.
//! Only images that appear in the chat are downloaded. Raw files are cached on disk.

use std::collections::{HashMap, HashSet};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{bail, Context, Result};
use futures::{stream, StreamExt};
use image::{AnimationDecoder, RgbaImage};
use serde_json::{json, Value};

use super::ChatFile;
use crate::gql::{Gql, WEB_CLIENT_ID};

/// A decoded image, one frame for static images.
#[derive(Debug)]
pub struct Image {
    pub frames: Vec<RgbaImage>,
    /// Display time of each frame in ms, same length as `frames`.
    pub delays: Vec<u32>,
}

impl Image {
    pub fn is_animated(&self) -> bool {
        self.frames.len() > 1
    }
    pub fn width(&self) -> u32 {
        self.frames[0].width()
    }
    pub fn height(&self) -> u32 {
        self.frames[0].height()
    }
}

#[derive(Debug, Clone)]
pub struct Emote {
    pub image: Arc<Image>,
    /// Drawn on top of the previous emote instead of next to it.
    pub zero_width: bool,
}

#[derive(Default)]
pub struct ChatAssets {
    /// Third-party emotes by the word that triggers them.
    pub named: HashMap<String, Emote>,
    /// Twitch emotes by emote ID.
    pub twitch: HashMap<String, Emote>,
    /// Badges by `(set_id, version)`.
    pub badges: HashMap<(String, String), Arc<Image>>,
    /// Sources that failed to load. The render continues without them.
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct AssetOptions {
    pub bttv: bool,
    pub ffz: bool,
    pub stv: bool,
    pub badges: bool,
    pub cache_dir: PathBuf,
}

impl Default for AssetOptions {
    fn default() -> Self {
        Self { bttv: true, ffz: true, stv: true, badges: true, cache_dir: default_cache_dir() }
    }
}

pub fn default_cache_dir() -> PathBuf {
    dirs::cache_dir().unwrap_or_else(std::env::temp_dir).join("TwitchVodStudio").join("images")
}

/// BTTV has no zero-width flag in its API, this list matches TwitchDownloader.
const BTTV_ZERO_WIDTH: &[&str] = &["SoSnowy", "IceCold", "SantaHat", "TopHat", "ReinDeer", "CandyCane", "cvMask", "cvHazmat"];

struct Wanted {
    key: String,
    url: String,
}

pub async fn load_assets(
    gql: &Gql,
    chat: &ChatFile,
    opts: &AssetOptions,
    on_progress: impl Fn(usize, usize),
) -> Result<ChatAssets> {
    let http = gql.http();
    let channel_id = chat.video.channel_id.as_str();
    let mut assets = ChatAssets::default();

    // Words that could be third-party emotes, and the Twitch emote IDs in use
    let mut words = HashSet::new();
    let mut twitch_ids = HashSet::new();
    let mut badge_keys = HashSet::new();
    for c in &chat.comments {
        for f in &c.fragments {
            match &f.emote {
                Some(id) => {
                    twitch_ids.insert(id.clone());
                }
                None => words.extend(f.text.split_whitespace().map(String::from)),
            }
        }
        for b in &c.badges {
            badge_keys.insert((b.set_id.clone(), b.version.clone()));
        }
    }

    // name -> (cache key, url, zero width). Later sources override earlier ones.
    let mut third: HashMap<String, (String, String, bool)> = HashMap::new();
    let sources: [(bool, &str, _); 3] = [
        (opts.ffz, "FFZ", ffz_emotes(http, channel_id).await),
        (opts.bttv, "BTTV", bttv_emotes(http, channel_id).await),
        (opts.stv, "7TV", stv_emotes(http, channel_id).await),
    ];
    for (enabled, name, list) in sources {
        if !enabled {
            continue;
        }
        match list {
            Ok(list) => third.extend(list.into_iter().map(|(n, k, u, z)| (n, (k, u, z)))),
            Err(e) => assets.warnings.push(format!("{name} emotes failed: {e:#}")),
        }
    }
    third.retain(|name, _| words.contains(name));

    let mut badge_urls = HashMap::new();
    if opts.badges {
        match badge_list(gql, channel_id).await {
            Ok(list) => badge_urls = list,
            Err(e) => assets.warnings.push(format!("badges failed: {e:#}")),
        }
        badge_urls.retain(|k, _| badge_keys.contains(k));
    }

    let mut wanted: Vec<Wanted> = Vec::new();
    for (key, url, _) in third.values() {
        wanted.push(Wanted { key: key.clone(), url: url.clone() });
    }
    for id in &twitch_ids {
        let url = format!("https://static-cdn.jtvnw.net/emoticons/v2/{id}/default/dark/2.0");
        wanted.push(Wanted { key: format!("twitch_{id}"), url });
    }
    for ((set, ver), url) in &badge_urls {
        wanted.push(Wanted { key: format!("badge_{set}_{ver}"), url: url.clone() });
    }
    wanted.sort_by(|a, b| a.key.cmp(&b.key));
    wanted.dedup_by(|a, b| a.key == b.key);

    std::fs::create_dir_all(&opts.cache_dir)?;
    let total = wanted.len();
    let mut images: HashMap<String, Arc<Image>> = HashMap::new();
    let mut done = 0;
    let mut results = stream::iter(wanted)
        .map(|w| async move {
            let r = fetch_image(http, &opts.cache_dir, &w).await;
            (w.key, r)
        })
        .buffer_unordered(16);
    while let Some((key, r)) = results.next().await {
        done += 1;
        on_progress(done, total);
        match r {
            Ok(img) => {
                images.insert(key, Arc::new(img));
            }
            Err(e) => assets.warnings.push(format!("{key}: {e:#}")),
        }
    }

    for (name, (key, _, zero_width)) in third {
        if let Some(img) = images.get(&key) {
            assets.named.insert(name, Emote { image: img.clone(), zero_width });
        }
    }
    for id in twitch_ids {
        if let Some(img) = images.get(&format!("twitch_{id}")) {
            assets.twitch.insert(id, Emote { image: img.clone(), zero_width: false });
        }
    }
    for (set, ver) in badge_urls.into_keys() {
        if let Some(img) = images.get(&format!("badge_{set}_{ver}")) {
            assets.badges.insert((set, ver), img.clone());
        }
    }
    Ok(assets)
}

async fn fetch_image(http: &reqwest::Client, cache_dir: &Path, w: &Wanted) -> Result<Image> {
    let path = cache_dir.join(sanitize_key(&w.key));
    let bytes = match tokio::fs::read(&path).await {
        Ok(b) if !b.is_empty() => b,
        _ => {
            let b = http.get(&w.url).send().await?.error_for_status()?.bytes().await?.to_vec();
            tokio::fs::write(&path, &b).await.ok();
            b
        }
    };
    tokio::task::spawn_blocking(move || decode(&bytes)).await?
}

fn sanitize_key(key: &str) -> String {
    key.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).collect()
}

/// Decodes PNG, GIF or WebP, animated or not.
pub fn decode(bytes: &[u8]) -> Result<Image> {
    let frames: Vec<image::Frame> = if bytes.starts_with(b"GIF8") {
        image::codecs::gif::GifDecoder::new(Cursor::new(bytes))?.into_frames().collect_frames()?
    } else if bytes.len() > 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        let dec = image::codecs::webp::WebPDecoder::new(Cursor::new(bytes))?;
        if dec.has_animation() {
            dec.into_frames().collect_frames()?
        } else {
            let img = image::DynamicImage::from_decoder(dec)?.to_rgba8();
            vec![image::Frame::new(img)]
        }
    } else {
        let img = image::load_from_memory(bytes).context("unknown image format")?.to_rgba8();
        vec![image::Frame::new(img)]
    };
    if frames.is_empty() {
        bail!("image has no frames");
    }
    let mut out = Image { frames: Vec::with_capacity(frames.len()), delays: Vec::with_capacity(frames.len()) };
    for f in frames {
        let (n, d) = f.delay().numer_denom_ms();
        let ms = if d == 0 { 0 } else { n / d };
        // Browsers show very short GIF delays as 100 ms, do the same
        out.delays.push(if ms < 20 { 100 } else { ms });
        out.frames.push(f.into_buffer());
    }
    Ok(out)
}

type EmoteList = Vec<(String, String, String, bool)>; // name, cache key, url, zero width

async fn get_json(http: &reqwest::Client, url: &str) -> Result<Option<Value>> {
    let resp = http.get(url).send().await?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None); // channel not registered with this service
    }
    Ok(Some(resp.error_for_status()?.json().await?))
}

async fn bttv_emotes(http: &reqwest::Client, channel_id: &str) -> Result<EmoteList> {
    let mut all: Vec<Value> = Vec::new();
    if let Some(Value::Array(g)) = get_json(http, "https://api.betterttv.net/3/cached/emotes/global").await? {
        all.extend(g);
    }
    if let Some(c) = get_json(http, &format!("https://api.betterttv.net/3/cached/users/twitch/{channel_id}")).await? {
        for key in ["channelEmotes", "sharedEmotes"] {
            all.extend(c[key].as_array().cloned().unwrap_or_default());
        }
    }
    Ok(all
        .iter()
        .filter_map(|e| {
            let (id, code) = (e["id"].as_str()?, e["code"].as_str()?);
            let url = format!("https://cdn.betterttv.net/emote/{id}/2x");
            Some((code.to_string(), format!("bttv_{id}"), url, BTTV_ZERO_WIDTH.contains(&code)))
        })
        .collect())
}

async fn ffz_emotes(http: &reqwest::Client, channel_id: &str) -> Result<EmoteList> {
    let mut all: Vec<Value> = Vec::new();
    for url in [
        "https://api.betterttv.net/3/cached/frankerfacez/emotes/global".to_string(),
        format!("https://api.betterttv.net/3/cached/frankerfacez/users/twitch/{channel_id}"),
    ] {
        if let Some(Value::Array(list)) = get_json(http, &url).await? {
            all.extend(list);
        }
    }
    Ok(all
        .iter()
        .filter_map(|e| {
            let id = e["id"].as_u64().map(|i| i.to_string()).or_else(|| e["id"].as_str().map(String::from))?;
            let code = e["code"].as_str()?;
            let url = if e["animated"].as_bool().unwrap_or(false) {
                format!("https://cdn.betterttv.net/frankerfacez_emote/{id}/animated/2")
            } else {
                format!("https://cdn.betterttv.net/frankerfacez_emote/{id}/2")
            };
            Some((code.to_string(), format!("ffz_{id}"), url, false))
        })
        .collect())
}

async fn stv_emotes(http: &reqwest::Client, channel_id: &str) -> Result<EmoteList> {
    let mut all: Vec<Value> = Vec::new();
    if let Some(g) = get_json(http, "https://7tv.io/v3/emote-sets/global").await? {
        all.extend(g["emotes"].as_array().cloned().unwrap_or_default());
    }
    if let Some(u) = get_json(http, &format!("https://7tv.io/v3/users/twitch/{channel_id}")).await? {
        let set_emotes = &u["emote_set"]["emotes"];
        if let Some(list) = set_emotes.as_array() {
            all.extend(list.iter().cloned());
        } else if let Some(set_id) = u["emote_set_id"].as_str().or(u["emote_set"]["id"].as_str()) {
            if let Some(set) = get_json(http, &format!("https://7tv.io/v3/emote-sets/{set_id}")).await? {
                all.extend(set["emotes"].as_array().cloned().unwrap_or_default());
            }
        }
    }
    const PRIVATE: u64 = 1;
    const ZERO_WIDTH: u64 = 1 << 8;
    const TWITCH_DISALLOWED: u64 = 1 << 24;
    Ok(all
        .iter()
        .filter_map(|e| {
            let name = e["name"].as_str()?;
            let id = e["id"].as_str()?;
            let data = &e["data"];
            let flags = data["flags"].as_u64().unwrap_or(0);
            if flags & (PRIVATE | TWITCH_DISALLOWED) != 0 {
                return None;
            }
            let host = data["host"]["url"].as_str()?;
            let files = data["host"]["files"].as_array()?;
            files.iter().find(|f| f["name"] == "2x.webp")?;
            let zero_width = flags & ZERO_WIDTH != 0 || e["flags"].as_u64().unwrap_or(0) & 1 != 0;
            Some((name.to_string(), format!("7tv_{id}"), format!("https:{host}/2x.webp"), zero_width))
        })
        .collect())
}

/// `(set_id, version) -> image URL`. Channel badges override global ones.
async fn badge_list(gql: &Gql, channel_id: &str) -> Result<HashMap<(String, String), String>> {
    let fields = "imageURL(size: DOUBLE) setID version";
    let global = gql
        .request(WEB_CLIENT_ID, &json!({ "query": format!("query {{ badges {{ {fields} }} }}") }))
        .await?;
    let channel = gql
        .request(
            WEB_CLIENT_ID,
            &json!({
                "query": format!("query($id: ID!) {{ user(id: $id) {{ broadcastBadges {{ {fields} }} }} }}"),
                "variables": { "id": channel_id },
            }),
        )
        .await
        .unwrap_or(Value::Null);
    let mut map = HashMap::new();
    for list in [&global["badges"], &channel["user"]["broadcastBadges"]] {
        for b in list.as_array().into_iter().flatten() {
            if let (Some(set), Some(ver), Some(url)) = (b["setID"].as_str(), b["version"].as_str(), b["imageURL"].as_str()) {
                map.insert((set.to_string(), ver.to_string()), url.to_string());
            }
        }
    }
    Ok(map)
}

//! Chat panel renderer. Draws frames with tiny-skia and cosmic-text and pipes raw
//! RGBA into ffmpeg. Each message is laid out once when it appears; per frame we
//! only blit message images and redraw animated emotes.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;

use anyhow::{bail, Context, Result};
use cosmic_text::{Attrs, Buffer, Color, Family, FontSystem, Metrics, Shaping, SwashCache, Weight};
use tiny_skia::{IntSize, Pixmap, PixmapPaint, PremultipliedColorU8, Transform};
use tokio_util::sync::CancellationToken;

use crate::chat::assets::{ChatAssets, Image};
use crate::chat::{ChatFile, Comment};
use crate::encode::EncoderSpec;

#[derive(Debug, Clone)]
pub struct RenderOptions {
    /// Panel size. Both are rounded up to even numbers for yuv420p.
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub font_family: String,
    pub font_size: f32,
    pub background: [u8; 3],
    /// Background opacity, 255 is solid. Below that the frames carry alpha,
    /// which only makes sense when composing onto the stream.
    pub background_alpha: u8,
    pub text_color: [u8; 3],
    /// Dark outline around text in px, 0 for none.
    pub outline: f32,
    /// Logins or display names left out of the render, any case. The chat JSON keeps them.
    pub ignore_users: Vec<String>,
    /// Range to render in seconds from the VOD start. Defaults to the chat file range.
    pub start: Option<f64>,
    pub end: Option<f64>,
    pub encoder: EncoderSpec,
    pub output: PathBuf,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            width: 400,
            height: 1080,
            fps: 30,
            font_family: "Segoe UI".into(),
            font_size: 20.0,
            background: [0x18, 0x18, 0x1b],
            background_alpha: 255,
            text_color: [0xef, 0xef, 0xf1],
            outline: 0.0,
            ignore_users: Vec::new(),
            start: None,
            end: None,
            encoder: EncoderSpec::default(),
            output: PathBuf::from("chat.mp4"),
        }
    }
}

/// Common chat bots, for the "hide users" list.
pub const COMMON_BOTS: &[&str] = &[
    "nightbot", "streamelements", "streamlabs", "moobot", "fossabot", "wizebot", "sery_bot", "soundalerts",
    "botrixoficial", "kofistreambot", "pokemoncommunitygame", "blerp", "streamstickers", "commanderroot",
];

/// Splits a typed list of users on commas, spaces and new lines. Drops `@`, lowercases.
pub fn parse_user_list(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for u in text.split(|c: char| c == ',' || c == ';' || c.is_whitespace()) {
        let u = u.trim().trim_start_matches('@').to_lowercase();
        if !u.is_empty() && !out.contains(&u) {
            out.push(u);
        }
    }
    out
}

/// Where the frames go.
#[derive(Debug, Clone)]
pub enum RenderTarget {
    /// Chat video file `opts.output`, encoded with `opts.encoder`.
    File,
    /// Straight into an ffmpeg that puts the chat onto `video` and writes
    /// `opts.output`. `filter` reads `[0:v]` and `[1:v]` and gives `[v]`, see
    /// `stitch::layout`. No chat file is written in between.
    Compose { video: PathBuf, filter: String },
}

#[derive(Debug, Clone, Copy)]
pub struct RenderProgress {
    pub frame: u64,
    pub total: u64,
}

pub async fn render_chat(
    chat: Arc<ChatFile>,
    assets: Arc<ChatAssets>,
    opts: RenderOptions,
    cancel: CancellationToken,
    on_progress: impl Fn(RenderProgress) + Send + 'static,
) -> Result<()> {
    render_to(chat, assets, opts, RenderTarget::File, cancel, on_progress).await
}

pub async fn render_to(
    chat: Arc<ChatFile>,
    assets: Arc<ChatAssets>,
    opts: RenderOptions,
    target: RenderTarget,
    cancel: CancellationToken,
    on_progress: impl Fn(RenderProgress) + Send + 'static,
) -> Result<()> {
    tokio::task::spawn_blocking(move || render_blocking(&chat, &assets, &opts, &target, &cancel, on_progress)).await?
}

/// ffmpeg arguments around the raw frame input.
fn ffmpeg_args(opts: &RenderOptions, target: &RenderTarget, w: u32, h: u32) -> Vec<String> {
    let mut a: Vec<String> = ["-hide_banner", "-loglevel", "error", "-y"].map(String::from).to_vec();
    if let RenderTarget::Compose { video, .. } = target {
        // The built-in ffmpeg has no rotate filters, Twitch video carries no rotation anyway
        a.extend(["-noautorotate".into(), "-i".into(), video.to_string_lossy().into_owned()]);
    }
    a.extend(["-f", "rawvideo", "-pix_fmt", "rgba"].map(String::from));
    a.extend(["-s".into(), format!("{w}x{h}"), "-r".into(), opts.fps.to_string(), "-i".into(), "-".into()]);
    match target {
        RenderTarget::File => {
            a.extend(opts.encoder.args(&opts.output));
            a.push("-an".into());
        }
        RenderTarget::Compose { filter, .. } => {
            a.extend(["-filter_complex".into(), filter.clone(), "-map".into(), "[v]".into(), "-map".into(), "0:a?".into()]);
            a.extend(opts.encoder.args(&opts.output));
            a.extend(["-c:a", "copy"].map(String::from));
        }
    }
    a.extend(crate::ffmpeg::OutputFormat::from_path(&opts.output).mux_args());
    a.push(opts.output.to_string_lossy().into_owned());
    a
}

fn render_blocking(
    chat: &ChatFile,
    assets: &ChatAssets,
    opts: &RenderOptions,
    target: &RenderTarget,
    cancel: &CancellationToken,
    on_progress: impl Fn(RenderProgress),
) -> Result<()> {
    let (w, h) = (opts.width.div_ceil(2) * 2, opts.height.div_ceil(2) * 2);
    let start = opts.start.unwrap_or(chat.video.start);
    let end = opts.end.unwrap_or(chat.video.end);
    if end <= start {
        bail!("end time must be after start time");
    }
    let total = ((end - start) * opts.fps as f64).ceil() as u64;

    let mut layout = Layout::new(assets, opts, w);
    let alpha = opts.background_alpha;
    let premul = |c: u8| ((c as u16 * alpha as u16 + 127) / 255) as u8;
    let [br, bgc, bb] = opts.background;
    let bg = PremultipliedColorU8::from_rgba(premul(br), premul(bgc), premul(bb), alpha).unwrap();
    // ffmpeg reads straight alpha, tiny-skia draws premultiplied
    let mut straight = if alpha < 255 { vec![0u8; (w * h * 4) as usize] } else { Vec::new() };

    let mut child = crate::ffmpeg::ffmpeg_std()?
        .args(ffmpeg_args(opts, target, w, h))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .context("could not start ffmpeg")?;
    let mut stdin = child.stdin.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let err_thread = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stderr.read_to_string(&mut s);
        s
    });
    // Kills ffmpeg as soon as the job is cancelled, also while a frame write is blocked
    let child = Arc::new(std::sync::Mutex::new(child));
    let finished = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let watcher = {
        let (child, finished, cancel) = (child.clone(), finished.clone(), cancel.clone());
        std::thread::spawn(move || {
            while !finished.load(std::sync::atomic::Ordering::Relaxed) {
                if cancel.is_cancelled() {
                    let _ = child.lock().unwrap().kill();
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        })
    };

    // Skip layout of messages that scroll away long before the start
    let hidden: HashSet<String> = opts.ignore_users.iter().map(|u| u.trim().trim_start_matches('@').to_lowercase()).collect();
    let shown = |c: &Comment| {
        hidden.is_empty() || !(hidden.contains(&c.user_login.to_lowercase()) || hidden.contains(&c.user_name.to_lowercase()))
    };
    let comments: Vec<&Comment> =
        chat.comments.iter().filter(|c| c.offset >= start - 300.0 && c.offset <= end && shown(c)).collect();
    let mut next = 0;
    let mut visible: VecDeque<Laid> = VecDeque::new();
    let mut visible_height = 0u32;
    let mut frame = Pixmap::new(w, h).unwrap();
    let mut dirty = true;

    let write_result = (|| -> Result<()> {
        for f in 0..total {
            if cancel.is_cancelled() {
                bail!("cancelled");
            }
            let t = start + f as f64 / opts.fps as f64;
            while next < comments.len() && comments[next].offset <= t {
                let laid = layout.message(comments[next]);
                next += 1;
                if laid.height == 0 {
                    continue;
                }
                visible_height += laid.height;
                visible.push_back(laid);
                while visible.len() > 1 && visible_height - visible[0].height >= h {
                    visible_height -= visible.pop_front().unwrap().height;
                }
                dirty = true;
            }
            let animated = visible.iter().any(|m| !m.dynamic.is_empty());
            if dirty || animated {
                frame.pixels_mut().fill(bg);
                let mut y = h as i32;
                for m in visible.iter().rev() {
                    y -= m.height as i32;
                    if let Some(p) = &m.pixmap {
                        frame.draw_pixmap(0, y, p.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
                    }
                    for (x, dy, sprite) in &m.dynamic {
                        let img = sprite.frame_at(t);
                        frame.draw_pixmap(*x, y + dy, img.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
                    }
                    if y < 0 {
                        break;
                    }
                }
                dirty = false;
                if alpha < 255 {
                    unpremultiply(frame.data(), &mut straight);
                }
            }
            let data = if alpha < 255 { &straight[..] } else { frame.data() };
            if let Err(e) = stdin.write_all(data) {
                // Composing stops reading once the stream ends, that is fine
                if e.kind() == std::io::ErrorKind::BrokenPipe && matches!(target, RenderTarget::Compose { .. }) {
                    return Ok(());
                }
                return Err(anyhow::Error::new(e).context("ffmpeg stopped reading frames"));
            }
            if f % 30 == 0 || f + 1 == total {
                on_progress(RenderProgress { frame: f + 1, total });
            }
        }
        Ok(())
    })();
    if write_result.is_err() {
        // Composing ffmpeg would go on with the rest of the video after the frames stop
        let _ = child.lock().unwrap().kill();
    }
    drop(stdin);
    let status = loop {
        if let Some(s) = child.lock().unwrap().try_wait()? {
            break s;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    finished.store(true, std::sync::atomic::Ordering::Relaxed);
    let _ = watcher.join();
    let err = err_thread.join().unwrap_or_default();
    let failed = if let Err(e) = write_result {
        Some(if err.trim().is_empty() { e } else { e.context(err.trim().to_string()) })
    } else if cancel.is_cancelled() {
        Some(anyhow::anyhow!("cancelled"))
    } else if !status.success() {
        Some(anyhow::anyhow!("ffmpeg failed ({status}): {}", err.trim()))
    } else {
        None
    };
    if let Some(e) = failed {
        // No half-written file left behind
        std::fs::remove_file(&opts.output).ok();
        return Err(e);
    }
    Ok(())
}

fn unpremultiply(src: &[u8], dst: &mut [u8]) {
    for (s, d) in src.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
        let a = s[3];
        match a {
            0 => d.copy_from_slice(&[0, 0, 0, 0]),
            255 => d.copy_from_slice(s),
            _ => {
                let un = |c: u8| ((c as u16 * 255 + a as u16 / 2) / a as u16).min(255) as u8;
                d.copy_from_slice(&[un(s[0]), un(s[1]), un(s[2]), a]);
            }
        }
    }
}

/// An image scaled to its draw height, frames premultiplied.
struct Sprite {
    frames: Vec<Pixmap>,
    /// Cumulative end time of each frame in ms.
    ends: Vec<u64>,
}

impl Sprite {
    fn new(img: &Image, height: u32) -> Sprite {
        let scale = height as f32 / img.height().max(1) as f32;
        let width = ((img.width() as f32 * scale).round() as u32).max(1);
        let frames = img
            .frames
            .iter()
            .map(|f| {
                let resized = image::imageops::resize(f, width, height, image::imageops::FilterType::Triangle);
                let mut data = resized.into_raw();
                for px in data.chunks_exact_mut(4) {
                    let a = px[3] as u16;
                    for c in &mut px[..3] {
                        *c = ((*c as u16 * a + 127) / 255) as u8;
                    }
                }
                Pixmap::from_vec(data, IntSize::from_wh(width, height).unwrap()).unwrap()
            })
            .collect();
        let mut acc = 0;
        let ends = img.delays.iter().map(|d| { acc += *d as u64; acc }).collect();
        Sprite { frames, ends }
    }

    fn width(&self) -> u32 {
        self.frames[0].width()
    }

    fn is_animated(&self) -> bool {
        self.frames.len() > 1
    }

    fn frame_at(&self, t: f64) -> &Pixmap {
        let total = *self.ends.last().unwrap_or(&1).max(&1);
        let ms = (t * 1000.0) as u64 % total;
        &self.frames[self.ends.partition_point(|&e| e <= ms).min(self.frames.len() - 1)]
    }
}

/// A laid out message, ready to blit.
struct Laid {
    height: u32,
    pixmap: Option<Pixmap>,
    /// Animated images, drawn every frame at (x, y within the message).
    dynamic: Vec<(i32, i32, Arc<Sprite>)>,
}

enum Item {
    Text { text: String, bold: bool, color: Color, width: f32 },
    Image { sprite: Arc<Sprite>, zero_width: bool, gap: f32 },
}

struct Placed {
    x: f32,
    item: Item,
}

struct Layout<'a> {
    assets: &'a ChatAssets,
    fonts: FontSystem,
    swash: SwashCache,
    family: String,
    metrics: Metrics,
    text_color: Color,
    outline: f32,
    width: u32,
    pad: f32,
    emote_h: u32,
    badge_h: u32,
    space: f32,
    sprites: HashMap<(usize, u32), Arc<Sprite>>,
    widths: HashMap<(String, bool), f32>,
}

impl<'a> Layout<'a> {
    fn new(assets: &'a ChatAssets, opts: &RenderOptions, width: u32) -> Self {
        let metrics = Metrics::new(opts.font_size, (opts.font_size * 1.35).round());
        let [r, g, b] = opts.text_color;
        let mut l = Layout {
            assets,
            fonts: FontSystem::new(),
            swash: SwashCache::new(),
            family: opts.font_family.clone(),
            metrics,
            text_color: Color::rgb(r, g, b),
            outline: opts.outline.max(0.0),
            width,
            pad: (opts.font_size * 0.5).round(),
            emote_h: (opts.font_size * 1.6).round() as u32,
            badge_h: (opts.font_size * 0.95).round() as u32,
            space: 0.0,
            sprites: HashMap::new(),
            widths: HashMap::new(),
        };
        l.space = l.measure("a a", false) - l.measure("aa", false);
        l
    }

    fn attrs(&self, bold: bool, color: Color) -> Attrs<'_> {
        let family = if self.family.is_empty() { Family::SansSerif } else { Family::Name(&self.family) };
        Attrs::new().family(family).weight(if bold { Weight::BOLD } else { Weight::NORMAL }).color(color)
    }

    fn buffer(&mut self, text: &str, bold: bool, color: Color) -> Buffer {
        let mut buf = Buffer::new(&mut self.fonts, self.metrics);
        buf.set_size(None, None);
        let attrs = self.attrs(bold, color);
        buf.set_text(text, &attrs, Shaping::Advanced, None);
        buf.shape_until_scroll(&mut self.fonts, false);
        buf
    }

    fn measure(&mut self, text: &str, bold: bool) -> f32 {
        if let Some(w) = self.widths.get(&(text.to_string(), bold)) {
            return *w;
        }
        let buf = self.buffer(text, bold, self.text_color);
        let w = buf.layout_runs().map(|r| r.line_w).fold(0.0, f32::max);
        if self.widths.len() < 200_000 {
            self.widths.insert((text.to_string(), bold), w);
        }
        w
    }

    fn sprite(&mut self, img: &Arc<Image>, height: u32) -> Arc<Sprite> {
        let key = (Arc::as_ptr(img) as usize, height);
        self.sprites.entry(key).or_insert_with(|| Arc::new(Sprite::new(img, height))).clone()
    }

    fn items(&mut self, c: &Comment) -> Vec<Item> {
        let mut items = Vec::new();
        for b in &c.badges {
            if let Some(img) = self.assets.badges.get(&(b.set_id.clone(), b.version.clone())).cloned() {
                let sprite = self.sprite(&img, self.badge_h);
                items.push(Item::Image { sprite, zero_width: false, gap: 3.0 });
            }
        }
        let name_color = name_color(c);
        let name = format!("{}:", c.user_name);
        let width = self.measure(&name, true);
        items.push(Item::Text { text: name, bold: true, color: name_color, width });
        for frag in &c.fragments {
            if let Some(e) = frag.emote.as_ref().and_then(|id| self.assets.twitch.get(id)).cloned() {
                let sprite = self.sprite(&e.image, self.emote_h);
                items.push(Item::Image { sprite, zero_width: false, gap: self.space });
                continue;
            }
            for word in frag.text.split_whitespace() {
                if let Some(e) = self.assets.named.get(word).cloned() {
                    let sprite = self.sprite(&e.image, self.emote_h);
                    items.push(Item::Image { sprite, zero_width: e.zero_width, gap: self.space });
                } else {
                    let width = self.measure(word, false);
                    items.push(Item::Text { text: word.to_string(), bold: false, color: self.text_color, width });
                }
            }
        }
        items
    }

    fn message(&mut self, c: &Comment) -> Laid {
        let max_x = self.width as f32 - self.pad;
        let mut lines: Vec<Vec<Placed>> = vec![Vec::new()];
        let mut x = self.pad;
        let mut prev_image: Option<(f32, u32)> = None; // x and width of the last image, for zero-width
        for item in self.items(c) {
            match item {
                Item::Image { zero_width: true, ref sprite, .. } if prev_image.is_some() => {
                    let (px, pw) = prev_image.unwrap();
                    let zx = px + (pw as f32 - sprite.width() as f32) / 2.0;
                    lines.last_mut().unwrap().push(Placed { x: zx, item });
                }
                Item::Image { ref sprite, gap, .. } => {
                    let w = sprite.width() as f32;
                    if x > self.pad && x + w > max_x {
                        lines.push(Vec::new());
                        x = self.pad;
                    }
                    prev_image = Some((x, sprite.width()));
                    lines.last_mut().unwrap().push(Placed { x, item });
                    x += w + gap;
                }
                Item::Text { text, bold, color, width } => {
                    prev_image = None;
                    if x > self.pad && x + width > max_x {
                        lines.push(Vec::new());
                        x = self.pad;
                    }
                    if width <= max_x - self.pad {
                        lines.last_mut().unwrap().push(Placed { x, item: Item::Text { text, bold, color, width } });
                        x += width + self.space;
                    } else {
                        // A word wider than the panel, split it over lines
                        for (i, chunk) in self.split_word(&text, bold, max_x - self.pad).into_iter().enumerate() {
                            if i > 0 {
                                lines.push(Vec::new());
                            }
                            let cw = self.measure(&chunk, bold);
                            lines.last_mut().unwrap().push(Placed { x: self.pad, item: Item::Text { text: chunk, bold, color, width: cw } });
                            x = self.pad + cw + self.space;
                        }
                    }
                }
            }
        }

        let line_h = |line: &Vec<Placed>, text_h: f32| {
            line.iter().fold(text_h, |m, p| match &p.item {
                Item::Image { sprite, .. } => m.max(sprite.frames[0].height() as f32),
                Item::Text { .. } => m,
            })
        };
        let text_h = self.metrics.line_height;
        let gap = (self.metrics.font_size * 0.3).round();
        let height = lines.iter().map(|l| line_h(l, text_h)).sum::<f32>() + gap * 2.0;
        let height = height.ceil() as u32;
        let Some(mut pixmap) = Pixmap::new(self.width, height) else {
            return Laid { height: 0, pixmap: None, dynamic: Vec::new() };
        };
        let mut dynamic = Vec::new();
        let mut y = gap;
        for line in &lines {
            let lh = line_h(line, text_h);
            let mut base_dynamic = false;
            let mut i = 0;
            while i < line.len() {
                match &line[i].item {
                    Item::Image { sprite, zero_width, .. } => {
                        let iy = (y + (lh - sprite.frames[0].height() as f32) / 2.0).round() as i32;
                        let ix = line[i].x.round() as i32;
                        let is_dynamic = sprite.is_animated() || (*zero_width && base_dynamic);
                        if !*zero_width {
                            base_dynamic = is_dynamic;
                        }
                        if is_dynamic {
                            dynamic.push((ix, iy, sprite.clone()));
                        } else {
                            pixmap.draw_pixmap(ix, iy, sprite.frames[0].as_ref(), &PixmapPaint::default(), Transform::identity(), None);
                        }
                        i += 1;
                    }
                    Item::Text { bold, color, .. } => {
                        // Draw consecutive words with the same style as one run
                        let (bold, color, x0) = (*bold, *color, line[i].x);
                        let mut run = String::new();
                        while let Some(Placed { item: Item::Text { text, bold: b, color: c, .. }, .. }) = line.get(i) {
                            if *b != bold || *c != color {
                                break;
                            }
                            if !run.is_empty() {
                                run.push(' ');
                            }
                            run.push_str(text);
                            i += 1;
                        }
                        let ty = y + (lh - text_h) / 2.0;
                        self.draw_text(&mut pixmap, &run, bold, color, x0, ty);
                    }
                }
            }
            y += lh;
        }
        Laid { height, pixmap: Some(pixmap), dynamic }
    }

    fn split_word(&mut self, word: &str, bold: bool, max_w: f32) -> Vec<String> {
        let chars: Vec<char> = word.chars().collect();
        let mut out = Vec::new();
        let mut i = 0;
        while i < chars.len() {
            // Largest prefix that fits, found by binary search
            let (mut lo, mut hi) = (1, chars.len() - i);
            while lo < hi {
                let mid = (lo + hi).div_ceil(2);
                let s: String = chars[i..i + mid].iter().collect();
                if self.buffer_width(&s, bold) <= max_w { lo = mid } else { hi = mid - 1 }
            }
            out.push(chars[i..i + lo].iter().collect());
            i += lo;
        }
        out
    }

    fn buffer_width(&mut self, text: &str, bold: bool) -> f32 {
        let buf = self.buffer(text, bold, self.text_color);
        buf.layout_runs().map(|r| r.line_w).fold(0.0, f32::max)
    }

    fn draw_text(&mut self, pixmap: &mut Pixmap, text: &str, bold: bool, color: Color, x0: f32, y0: f32) {
        let mut buf = self.buffer(text, bold, color);
        let (pw, ph) = (pixmap.width() as i32, pixmap.height() as i32);
        let (ox, oy) = (x0.round() as i32, y0.round() as i32);
        if self.outline > 0.0 {
            // Coverage of the text, then a dark ring around it, then the text on top
            let mut mask = vec![0u8; (pw * ph) as usize];
            buf.draw(&mut self.fonts, &mut self.swash, color, |x, y, w, h, c| {
                let a = c.a();
                for yy in (oy + y).max(0)..(oy + y + h as i32).min(ph) {
                    for xx in (ox + x).max(0)..(ox + x + w as i32).min(pw) {
                        let m = &mut mask[(yy * pw + xx) as usize];
                        *m = (*m).max(a);
                    }
                }
            });
            let ring = outline_mask(&mask, pw, ph, self.outline);
            for (px, &a) in pixmap.pixels_mut().iter_mut().zip(&ring) {
                if a > 0 {
                    *px = blend(*px, 0, 0, 0, a);
                }
            }
        }
        let pixels = pixmap.pixels_mut();
        buf.draw(&mut self.fonts, &mut self.swash, color, |x, y, w, h, c| {
            let [r, g, b, a] = c.as_rgba();
            if a == 0 {
                return;
            }
            for yy in (oy + y)..(oy + y + h as i32) {
                for xx in (ox + x)..(ox + x + w as i32) {
                    if xx < 0 || yy < 0 || xx >= pw || yy >= ph {
                        continue;
                    }
                    let px = &mut pixels[(yy * pw + xx) as usize];
                    *px = blend(*px, r, g, b, a);
                }
            }
        });
    }
}

/// Text coverage grown by `radius` px, with soft edges.
fn outline_mask(mask: &[u8], w: i32, h: i32, radius: f32) -> Vec<u8> {
    let r = radius.ceil() as i32;
    let mut kernel = Vec::new();
    for dy in -r..=r {
        for dx in -r..=r {
            let weight = (radius + 0.5 - ((dx * dx + dy * dy) as f32).sqrt()).clamp(0.0, 1.0);
            if weight > 0.0 {
                kernel.push((dx, dy, weight));
            }
        }
    }
    let mut out = vec![0u8; mask.len()];
    for y in 0..h {
        for x in 0..w {
            let mut best = 0.0f32;
            for &(dx, dy, weight) in &kernel {
                let (sx, sy) = (x + dx, y + dy);
                if sx >= 0 && sy >= 0 && sx < w && sy < h {
                    best = best.max(mask[(sy * w + sx) as usize] as f32 * weight);
                }
            }
            out[(y * w + x) as usize] = best.round() as u8;
        }
    }
    out
}

/// Source-over of a straight-alpha color onto a premultiplied pixel.
fn blend(dst: PremultipliedColorU8, r: u8, g: u8, b: u8, a: u8) -> PremultipliedColorU8 {
    let a16 = a as u16;
    let inv = 255 - a16;
    let ch = |s: u8, d: u8| ((s as u16 * a16 + d as u16 * inv + 127) / 255) as u8;
    let out_a = (a16 + (dst.alpha() as u16 * inv + 127) / 255) as u8;
    PremultipliedColorU8::from_rgba(
        ch(r, dst.red()).min(out_a),
        ch(g, dst.green()).min(out_a),
        ch(b, dst.blue()).min(out_a),
        out_a,
    )
    .unwrap_or(dst)
}

/// Twitch gives users without a chosen color one from this palette.
const DEFAULT_COLORS: &[[u8; 3]] = &[
    [0xFF, 0x00, 0x00], [0x00, 0x00, 0xFF], [0x00, 0x80, 0x00], [0xB2, 0x22, 0x22], [0xFF, 0x7F, 0x50],
    [0x9A, 0xCD, 0x32], [0xFF, 0x45, 0x00], [0x2E, 0x8B, 0x57], [0xDA, 0xA5, 0x20], [0xD2, 0x69, 0x1E],
    [0x5F, 0x9E, 0xA0], [0x1E, 0x90, 0xFF], [0xFF, 0x69, 0xB4], [0x8A, 0x2B, 0xE2], [0x00, 0xFF, 0x7F],
];

fn name_color(c: &Comment) -> Color {
    let rgb = c
        .color
        .as_deref()
        .and_then(|h| h.strip_prefix('#'))
        .filter(|h| h.len() == 6)
        .and_then(|h| u32::from_str_radix(h, 16).ok())
        .map(|v| [(v >> 16) as u8, (v >> 8) as u8, v as u8])
        .unwrap_or_else(|| {
            let hash = c.user_login.bytes().fold(0u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32));
            DEFAULT_COLORS[hash as usize % DEFAULT_COLORS.len()]
        });
    // Dark names are unreadable on a dark panel, lift them toward white
    let lum = (0.2126 * rgb[0] as f32 + 0.7152 * rgb[1] as f32 + 0.0722 * rgb[2] as f32) / 255.0;
    let mix = if lum < 0.4 { (0.4 - lum) / 0.4 * 0.6 } else { 0.0 };
    let lift = |v: u8| (v as f32 + (255.0 - v as f32) * mix).round() as u8;
    Color::rgb(lift(rgb[0]), lift(rgb[1]), lift(rgb[2]))
}

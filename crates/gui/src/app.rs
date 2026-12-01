use std::collections::HashSet;
use std::future::Future;
use std::sync::{Arc, Mutex};

use eframe::egui::{self, Color32, RichText};
use tvs_core::clip::{ClipInfo, ClipPeriod};
use tvs_core::encode::{self, Codec, Device};
use tvs_core::ffmpeg::OutputFormat;
use tvs_core::pipeline::{ChatSource, NameFields, Target, VideoSource};
use tvs_core::playlist::{self, Quality};
use tvs_core::render;
use tvs_core::stitch::ChatSide;
use tvs_core::gql::Page;
use tvs_core::{util, Gql, VideoInfo};

use crate::jobs::{Pending, Queue, Status};
use crate::overlay;
use crate::rate::Unit;
use crate::settings::{self, CacheSize, Settings};
use crate::time_field::{self, TimeValue};

/// Result of a background load. `None` inside means still loading.
type Slot<T> = Arc<Mutex<Option<Result<T, String>>>>;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    All,
    Archive,
    Highlight,
    Upload,
    Clips,
}

impl Kind {
    const ALL: [Kind; 5] = [Kind::All, Kind::Archive, Kind::Highlight, Kind::Upload, Kind::Clips];
    fn gql(self) -> Option<&'static str> {
        match self {
            Kind::Archive => Some("ARCHIVE"),
            Kind::Highlight => Some("HIGHLIGHT"),
            Kind::Upload => Some("UPLOAD"),
            Kind::All | Kind::Clips => None,
        }
    }
    fn label(self) -> &'static str {
        match self {
            Kind::All => "All videos",
            Kind::Archive => "Past broadcasts",
            Kind::Highlight => "Highlights",
            Kind::Upload => "Uploads",
            Kind::Clips => "Clips",
        }
    }
}

/// One row of the channel list.
#[derive(Clone)]
enum Item {
    Video(VideoInfo),
    Clip(ClipInfo),
}

impl Item {
    fn target(&self) -> Target {
        match self {
            Item::Video(v) => Target::Vod(v.id.clone()),
            Item::Clip(c) => Target::Clip(c.slug.clone()),
        }
    }
    fn key(&self) -> String {
        match self {
            Item::Video(v) => v.id.clone(),
            Item::Clip(c) => c.slug.clone(),
        }
    }
    fn title(&self) -> &str {
        match self {
            Item::Video(v) => &v.title,
            Item::Clip(c) => &c.title,
        }
    }
    fn views(&self) -> u64 {
        match self {
            Item::Video(v) => v.view_count.unwrap_or(0),
            Item::Clip(c) => c.view_count.unwrap_or(0),
        }
    }
    fn created(&self) -> i64 {
        match self {
            Item::Video(v) => v.created_at.timestamp(),
            Item::Clip(c) => c.created_at.timestamp(),
        }
    }
    fn length(&self) -> f64 {
        match self {
            Item::Video(v) => v.length_seconds as f64,
            Item::Clip(c) => c.duration_seconds,
        }
    }
    fn text(&self) -> String {
        match self {
            Item::Video(v) => format!(
                "{}\n{} · {} · {:?} · {} views",
                v.title,
                v.created_at.format("%Y-%m-%d %H:%M"),
                util::format_hms(v.length_seconds as f64),
                v.broadcast_type,
                v.view_count.unwrap_or(0)
            ),
            Item::Clip(c) => format!(
                "{}\n{} · {:.0}s · {} views",
                c.title,
                c.created_at.format("%Y-%m-%d %H:%M"),
                c.duration_seconds,
                c.view_count.unwrap_or(0)
            ),
        }
    }
}

/// What the video panel shows.
#[derive(Clone)]
enum Loaded {
    Vod(VideoInfo, Vec<Quality>),
    /// Chat source is None when the clip's VOD is gone.
    Clip(ClipInfo, Option<ChatSource>),
}

struct Selected {
    load: Slot<Loaded>,
    quality: usize,
    start: String,
    end: String,
    name: String,
    name_set: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum SortBy {
    Newest,
    Oldest,
    MostViewed,
    Longest,
}

impl SortBy {
    const ALL: [SortBy; 4] = [SortBy::Newest, SortBy::Oldest, SortBy::MostViewed, SortBy::Longest];
    fn label(self) -> &'static str {
        match self {
            SortBy::Newest => "Newest first",
            SortBy::Oldest => "Oldest first",
            SortBy::MostViewed => "Most viewed first",
            SortBy::Longest => "Longest first",
        }
    }
}

struct ChannelList {
    login: String,
    kind: Kind,
    period: ClipPeriod,
    items: Vec<Item>,
    /// Cursor of the next page, None when everything is loaded.
    next: Option<String>,
    /// Page being fetched.
    loading: Option<Slot<Page<Item>>>,
    /// Keep fetching pages until the end.
    load_all: bool,
    error: Option<String>,
    checked: HashSet<String>,
    sort: SortBy,
    filter: String,
}

pub struct App {
    rt: tokio::runtime::Runtime,
    gql: Gql,
    settings: Settings,
    input: String,
    kind: Kind,
    period: ClipPeriod,
    channel: Option<ChannelList>,
    selected: Option<Selected>,
    queue: Queue,
    ffmpeg: Slot<String>,
    encoders: Slot<Vec<(Codec, Device)>>,
    encoders_checked: bool,
    message: Option<String>,
    show_settings: bool,
    cache: Option<Arc<Mutex<CacheSize>>>,
    show_links: bool,
    links: String,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let settings: Settings = cc.storage.and_then(|s| eframe::get_value(s, "settings")).unwrap_or_default();
        cc.egui_ctx.set_theme(settings.theme());
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().expect("tokio runtime");
        let gql = Gql::new(tvs_core::http_client());
        let queue = Queue::start(&rt, gql.clone(), cc.egui_ctx.clone());
        let ffmpeg = spawn_slot(&rt, &cc.egui_ctx, async {
            let cmd = tvs_core::ffmpeg::ffmpeg().map_err(|e| format!("{e:#}"))?;
            let out = { cmd }.arg("-version").output().await;
            match out {
                Ok(o) if o.status.success() => {
                    Ok(String::from_utf8_lossy(&o.stdout).lines().next().unwrap_or_default().to_string())
                }
                _ if tvs_core::ffmpeg::EMBEDDED => Err("The built-in ffmpeg did not start.".to_string()),
                _ => Err("ffmpeg was not found on PATH. Install it (winget install Gyan.FFmpeg) and restart.".to_string()),
            }
        });
        let encoders = spawn_slot(&rt, &cc.egui_ctx, async { Ok(encode::detect().await) });
        let mut app = Self {
            rt,
            gql,
            settings,
            input: String::new(),
            kind: Kind::All,
            period: ClipPeriod::default(),
            channel: None,
            selected: None,
            queue,
            ffmpeg,
            encoders,
            encoders_checked: false,
            message: None,
            show_settings: false,
            cache: None,
            show_links: false,
            links: String::new(),
        };
        // Dev hooks for screenshots without input: TVS_CHANNEL=<login> lists it, TVS_OPEN=<link> selects it,
        // TVS_SIDE=overlay|left|right, TVS_OUT=<dir> sets the save folder, TVS_ZOOM=<factor> scales the UI
        if let Some(z) = std::env::var("TVS_ZOOM").ok().and_then(|z| z.parse().ok()) {
            cc.egui_ctx.set_zoom_factor(z);
        }
        if let Some(dir) = std::env::var_os("TVS_OUT") {
            app.settings.output_dir = dir.into();
        }
        if let Ok(login) = std::env::var("TVS_CHANNEL") {
            app.input = login.clone();
            app.load_channel(&cc.egui_ctx, login);
        }
        if let Ok(side) = std::env::var("TVS_SIDE") {
            app.settings.stitch = true;
            app.settings.side = match side.as_str() {
                "left" => ChatSide::Left,
                "overlay" => ChatSide::Overlay,
                _ => ChatSide::Right,
            };
        }
        if let Some(t) = std::env::var("TVS_OPEN").ok().and_then(|l| Target::parse(&l)) {
            app.select(&cc.egui_ctx, t);
        }
        app
    }

    fn found_encoders(&self) -> Option<Vec<(Codec, Device)>> {
        self.encoders.lock().unwrap().as_ref().and_then(|r| r.as_ref().ok().cloned())
    }

    fn go(&mut self, ctx: &egui::Context) {
        let input = self.input.trim().to_string();
        if input.is_empty() {
            return;
        }
        if let Some(target) = Target::parse(&input) {
            self.select(ctx, target);
            return;
        }
        let login = input
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .split('?')
            .next()
            .unwrap_or_default()
            .to_lowercase();
        self.load_channel(ctx, login);
    }

    fn load_channel(&mut self, ctx: &egui::Context, login: String) {
        let sort = if self.kind == Kind::Clips { SortBy::MostViewed } else { SortBy::Newest };
        let mut list = ChannelList {
            login,
            kind: self.kind,
            period: self.period,
            items: Vec::new(),
            next: None,
            loading: None,
            load_all: false,
            error: None,
            checked: HashSet::new(),
            sort,
            filter: String::new(),
        };
        self.fetch_page(ctx, &mut list, None);
        self.channel = Some(list);
    }

    /// Starts fetching one page of 100 after `after`.
    fn fetch_page(&self, ctx: &egui::Context, list: &mut ChannelList, after: Option<String>) {
        let (gql, kind, period, login, offset) = (self.gql.clone(), list.kind, list.period, list.login.clone(), list.items.len());
        list.error = None;
        list.loading = Some(spawn_slot(&self.rt, ctx, async move {
            let after = after.as_deref();
            let r = if kind == Kind::Clips {
                gql.channel_clips(&login, period, 100, after, offset)
                    .await
                    .map(|p| Page { items: p.items.into_iter().map(Item::Clip).collect(), next: p.next })
            } else {
                gql.channel_videos(&login, kind.gql(), 100, after)
                    .await
                    .map(|p| Page { items: p.items.into_iter().map(Item::Video).collect(), next: p.next })
            };
            r.map_err(|e| format!("{e:#}"))
        }));
    }

    fn select(&mut self, ctx: &egui::Context, target: Target) {
        let gql = self.gql.clone();
        let load = spawn_slot(&self.rt, ctx, async move {
            let r = async {
                match target {
                    Target::Vod(id) => {
                        let info = gql.video_info(&id).await?;
                        let q = playlist::probe_qualities(gql.http(), &info).await?;
                        Ok(Loaded::Vod(info, q))
                    }
                    Target::Clip(slug) => {
                        let clip = gql.clip_info(&slug).await?;
                        // A failed VOD lookup only costs the chat, the clip still downloads
                        let chat = ChatSource::for_clip(&gql, &clip).await.ok().flatten();
                        Ok(Loaded::Clip(clip, chat))
                    }
                }
            };
            r.await.map_err(|e: anyhow::Error| format!("{e:#}"))
        });
        self.selected = Some(Selected { load, quality: 0, start: String::new(), end: String::new(), name: String::new(), name_set: false });
    }

    fn enqueue_selected(&mut self) {
        let Some(sel) = &self.selected else { return };
        let Some(Ok(loaded)) = sel.load.lock().unwrap().clone() else { return };
        let s = &self.settings;
        if let Some(why) = s.encoder.check_format(s.format()) {
            self.message = Some(why);
            return;
        }
        let (job, warning) = match loaded {
            Loaded::Vod(info, qualities) => {
                let Some((start, end)) = trim_range(&sel.start, &sel.end, info.length_seconds as f64) else {
                    self.message = Some("Fix the trim times first. The end has to be after the start.".into());
                    return;
                };
                let opts = s.job_options(start, end);
                let video = qualities.get(sel.quality).cloned().map(|quality| VideoSource::Vod { quality, start, end });
                let chat = Some(ChatSource { video: info.clone(), start, end });
                (opts.job(info.title.clone(), sel.name.clone(), video, chat), None)
            }
            Loaded::Clip(clip, chat) => {
                let opts = s.job_options(None, None);
                let video = match clip.video_qualities.get(sel.quality).map(|q| (clip.download_url(q), q)) {
                    Some((Ok(url), q)) => Some(VideoSource::Clip { url, height: q.quality.parse().unwrap_or(1080) }),
                    Some((Err(e), _)) => {
                        self.message = Some(format!("{e:#}"));
                        return;
                    }
                    None => None,
                };
                let warn = (chat.is_none() && (s.chat || s.render || s.stitch))
                    .then(|| "The VOD of this clip is gone, so there is no chat.".to_string());
                (opts.job(clip.title.clone(), sel.name.clone(), video, chat), warn)
            }
        };
        let title = job.title.clone();
        self.queue.add(title, s.output_dir.clone(), Pending::Ready(job));
        if let Some(w) = warning {
            if let Some(e) = self.queue.jobs.lock().unwrap().last_mut() {
                e.warnings.push(w);
            }
        }
        self.message = None;
    }

    fn enqueue_targets(&mut self, targets: Vec<(Target, String)>) {
        let opts = self.settings.job_options(None, None);
        for (target, title) in targets {
            self.queue.add(title, opts.output_dir.clone(), Pending::Link(target, opts.clone()));
        }
    }

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("TwitchVodStudio").strong().size(18.0));
            ui.add_space(12.0);
            let extra = if self.kind == Kind::Clips { 520.0 } else { 400.0 };
            let edit = ui.add(
                egui::TextEdit::singleline(&mut self.input)
                    .hint_text("VOD or clip link, or a channel name")
                    .desired_width((ui.available_width() - extra).max(200.0)),
            );
            let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            egui::ComboBox::from_id_salt("kind").selected_text(self.kind.label()).width(120.0).show_ui(ui, |ui| {
                for k in Kind::ALL {
                    ui.selectable_value(&mut self.kind, k, k.label());
                }
            });
            if self.kind == Kind::Clips {
                egui::ComboBox::from_id_salt("period").selected_text(self.period.label()).width(100.0).show_ui(ui, |ui| {
                    for p in ClipPeriod::ALL {
                        ui.selectable_value(&mut self.period, p, p.label());
                    }
                });
            }
            if ui.button("Load").clicked() || enter {
                self.go(&ui.ctx().clone());
            }
            ui.separator();
            if ui.button("Add links").on_hover_text("Paste a list of VOD and clip links").clicked() {
                self.show_links = true;
            }
            if ui.button("Settings").clicked() {
                self.show_settings = true;
            }
        });
        if let Some(Err(e)) = self.ffmpeg.lock().unwrap().as_ref() {
            ui.colored_label(Color32::from_rgb(255, 120, 100), e);
        }
        ui.add_space(4.0);
    }

    fn channel_panel(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let Some(mut list) = self.channel.take() else {
            ui.weak("Enter a channel name to list its videos or clips.");
            return;
        };
        // Take a finished page and start the next one when loading everything
        let done = list.loading.as_ref().and_then(|l| l.lock().unwrap().take());
        if let Some(result) = done {
            list.loading = None;
            match result {
                Ok(page) => {
                    let seen: HashSet<String> = list.items.iter().map(Item::key).collect();
                    list.items.extend(page.items.into_iter().filter(|i| !seen.contains(&i.key())));
                    list.next = page.next;
                    if list.load_all && list.next.is_some() {
                        let next = list.next.clone();
                        self.fetch_page(&ctx, &mut list, next);
                    }
                }
                Err(e) => {
                    list.error = Some(e);
                    list.load_all = false;
                }
            }
        }

        let what = if list.kind == Kind::Clips { format!("clips, {}", list.period.label().to_lowercase()) } else { list.kind.label().to_lowercase() };
        ui.horizontal(|ui| {
            ui.heading(&list.login);
            ui.weak(what);
        });
        if let Some(e) = &list.error {
            ui.colored_label(Color32::LIGHT_RED, e);
        }
        if list.items.is_empty() {
            if list.loading.is_some() {
                ui.spinner();
            } else if list.error.is_none() {
                ui.weak("Nothing of this type.");
            }
            self.channel = Some(list);
            return;
        }

        ui.horizontal(|ui| {
            egui::ComboBox::from_id_salt("sort").selected_text(list.sort.label()).width(130.0).show_ui(ui, |ui| {
                for s in SortBy::ALL {
                    ui.selectable_value(&mut list.sort, s, s.label());
                }
            });
            ui.add(egui::TextEdit::singleline(&mut list.filter).hint_text("filter by title").desired_width(ui.available_width()));
        });

        // Order and filter the loaded items
        let needle = list.filter.trim().to_lowercase();
        let mut shown: Vec<&Item> = list.items.iter().filter(|i| needle.is_empty() || i.title().to_lowercase().contains(&needle)).collect();
        match list.sort {
            SortBy::Newest => shown.sort_by_key(|i| std::cmp::Reverse(i.created())),
            SortBy::Oldest => shown.sort_by_key(|i| i.created()),
            SortBy::MostViewed => shown.sort_by_key(|i| std::cmp::Reverse(i.views())),
            SortBy::Longest => shown.sort_by(|a, b| b.length().total_cmp(&a.length())),
        }

        // Loading status and paging
        let mut more = false;
        let mut all = false;
        ui.horizontal_wrapped(|ui| {
            let n = list.items.len();
            if list.loading.is_some() {
                ui.spinner();
                ui.weak(format!("{n} loaded, loading more"));
                if list.load_all && ui.small_button("Stop").clicked() {
                    list.load_all = false;
                }
            } else if list.next.is_some() {
                ui.weak(format!("{n} loaded, there are more"));
                more = ui.small_button("Load 100 more").clicked();
                all = ui.small_button("Load all").clicked();
            } else {
                ui.weak(format!("All {n} loaded"));
            }
        });
        if list.next.is_some() && !matches!((list.kind, list.sort), (Kind::Clips, SortBy::MostViewed) | (Kind::All | Kind::Archive | Kind::Highlight | Kind::Upload, SortBy::Newest)) {
            ui.colored_label(Color32::from_rgb(230, 190, 90), "Sorted among the loaded ones only. Load all to sort everything.");
        }
        if !needle.is_empty() {
            ui.weak(format!("{} of {} match", shown.len(), list.items.len()));
        }
        let mut pick = None;
        let mut add = Vec::new();
        ui.horizontal(|ui| {
            if ui.small_button("Select shown").clicked() {
                list.checked.extend(shown.iter().map(|i| i.key()));
            }
            if ui.small_button("None").clicked() {
                list.checked.clear();
            }
            let n = list.checked.len();
            if ui
                .add_enabled(n > 0, egui::Button::new(RichText::new(format!("Add {n} to queue")).strong()))
                .on_hover_text("Uses the current options and the list quality from Settings.")
                .clicked()
            {
                add = list
                    .items
                    .iter()
                    .filter(|i| list.checked.contains(&i.key()))
                    .map(|i| (i.target(), i.title().to_string()))
                    .collect();
                list.checked.clear();
            }
        });
        ui.add_space(4.0);
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            for item in &shown {
                ui.horizontal(|ui| {
                    let key = item.key();
                    let mut on = list.checked.contains(&key);
                    if ui.checkbox(&mut on, "").changed() {
                        if on {
                            list.checked.insert(key);
                        } else {
                            list.checked.remove(&key);
                        }
                    }
                    if ui.add(egui::Button::selectable(false, item.text()).wrap()).clicked() {
                        pick = Some(item.target());
                    }
                });
                ui.add_space(2.0);
            }
        });
        if (more || all) && list.loading.is_none() {
            list.load_all = all;
            let next = list.next.clone();
            self.fetch_page(&ctx, &mut list, next);
        }
        self.channel = Some(list);
        if !add.is_empty() {
            self.enqueue_targets(add);
        }
        if let Some(t) = pick {
            self.select(&ctx, t);
        }
    }

    fn video_panel(&mut self, ui: &mut egui::Ui) {
        let found = self.found_encoders();
        let Some(sel) = &mut self.selected else {
            ui.add_space(40.0);
            ui.vertical_centered(|ui| ui.weak("Pick a video or clip from the list, or paste a link above."));
            return;
        };
        let loaded = sel.load.lock().unwrap().clone();
        let loaded = match loaded {
            None => {
                ui.spinner();
                return;
            }
            Some(Err(e)) => {
                ui.colored_label(Color32::LIGHT_RED, e);
                return;
            }
            Some(Ok(v)) => v,
        };
        let s = &mut self.settings;
        let fields = match &loaded {
            Loaded::Vod(info, _) => NameFields::from_video(info),
            Loaded::Clip(clip, _) => NameFields::from_clip(clip),
        };
        if !sel.name_set {
            sel.name = fields.fill(&s.template);
            sel.name_set = true;
        }
        ui.label(RichText::new(&fields.title).strong().size(16.0));
        let has_chat = match &loaded {
            Loaded::Vod(info, _) => {
                let game = info.game.as_ref().map(|g| g.name.as_str()).unwrap_or("");
                ui.weak(format!(
                    "{} · {game} · {} · {} · {:?}",
                    fields.channel,
                    info.created_at.format("%Y-%m-%d %H:%M"),
                    util::format_hms(info.length_seconds as f64),
                    info.broadcast_type
                ));
                true
            }
            Loaded::Clip(clip, chat) => {
                let game = clip.game.as_ref().map(|g| g.name.as_str()).unwrap_or("");
                ui.weak(format!(
                    "Clip · {} · {game} · {} · {:.0}s · {} views",
                    fields.channel,
                    clip.created_at.format("%Y-%m-%d %H:%M"),
                    clip.duration_seconds,
                    clip.view_count.unwrap_or(0)
                ));
                if chat.is_none() {
                    ui.colored_label(
                        Color32::from_rgb(230, 190, 90),
                        "The VOD of this clip is gone, so there is no chat. Only the video can be saved.",
                    );
                }
                chat.is_some()
            }
        };
        ui.add_space(8.0);

        egui::Grid::new("video_opts").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
            ui.label("Quality");
            match &loaded {
                Loaded::Vod(info, qualities) => {
                    let length = info.length_seconds as f64;
                    // Size estimates follow the trimmed length
                    let span = trim_range(&sel.start, &sel.end, length).map(|(a, b)| b.unwrap_or(length) - a.unwrap_or(0.0));
                    let span = span.unwrap_or(length);
                    let current = qualities.get(sel.quality).map(|q| q.describe(span)).unwrap_or_default();
                    egui::ComboBox::from_id_salt("quality").selected_text(current).show_ui(ui, |ui| {
                        for (i, q) in qualities.iter().enumerate() {
                            let extra = if matches!(q.container, playlist::Container::Fmp4 { .. }) { " · fMP4" } else { "" };
                            ui.selectable_value(&mut sel.quality, i, format!("{}{extra}", q.describe(span)));
                        }
                    });
                    ui.end_row();

                    ui.label("Trim");
                    ui.horizontal(|ui| {
                        ui.label("from");
                        time_field::show(ui, &mut sel.start, "trim_start", "00:00:00", length);
                        ui.add_space(8.0);
                        ui.label("to");
                        time_field::show(ui, &mut sel.end, "trim_end", &util::format_hms(length), length);
                        if let (TimeValue::Valid(a), TimeValue::Valid(b)) =
                            (time_field::value(&sel.start, length), time_field::value(&sel.end, length))
                        {
                            if b <= a {
                                ui.colored_label(Color32::LIGHT_RED, "end is before start");
                            }
                        }
                    });
                    ui.end_row();
                }
                Loaded::Clip(clip, _) => {
                    let label = |i: usize| clip.video_qualities.get(i).map(|q| q.label()).unwrap_or_default();
                    egui::ComboBox::from_id_salt("clip_quality").selected_text(label(sel.quality)).show_ui(ui, |ui| {
                        for i in 0..clip.video_qualities.len() {
                            ui.selectable_value(&mut sel.quality, i, label(i));
                        }
                    });
                    ui.end_row();
                }
            }

            ui.label("Format");
            egui::ComboBox::from_id_salt("format").selected_text(s.format.to_uppercase()).show_ui(ui, |ui| {
                for f in OutputFormat::ALL {
                    ui.selectable_value(&mut s.format, f.ext().to_string(), f.ext().to_uppercase());
                }
            });
            ui.end_row();

            ui.label("Save to");
            ui.horizontal(|ui| {
                ui.label(s.output_dir.display().to_string());
                if ui.button("Change").clicked() {
                    if let Some(d) = rfd::FileDialog::new().set_directory(&s.output_dir).pick_folder() {
                        s.output_dir = d;
                    }
                }
            });
            ui.end_row();

            ui.label("File name");
            ui.add(egui::TextEdit::singleline(&mut sel.name).desired_width(420.0));
            ui.end_row();

            ui.label("Make");
            ui.vertical(|ui| {
                ui.add_enabled_ui(has_chat, |ui| ui.checkbox(&mut s.stitch, "Stream with chat (one file)"));
                ui.add_enabled_ui(!s.stitch || !has_chat, |ui| {
                    ui.checkbox(&mut s.video, "Video");
                    ui.add_enabled_ui(has_chat, |ui| {
                        ui.checkbox(&mut s.chat, "Chat as JSON");
                        ui.checkbox(&mut s.render, "Chat as video");
                    });
                });
                if s.stitch {
                    s.video = true;
                    s.chat = true;
                    s.render = true;
                    if has_chat {
                        ui.checkbox(&mut s.keep_parts, "Also keep the plain video and the chat video");
                    }
                }
            });
            ui.end_row();

            if s.stitch && has_chat {
                ui.label("Chat position");
                ui.horizontal(|ui| {
                    ui.radio_value(&mut s.side, ChatSide::Left, "Left");
                    ui.radio_value(&mut s.side, ChatSide::Right, "Right");
                    ui.radio_value(&mut s.side, ChatSide::Overlay, "In the picture");
                });
                ui.end_row();
            }
        });

        if s.stitch && has_chat && s.side == ChatSide::Overlay {
            // Frame size of the chosen quality, 16:9 when unknown
            let size = match &loaded {
                Loaded::Vod(_, qualities) => {
                    qualities.get(sel.quality).and_then(|q| q.details.as_ref()).map(|d| (d.width, d.height)).filter(|d| d.0 > 0 && d.1 > 0)
                }
                Loaded::Clip(clip, _) => {
                    clip.video_qualities.get(sel.quality).and_then(|q| q.quality.parse::<u32>().ok()).map(|h| (h * 16 / 9, h))
                }
            };
            ui.add_space(6.0);
            egui::CollapsingHeader::new("Chat in the picture").default_open(true).show(ui, |ui| {
                overlay::editor(ui, &mut s.overlay, &mut s.chat_background, size.unwrap_or((1920, 1080)));
            });
        }

        if has_chat && (s.render || s.stitch) {
            ui.add_space(6.0);
            egui::CollapsingHeader::new("Chat look").default_open(false).show(ui, |ui| {
                egui::Grid::new("chat_opts").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                    ui.label("Width");
                    ui.add(egui::DragValue::new(&mut s.chat_width).range(200..=1200).suffix(" px"))
                        .on_hover_text("For the chat beside the stream and the separate chat video. In the picture, the box sets the size.");
                    ui.end_row();
                    ui.label("Background");
                    ui.color_edit_button_srgb(&mut s.chat_background);
                    ui.end_row();
                    ui.label("Font");
                    ui.horizontal(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut s.font_family).desired_width(140.0));
                        ui.add(egui::DragValue::new(&mut s.font_size).range(10.0..=48.0).speed(0.5).suffix(" px"));
                    });
                    ui.end_row();
                    ui.label("Frame rate");
                    ui.add(egui::DragValue::new(&mut s.chat_fps).range(10..=60).suffix(" fps"));
                    ui.end_row();
                    ui.label("Emotes");
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut s.stv, "7TV");
                        ui.checkbox(&mut s.bttv, "BTTV");
                        ui.checkbox(&mut s.ffz, "FFZ");
                        ui.checkbox(&mut s.badges, "Badges");
                    });
                    ui.end_row();
                    ui.label("Hide users");
                    ui.vertical(|ui| {
                        ui.add(
                            egui::TextEdit::multiline(&mut s.hide_users)
                                .desired_rows(2)
                                .desired_width(320.0)
                                .hint_text("names separated by commas or spaces"),
                        );
                        ui.horizontal(|ui| {
                            if ui.small_button("Add common bots").on_hover_text(render::COMMON_BOTS.join(", ")).clicked() {
                                let mut list = render::parse_user_list(&s.hide_users);
                                for b in render::COMMON_BOTS {
                                    if !list.iter().any(|u| u == b) {
                                        list.push(b.to_string());
                                    }
                                }
                                s.hide_users = list.join(", ");
                            }
                            let n = render::parse_user_list(&s.hide_users).len();
                            ui.weak(if n == 0 { "Their messages stay in the chat JSON, only the video skips them.".to_string() } else { format!("{n} hidden in the video, the chat JSON keeps them") });
                        });
                    });
                    ui.end_row();
                });
            });
            let title = format!("Encoding · {}", s.encoder.describe());
            egui::CollapsingHeader::new(title).id_salt("encoding").default_open(false).show(ui, |ui| {
                ui.weak("Used for the chat video and for the stream with chat. A plain video download is never re-encoded.");
                ui.add_space(4.0);
                let format = s.format();
                settings::encoder_ui(ui, &mut s.encoder, found.as_deref(), format);
            });
        }

        ui.add_space(10.0);
        let can = s.video || (has_chat && (s.chat || s.render || s.stitch));
        if ui.add_enabled(can, egui::Button::new(RichText::new("Add to queue").strong()).min_size([160.0, 32.0].into())).clicked() {
            self.enqueue_selected();
        }
        if let Some(m) = &self.message {
            ui.colored_label(Color32::LIGHT_RED, m);
        }
    }

    fn queue_panel(&mut self, ui: &mut egui::Ui) {
        let mut jobs = self.queue.jobs.lock().unwrap();
        let now = std::time::Instant::now();
        // Live speeds need redraws while something runs, even without progress events
        if jobs.iter().any(|j| matches!(j.status, Status::Running | Status::Preparing)) {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(500));
        }
        // Download speed of all running jobs together
        let total: f64 = jobs
            .iter()
            .filter(|j| j.status == Status::Running)
            .flat_map(|j| j.stages.values())
            .filter(|st| !st.done)
            .filter_map(|st| st.rate.as_ref().filter(|r| r.unit == Unit::Bytes)?.current(now))
            .sum();
        ui.horizontal(|ui| {
            ui.label(RichText::new("Queue").strong());
            let any = jobs.iter().any(|j| j.status.finished());
            if ui
                .add_enabled(any, egui::Button::new("Clear finished"))
                .on_hover_text("Removes finished, failed and cancelled jobs from the list. Files stay on disk.")
                .clicked()
            {
                jobs.retain(|j| !j.status.finished());
            }
            let running = jobs.iter().filter(|j| matches!(j.status, Status::Running | Status::Preparing)).count();
            let waiting = jobs.iter().filter(|j| j.status == Status::Queued).count();
            if running + waiting > 0 {
                ui.weak(format!("{running} running, {waiting} waiting, up to {} at once", self.settings.parallel_jobs));
            }
            if running > 0 {
                ui.separator();
                ui.label(RichText::new(format!("Download {:.1} MB/s", total / 1e6)).monospace());
                if let Some(limit) = tvs_core::throttle::limit() {
                    let capped = total >= limit as f64 * 0.9;
                    let text = format!("limit {:.1} MB/s{}", limit as f64 / 1e6, if capped { ", at the limit" } else { "" });
                    ui.colored_label(if capped { Color32::from_rgb(230, 190, 90) } else { Color32::GRAY }, text);
                }
            }
        });
        if jobs.is_empty() {
            ui.weak("Nothing queued yet.");
            return;
        }
        let mut remove = None;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            for job in jobs.iter_mut().rev() {
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.horizontal(|ui| {
                        let (text, color) = match &job.status {
                            Status::Queued => ("Queued", Color32::GRAY),
                            Status::Preparing => ("Looking up", Color32::from_rgb(120, 170, 255)),
                            Status::Running => ("Running", Color32::from_rgb(120, 170, 255)),
                            Status::Done => ("Done", Color32::from_rgb(120, 220, 140)),
                            Status::Failed(_) => ("Failed", Color32::LIGHT_RED),
                            Status::Cancelled => ("Cancelled", Color32::GRAY),
                        };
                        ui.colored_label(color, text);
                        ui.label(RichText::new(&job.title).strong());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if !matches!(job.status, Status::Running | Status::Preparing)
                                && ui.button("Remove").on_hover_text("Remove from the list. Files stay on disk.").clicked()
                            {
                                job.cancel.cancel();
                                remove = Some(job.id);
                            }
                            if !job.status.finished() && ui.button("Cancel").clicked() {
                                job.cancel.cancel();
                            }
                            if ui.button("Open folder").clicked() {
                                let _ = open::that(&job.output_dir);
                            }
                        });
                    });
                    let active = job.status == Status::Running;
                    for st in job.stages.values() {
                        ui.horizontal(|ui| {
                            ui.add_sized([70.0, 18.0], egui::Label::new(st.label.as_str()));
                            ui.add(egui::ProgressBar::new(st.frac).desired_width(260.0).show_percentage());
                            let speed = st.rate.as_ref().and_then(|r| {
                                if st.done || !active {
                                    r.average().map(|v| format!("avg {}", r.format(v)))
                                } else {
                                    r.current(now).map(|v| r.format(v))
                                }
                            });
                            if let Some(speed) = speed {
                                ui.add_sized([150.0, 18.0], egui::Label::new(RichText::new(speed).monospace()));
                            }
                            ui.weak(&st.detail);
                        });
                    }
                    if let Status::Failed(e) = &job.status {
                        ui.colored_label(Color32::LIGHT_RED, e);
                    }
                    for w in job.warnings.iter().take(5) {
                        ui.colored_label(Color32::from_rgb(230, 190, 90), w);
                    }
                    if let Some(out) = &job.outputs {
                        for p in [&out.stitched, &out.video, &out.chat_video, &out.chat_json].into_iter().flatten() {
                            ui.weak(p.display().to_string());
                        }
                    }
                });
                ui.add_space(4.0);
            }
        });
        if let Some(id) = remove {
            jobs.retain(|j| j.id != id);
        }
    }

    fn links_window(&mut self, ctx: &egui::Context) {
        let mut open = self.show_links;
        let mut add = Vec::new();
        egui::Window::new("Add links").open(&mut open).collapsible(false).default_width(520.0).show(ctx, |ui| {
            ui.label("One VOD or clip link per line. Each one is added with the current options and the list quality from Settings.");
            ui.add(egui::TextEdit::multiline(&mut self.links).desired_rows(10).desired_width(f32::INFINITY));
            let lines: Vec<&str> = self.links.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
            let targets: Vec<Target> = lines.iter().filter_map(|l| Target::parse(l)).collect();
            ui.horizontal(|ui| {
                if ui.add_enabled(!targets.is_empty(), egui::Button::new(format!("Add {} to queue", targets.len()))).clicked() {
                    add = targets
                        .iter()
                        .map(|t| {
                            let title = match t {
                                Target::Vod(id) => format!("VOD {id}"),
                                Target::Clip(slug) => format!("Clip {slug}"),
                            };
                            (t.clone(), title)
                        })
                        .collect();
                }
                let bad = lines.len() - targets.len();
                if bad > 0 {
                    ui.colored_label(Color32::LIGHT_RED, format!("{bad} line(s) are not a VOD or clip link"));
                }
            });
        });
        if !add.is_empty() {
            self.enqueue_targets(add);
            self.links.clear();
            open = false;
        }
        self.show_links = open;
    }

    fn settings_window(&mut self, ctx: &egui::Context) {
        if !self.show_settings {
            self.cache = None;
            return;
        }
        let cache = self.cache.get_or_insert_with(|| {
            let slot = Arc::new(Mutex::new(None));
            let (s, c) = (slot.clone(), ctx.clone());
            std::thread::spawn(move || {
                *s.lock().unwrap() = Some(settings::cache_size(&tvs_core::chat::assets::default_cache_dir()));
                c.request_repaint();
            });
            slot
        });
        let size = *cache.lock().unwrap();
        let mut open = true;
        if settings::window(ctx, &mut open, &mut self.settings, size) {
            let _ = std::fs::remove_dir_all(tvs_core::chat::assets::default_cache_dir());
            self.cache = None;
        }
        self.show_settings = open;
    }

    /// Applies settings that live outside the GUI and picks a working encoder once detection is done.
    fn apply_settings(&mut self, ctx: &egui::Context) {
        let s = &mut self.settings;
        if ctx.options(|o| o.theme_preference) != s.theme() {
            ctx.set_theme(s.theme());
        }
        tvs_core::throttle::set_limit((s.bandwidth_mb > 0.0).then(|| (s.bandwidth_mb as f64 * 1e6) as u64));
        self.queue.set_limit(s.parallel_jobs);
        if !self.encoders_checked {
            if let Some(Ok(found)) = self.encoders.lock().unwrap().as_ref() {
                self.encoders_checked = true;
                let e = &mut s.encoder;
                if e.custom.trim().is_empty() && !found.contains(&(e.codec, e.device)) {
                    // Same codec on another device, else the first that works
                    let pick = found.iter().find(|f| f.0 == e.codec).or(found.first());
                    if let Some(&(c, d)) = pick {
                        e.codec = c;
                        e.device = d;
                    }
                }
            }
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.apply_settings(&ctx);
        egui::Panel::top("top").show(ui, |ui| self.top_bar(ui));
        egui::Panel::bottom("queue").resizable(true).default_size(240.0).min_size(160.0).show(ui, |ui| {
            ui.set_min_height(ui.available_height());
            ui.add_space(4.0);
            self.queue_panel(ui);
        });
        egui::Panel::left("channel").resizable(true).default_size(360.0).min_size(280.0).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.add_space(6.0);
            self.channel_panel(ui);
        });
        egui::CentralPanel::default().show(ui, |ui| {
            ui.add_space(6.0);
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| self.video_panel(ui));
        });
        self.links_window(&ctx);
        self.settings_window(&ctx);
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, "settings", &self.settings);
    }
}

fn spawn_slot<T: Send + 'static>(
    rt: &tokio::runtime::Runtime,
    ctx: &egui::Context,
    fut: impl Future<Output = Result<T, String>> + Send + 'static,
) -> Slot<T> {
    let slot: Slot<T> = Arc::new(Mutex::new(None));
    let (s, ctx) = (slot.clone(), ctx.clone());
    rt.spawn(async move {
        let r = fut.await;
        *s.lock().unwrap() = Some(r);
        ctx.request_repaint();
    });
    slot
}

/// Start and end in seconds, None for an empty field. None overall when a field is invalid.
fn trim_range(start: &str, end: &str, length: f64) -> Option<(Option<f64>, Option<f64>)> {
    let read = |t: &str| match time_field::value(t, length) {
        TimeValue::Empty => Some(None),
        TimeValue::Valid(v) => Some(Some(v)),
        TimeValue::Invalid(_) => None,
    };
    let (a, b) = (read(start)?, read(end)?);
    if b.unwrap_or(length) <= a.unwrap_or(0.0) {
        return None;
    }
    Some((a, b))
}

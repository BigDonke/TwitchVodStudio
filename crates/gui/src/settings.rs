//! Saved settings, the settings window and the encoder picker.

use std::path::PathBuf;

use eframe::egui::{self, Color32, RichText};
use serde::{Deserialize, Serialize};
use tvs_core::chat::assets::AssetOptions;
use tvs_core::encode::{self, Codec, Device, EncoderSpec, Speed};
use tvs_core::ffmpeg::OutputFormat;
use tvs_core::pipeline::{JobOptions, QualityPref, TEMPLATE_KEYS};
use tvs_core::render::{parse_user_list, RenderOptions};
use tvs_core::stitch::{ChatSide, Overlay};

#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
pub struct Settings {
    pub output_dir: PathBuf,
    pub video: bool,
    pub chat: bool,
    pub render: bool,
    pub stitch: bool,
    pub side: ChatSide,
    /// Box used when `side` is `Overlay`.
    pub overlay: Overlay,
    pub chat_background: [u8; 3],
    /// Users left out of the chat render, as typed.
    pub hide_users: String,
    pub keep_parts: bool,
    pub chat_width: u32,
    pub font_size: f32,
    pub font_family: String,
    pub chat_fps: u32,
    pub bttv: bool,
    pub ffz: bool,
    pub stv: bool,
    pub badges: bool,
    pub video_threads: usize,
    pub chat_parallel: usize,
    /// `mp4`, `mkv` or `mov`.
    pub format: String,
    pub encoder: EncoderSpec,
    pub template: String,
    /// MB/s for all downloads together, 0 means no limit.
    pub bandwidth_mb: f32,
    pub parallel_jobs: usize,
    /// Quality for jobs added from a list, see `QualityPref::parse`.
    pub quality: String,
    /// `dark`, `light` or `system`.
    pub theme: String,
}

impl Default for Settings {
    fn default() -> Self {
        let r = RenderOptions::default();
        Self {
            output_dir: dirs_video().join("TwitchVodStudio"),
            video: true,
            chat: true,
            render: true,
            stitch: true,
            side: ChatSide::Right,
            overlay: Overlay::default(),
            chat_background: r.background,
            hide_users: String::new(),
            keep_parts: false,
            chat_width: r.width,
            font_size: r.font_size,
            font_family: r.font_family,
            chat_fps: r.fps,
            bttv: true,
            ffz: true,
            stv: true,
            badges: true,
            video_threads: 16,
            chat_parallel: 4,
            format: "mp4".into(),
            encoder: EncoderSpec::default(),
            template: tvs_core::pipeline::DEFAULT_TEMPLATE.into(),
            bandwidth_mb: 0.0,
            parallel_jobs: 1,
            quality: "best".into(),
            theme: "dark".into(),
        }
    }
}

fn dirs_video() -> PathBuf {
    std::env::var_os("USERPROFILE").map(|p| PathBuf::from(p).join("Videos")).unwrap_or_else(|| PathBuf::from("."))
}

impl Settings {
    pub fn format(&self) -> OutputFormat {
        OutputFormat::ALL.into_iter().find(|f| f.ext() == self.format).unwrap_or_default()
    }

    pub fn quality_pref(&self) -> QualityPref {
        QualityPref::parse(&self.quality).unwrap_or_default()
    }

    pub fn theme(&self) -> egui::ThemePreference {
        match self.theme.as_str() {
            "light" => egui::ThemePreference::Light,
            "system" => egui::ThemePreference::System,
            _ => egui::ThemePreference::Dark,
        }
    }

    pub fn job_options(&self, start: Option<f64>, end: Option<f64>) -> JobOptions {
        JobOptions {
            output_dir: self.output_dir.clone(),
            template: self.template.clone(),
            format: self.format(),
            video: self.video,
            chat: self.chat,
            // With stitching on, the separate chat video is one of the kept parts
            render: if self.stitch { self.keep_parts } else { self.render },
            stitch: self.stitch,
            side: self.side,
            overlay: self.overlay,
            keep_parts: self.keep_parts,
            quality: self.quality_pref(),
            start,
            end,
            render_opts: RenderOptions {
                width: self.chat_width,
                fps: self.chat_fps,
                font_family: self.font_family.clone(),
                font_size: self.font_size,
                background: self.chat_background,
                ignore_users: parse_user_list(&self.hide_users),
                encoder: self.encoder.clone(),
                ..Default::default()
            },
            asset_opts: AssetOptions { bttv: self.bttv, ffz: self.ffz, stv: self.stv, badges: self.badges, ..Default::default() },
            video_threads: self.video_threads,
            chat_parallel: self.chat_parallel,
        }
    }
}

pub const QUALITY_CHOICES: [(&str, &str); 7] = [
    ("best", "Best (source)"),
    ("1080", "Up to 1080p"),
    ("720", "Up to 720p"),
    ("480", "Up to 480p"),
    ("360", "Up to 360p"),
    ("160", "Lowest"),
    ("audio", "Audio only"),
];

/// Cache size in bytes, None while counting.
pub type CacheSize = Option<u64>;

pub fn cache_size(dir: &std::path::Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
    entries
        .flatten()
        .map(|e| match e.metadata() {
            Ok(m) if m.is_dir() => cache_size(&e.path()),
            Ok(m) => m.len(),
            Err(_) => 0,
        })
        .sum()
}

/// Returns true when the user asked to clear the cache.
pub fn window(ctx: &egui::Context, open: &mut bool, s: &mut Settings, cache: CacheSize) -> bool {
    let mut clear = false;
    egui::Window::new("Settings").open(open).resizable(false).collapsible(false).show(ctx, |ui| {
        egui::Grid::new("settings_grid").num_columns(2).spacing([12.0, 10.0]).show(ui, |ui| {
            ui.label("Theme");
            ui.horizontal(|ui| {
                for (v, l) in [("dark", "Dark"), ("light", "Light"), ("system", "Follow Windows")] {
                    ui.radio_value(&mut s.theme, v.to_string(), l);
                }
            });
            ui.end_row();

            ui.label("File name");
            ui.vertical(|ui| {
                ui.add(egui::TextEdit::singleline(&mut s.template).desired_width(320.0));
                ui.weak(format!("Keys: {TEMPLATE_KEYS}"));
            });
            ui.end_row();

            ui.label("Quality for lists");
            egui::ComboBox::from_id_salt("pref_quality")
                .selected_text(QUALITY_CHOICES.iter().find(|c| c.0 == s.quality).map_or("Best (source)", |c| c.1))
                .show_ui(ui, |ui| {
                    for (v, l) in QUALITY_CHOICES {
                        ui.selectable_value(&mut s.quality, v.to_string(), l);
                    }
                })
                .response
                .on_hover_text("Used for jobs added from the channel list selection or the link list.");
            ui.end_row();

            ui.label("Jobs at once");
            ui.add(egui::DragValue::new(&mut s.parallel_jobs).range(1..=4));
            ui.end_row();

            ui.label("Speed limit");
            ui.horizontal(|ui| {
                ui.add(egui::DragValue::new(&mut s.bandwidth_mb).range(0.0..=1000.0).speed(0.5).suffix(" MB/s"));
                ui.weak(if s.bandwidth_mb > 0.0 { "for all downloads together" } else { "0 means no limit" });
            });
            ui.end_row();

            ui.label("Video threads");
            ui.add(egui::DragValue::new(&mut s.video_threads).range(1..=64))
                .on_hover_text("Segments downloaded at the same time for one video.");
            ui.end_row();

            ui.label("Chat ranges");
            ui.add(egui::DragValue::new(&mut s.chat_parallel).range(1..=8)).on_hover_text(
                "Parts of the chat downloaded at the same time. Above 4 Twitch starts returning empty pages.",
            );
            ui.end_row();

            ui.label("Emote cache");
            ui.horizontal(|ui| {
                match cache {
                    None => ui.spinner(),
                    Some(b) => ui.label(format!("{:.0} MB", b as f64 / 1e6)),
                };
                if ui.button("Clear").clicked() {
                    clear = true;
                }
                if ui.button("Open").clicked() {
                    let _ = open::that(tvs_core::chat::assets::default_cache_dir());
                }
            });
            ui.end_row();
        });
        ui.add_space(6.0);
        if ui.button("Restore defaults").clicked() {
            *s = Settings { output_dir: s.output_dir.clone(), ..Default::default() };
        }
    });
    clear
}

/// Codec, device, speed, quality and custom arguments. `found` is None while detecting.
pub fn encoder_ui(ui: &mut egui::Ui, e: &mut EncoderSpec, found: Option<&[(Codec, Device)]>, format: OutputFormat) {
    let ok = |c: Codec, d: Device| found.is_none_or(|f| f.contains(&(c, d)));
    egui::Grid::new("encoder_grid").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
        ui.label("Codec");
        ui.horizontal(|ui| {
            for c in Codec::ALL {
                let any = Device::ALL.iter().any(|&d| ok(c, d));
                if ui.add_enabled(any, egui::RadioButton::new(e.codec == c, c.label())).clicked() {
                    e.codec = c;
                    if !ok(c, e.device) {
                        e.device = Device::ALL.into_iter().find(|&d| ok(c, d)).unwrap_or(Device::Cpu);
                    }
                }
            }
        });
        ui.end_row();

        ui.label("Runs on");
        ui.horizontal(|ui| {
            for d in Device::ALL {
                if ok(e.codec, d) {
                    ui.radio_value(&mut e.device, d, d.label());
                }
            }
            if found.is_none() {
                ui.spinner();
                ui.weak("checking encoders");
            }
        });
        ui.end_row();

        ui.label("Speed");
        ui.horizontal(|ui| {
            for sp in Speed::ALL {
                ui.radio_value(&mut e.speed, sp, sp.label());
            }
        });
        ui.end_row();

        ui.label("Quality");
        ui.horizontal(|ui| {
            ui.add(egui::Slider::new(&mut e.quality, encode::QUALITY_RANGE));
            ui.weak("lower is better and bigger, 21 is the default");
        });
        ui.end_row();

        ui.label("Custom ffmpeg");
        ui.vertical(|ui| {
            ui.add(egui::TextEdit::singleline(&mut e.custom).hint_text("-c:v libx264 -crf 18 -pix_fmt yuv420p").desired_width(360.0));
            ui.weak("Replaces the video encoder arguments above when filled in.");
        });
        ui.end_row();
    });
    if !e.custom.trim().is_empty() {
        ui.colored_label(Color32::from_rgb(230, 190, 90), "Custom arguments are in use, the options above are ignored.");
    } else if let Some(why) = e.check_format(format) {
        ui.colored_label(Color32::LIGHT_RED, why);
    } else if found.is_some_and(|f| !f.contains(&(e.codec, e.device))) {
        ui.colored_label(Color32::LIGHT_RED, format!("{} does not work on this PC.", e.name()));
    } else {
        ui.weak(RichText::new(format!("ffmpeg encoder: {}", e.name())));
    }
}

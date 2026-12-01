//! Video encoder choice for the chat render and the stitch. The stream itself is
//! never re-encoded unless it is stitched.

use std::path::Path;

use futures::future::join_all;
use serde::{Deserialize, Serialize};

use crate::ffmpeg::OutputFormat;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum Codec {
    #[default]
    H264,
    Hevc,
    Av1,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum Device {
    #[default]
    Nvidia,
    Intel,
    Amd,
    Cpu,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Speed {
    #[default]
    Fast,
    Balanced,
    Quality,
}

impl Codec {
    pub const ALL: [Codec; 3] = [Codec::H264, Codec::Hevc, Codec::Av1];
    pub fn label(self) -> &'static str {
        match self {
            Codec::H264 => "H.264",
            Codec::Hevc => "HEVC (H.265)",
            Codec::Av1 => "AV1",
        }
    }
}

impl Device {
    pub const ALL: [Device; 4] = [Device::Nvidia, Device::Intel, Device::Amd, Device::Cpu];
    pub fn label(self) -> &'static str {
        match self {
            Device::Nvidia => "NVIDIA GPU",
            Device::Intel => "Intel GPU",
            Device::Amd => "AMD GPU",
            Device::Cpu => "CPU",
        }
    }
}

impl Speed {
    pub const ALL: [Speed; 3] = [Speed::Fast, Speed::Balanced, Speed::Quality];
    pub fn label(self) -> &'static str {
        match self {
            Speed::Fast => "Fast",
            Speed::Balanced => "Balanced",
            Speed::Quality => "Best quality",
        }
    }
}

/// ffmpeg encoder name, for example `hevc_nvenc`.
pub fn encoder_name(codec: Codec, device: Device) -> &'static str {
    use {Codec::*, Device::*};
    match (codec, device) {
        (H264, Nvidia) => "h264_nvenc",
        (Hevc, Nvidia) => "hevc_nvenc",
        (Av1, Nvidia) => "av1_nvenc",
        (H264, Intel) => "h264_qsv",
        (Hevc, Intel) => "hevc_qsv",
        (Av1, Intel) => "av1_qsv",
        (H264, Amd) => "h264_amf",
        (Hevc, Amd) => "hevc_amf",
        (Av1, Amd) => "av1_amf",
        (H264, Cpu) => "libx264",
        (Hevc, Cpu) => "libx265",
        (Av1, Cpu) => "libsvtav1",
    }
}

pub const QUALITY_RANGE: std::ops::RangeInclusive<u8> = 14..=35;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EncoderSpec {
    pub codec: Codec,
    pub device: Device,
    pub speed: Speed,
    /// Constant quality, lower is better and bigger. On the h264_nvenc CQ scale,
    /// the other encoders are shifted to match it (see `quality_value`).
    pub quality: u8,
    /// Replaces the generated encoder arguments when not empty.
    pub custom: String,
}

impl Default for EncoderSpec {
    fn default() -> Self {
        Self { codec: Codec::H264, device: Device::Nvidia, speed: Speed::Fast, quality: 21, custom: String::new() }
    }
}

impl EncoderSpec {
    pub fn cpu() -> Self {
        Self { device: Device::Cpu, ..Self::default() }
    }

    pub fn name(&self) -> &'static str {
        encoder_name(self.codec, self.device)
    }

    pub fn describe(&self) -> String {
        if !self.custom.trim().is_empty() {
            return format!("custom: {}", self.custom.trim());
        }
        format!("{} on {}, {}, quality {}", self.codec.label(), self.device.label(), self.speed.label(), self.quality)
    }

    /// Why this encoder cannot write `format`, if it cannot.
    pub fn check_format(&self, format: OutputFormat) -> Option<String> {
        (self.codec == Codec::Av1 && format == OutputFormat::Mov && self.custom.trim().is_empty())
            .then(|| "AV1 does not go into MOV. Pick MP4 or MKV.".to_string())
    }

    /// The quality number this encoder gets. Offsets were measured with VMAF on a
    /// 1080p60 stream so that one slider value looks about the same everywhere.
    /// h264_nvenc CQ 21 gave VMAF 93.9. hevc_nvenc needs +2, libx264 -6, libx265 -5,
    /// SVT-AV1 +6. Intel, AMD and av1_nvenc are not measured (no such hardware here).
    pub fn quality_value(&self) -> u8 {
        let offset: i32 = match (self.device, self.codec) {
            (Device::Nvidia, Codec::Hevc) => 2,
            (Device::Cpu, Codec::H264) => -6,
            (Device::Cpu, Codec::Hevc) => -5,
            (Device::Cpu, Codec::Av1) => 6,
            _ => 0,
        };
        (self.quality as i32 + offset).clamp(0, 51) as u8
    }

    /// Video encoder arguments including the pixel format.
    pub fn args(&self, output: &Path) -> Vec<String> {
        if !self.custom.trim().is_empty() {
            return split_args(&self.custom);
        }
        let q = self.quality_value().to_string();
        let s = |fast: &'static str, balanced: &'static str, quality: &'static str| match self.speed {
            Speed::Fast => fast,
            Speed::Balanced => balanced,
            Speed::Quality => quality,
        };
        let mut a: Vec<String> = vec!["-c:v".into(), self.name().into()];
        let mut push = |items: &[&str]| a.extend(items.iter().map(|x| x.to_string()));
        match (self.device, self.codec) {
            // p2 is 3.4x faster than p5 on an RTX 3070 with SSIM 0.996 against it
            (Device::Nvidia, _) => push(&["-preset", s("p2", "p4", "p6"), "-rc", "vbr", "-cq", &q, "-b:v", "0"]),
            (Device::Intel, _) => push(&["-preset", s("veryfast", "medium", "slower"), "-global_quality", &q]),
            (Device::Amd, _) => {
                push(&["-quality", s("speed", "balanced", "quality"), "-rc", "cqp", "-qp_i", &q, "-qp_p", &q])
            }
            // SVT-AV1 warns about artifacts at preset 10 and above
            (Device::Cpu, Codec::Av1) => push(&["-preset", s("8", "6", "4"), "-crf", &q]),
            (Device::Cpu, _) => push(&["-preset", s("veryfast", "medium", "slow"), "-crf", &q]),
        }
        // QSV wants NV12, the others take yuv420p
        push(&["-pix_fmt", if self.device == Device::Intel { "nv12" } else { "yuv420p" }]);
        if self.codec == Codec::Hevc && OutputFormat::from_path(output) != OutputFormat::Mkv {
            // Apple players only open HEVC in MP4/MOV with this tag
            push(&["-tag:v", "hvc1"]);
        }
        a
    }
}

/// Splits a custom argument string on spaces, keeping "quoted parts" together.
pub fn split_args(text: &str) -> Vec<String> {
    let (mut out, mut cur, mut quoted) = (Vec::new(), String::new(), false);
    for c in text.trim().chars() {
        match c {
            '"' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Every codec and device pair that encodes a test frame on this PC.
pub async fn detect() -> Vec<(Codec, Device)> {
    let pairs: Vec<(Codec, Device)> =
        Device::ALL.iter().flat_map(|&d| Codec::ALL.iter().map(move |&c| (c, d))).collect();
    let tests = pairs.iter().map(|&(c, d)| async move {
        // 256x256 because some hardware encoders refuse very small frames.
        // Judged by the exit code, SVT-AV1 prints info lines even when it works.
        let Ok(mut cmd) = crate::ffmpeg::ffmpeg() else { return None };
        let ok = cmd
            .args(["-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i", "color=c=black:s=256x256:d=0.2"])
            .args(["-frames:v", "3", "-c:v", encoder_name(c, d), "-f", "null", "-"])
            .output()
            .await
            .map(|o| o.status.success())
            .unwrap_or(false);
        ok.then_some((c, d))
    });
    join_all(tests).await.into_iter().flatten().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn args() {
        let nv = EncoderSpec::default().args(Path::new("a.mp4"));
        assert_eq!(nv.join(" "), "-c:v h264_nvenc -preset p2 -rc vbr -cq 21 -b:v 0 -pix_fmt yuv420p");
        let x265 = EncoderSpec { codec: Codec::Hevc, device: Device::Cpu, ..Default::default() }.args(Path::new("a.mov"));
        assert!(x265.join(" ").ends_with("-tag:v hvc1"));
        assert_eq!(split_args(r#"-c:v libx264  -x264-params "a=1 b" "#), ["-c:v", "libx264", "-x264-params", "a=1 b"]);
    }
}

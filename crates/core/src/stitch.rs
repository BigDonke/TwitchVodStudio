//! Where the chat goes in the combined video: beside the stream (the frame gets
//! wider) or inside the picture. The renderer pipes its frames straight into the
//! ffmpeg that combines them, see `render::RenderTarget::Compose`. This is the
//! only step that re-encodes the stream. Audio is copied.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ChatSide {
    Left,
    #[default]
    Right,
    /// On top of the stream, placed by `Overlay`.
    Overlay,
}

/// Chat box inside the picture. Position and size are percent of the video frame.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Overlay {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    /// Background opacity in percent, 0 is fully see-through.
    pub opacity: f32,
    /// Dark outline around the text, for reading it on top of the stream.
    pub outline: bool,
}

impl Default for Overlay {
    fn default() -> Self {
        Self { x: 74.0, y: 4.0, width: 24.0, height: 60.0, opacity: 40.0, outline: true }
    }
}

impl Overlay {
    /// Keeps the box inside the frame and at least 5% big.
    pub fn clamp(&mut self) {
        self.width = self.width.clamp(5.0, 100.0);
        self.height = self.height.clamp(5.0, 100.0);
        self.x = self.x.clamp(0.0, 100.0 - self.width);
        self.y = self.y.clamp(0.0, 100.0 - self.height);
        self.opacity = self.opacity.clamp(0.0, 100.0);
    }

    /// Box in pixels on a `w` x `h` video, sizes even for yuv420p.
    pub fn pixels(&self, w: u32, h: u32) -> (u32, u32, u32, u32) {
        let mut o = *self;
        o.clamp();
        let even = |v: f32, max: u32| ((v.round() as u32) & !1).clamp(2, max.max(2) & !1);
        let (bw, bh) = (even(w as f32 * o.width / 100.0, w), even(h as f32 * o.height / 100.0, h));
        let x = ((w as f32 * o.x / 100.0).round() as u32).min(w.saturating_sub(bw));
        let y = ((h as f32 * o.y / 100.0).round() as u32).min(h.saturating_sub(bh));
        (x, y, bw, bh)
    }
}

/// Chat panel size to render and the filter that puts it onto a `w` x `h` video.
/// The filter reads `[0:v]` (stream) and `[1:v]` (chat) and gives `[v]`.
/// `overlay` emits one frame per stream frame and holds the latest chat frame,
/// `hstack` doubled the frame count when the timestamps did not line up.
pub fn layout(side: ChatSide, overlay: &Overlay, panel_width: u32, w: u32, h: u32) -> (u32, u32, String) {
    let cw = panel_width.div_ceil(2) * 2;
    let ch = h.div_ceil(2) * 2;
    match side {
        ChatSide::Left => {
            (cw, ch, format!("[0:v]pad=iw+{cw}:ih:{cw}:0[b];[b][1:v]overlay=x=0:y=0:eof_action=repeat[v]"))
        }
        ChatSide::Right => (
            cw,
            ch,
            format!("[0:v]pad=iw+{cw}:ih:0:0[b];[b][1:v]overlay=x=main_w-overlay_w:y=0:eof_action=repeat[v]"),
        ),
        ChatSide::Overlay => {
            let (x, y, bw, bh) = overlay.pixels(w, h);
            (bw, bh, format!("[0:v][1:v]overlay=x={x}:y={y}:eof_action=repeat[v]"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlay_pixels() {
        let o = Overlay::default();
        assert_eq!(o.pixels(1920, 1080), (1421, 43, 460, 648));
        // Pushed back inside the frame
        let o = Overlay { x: 90.0, y: 90.0, width: 30.0, height: 30.0, ..Default::default() };
        assert_eq!(o.pixels(1920, 1080), (1344, 756, 576, 324));
        let (w, h, f) = layout(ChatSide::Left, &o, 401, 1920, 1080);
        assert_eq!((w, h), (402, 1080));
        assert!(f.starts_with("[0:v]pad=iw+402:ih:402:0"));
    }
}

//! Editor for the chat inside the picture. A small copy of the frame where the
//! chat box can be dragged and resized, plus exact numbers.

use eframe::egui::{self, Align2, Color32, FontId, Rect, Sense, Stroke, StrokeKind, Vec2};
use tvs_core::stitch::Overlay;

const ACCENT: Color32 = Color32::from_rgb(145, 70, 255);

/// `video` is the frame size, used for the shape of the preview and the pixel sizes.
pub fn editor(ui: &mut egui::Ui, o: &mut Overlay, bg: &mut [u8; 3], video: (u32, u32)) {
    let (vw, vh) = (video.0.max(16), video.1.max(16));
    let width = ui.available_width().min(440.0);
    let (frame, _) = ui.allocate_exact_size(Vec2::new(width, width * vh as f32 / vw as f32), Sense::hover());
    let to_screen = |x: f32, y: f32| frame.min + Vec2::new(x / 100.0 * frame.width(), y / 100.0 * frame.height());
    let pct = |d: Vec2| (d.x / frame.width() * 100.0, d.y / frame.height() * 100.0);

    // Body moves the box, the corner handle resizes it. The handle is registered last so it wins.
    let rect = Rect::from_min_max(to_screen(o.x, o.y), to_screen(o.x + o.width, o.y + o.height));
    let body = ui.interact(rect, ui.scope_id().with("overlay_body"), Sense::drag());
    let handle_rect = Rect::from_center_size(rect.max, Vec2::splat(16.0));
    let handle = ui.interact(handle_rect, ui.scope_id().with("overlay_handle"), Sense::drag());
    if handle.dragged() {
        let (dx, dy) = pct(handle.drag_delta());
        o.width = (o.width + dx).clamp(5.0, 100.0 - o.x);
        o.height = (o.height + dy).clamp(5.0, 100.0 - o.y);
    } else if body.dragged() {
        let (dx, dy) = pct(body.drag_delta());
        o.x = (o.x + dx).clamp(0.0, 100.0 - o.width);
        o.y = (o.y + dy).clamp(0.0, 100.0 - o.height);
    }
    o.clamp();
    if handle.hovered() || handle.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeNwSe);
    } else if body.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
    } else if body.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
    }

    let painter = ui.painter_at(frame.expand(10.0));
    painter.rect_filled(frame, 4.0, Color32::from_gray(45));
    painter.text(frame.center(), Align2::CENTER_CENTER, format!("stream {vw} x {vh}"), FontId::proportional(13.0), Color32::from_gray(110));
    let rect = Rect::from_min_max(to_screen(o.x, o.y), to_screen(o.x + o.width, o.y + o.height));
    let alpha = (o.opacity * 2.55).round() as u8;
    painter.rect_filled(rect, 2.0, Color32::from_rgba_unmultiplied(bg[0], bg[1], bg[2], alpha));
    // A few lines standing in for messages, bottom up like the real chat
    let line_h = 7.0;
    let mut y = rect.max.y - 6.0;
    let mut i = 0;
    while y - line_h > rect.min.y + 4.0 {
        let frac = [0.8, 0.55, 0.9, 0.4, 0.7, 0.6][i % 6];
        let x0 = rect.min.x + 5.0;
        let x1 = (x0 + (rect.width() - 10.0) * frac).max(x0 + 2.0);
        let name = (x0 + 18.0).min(x1);
        painter.rect_filled(Rect::from_min_max(egui::pos2(x0, y - 4.0), egui::pos2(name, y)), 1.0, ACCENT);
        painter.rect_filled(Rect::from_min_max(egui::pos2(name + 3.0, y - 4.0), egui::pos2(x1, y)), 1.0, Color32::from_gray(200));
        y -= line_h;
        i += 1;
    }
    let stroke = if body.hovered() || body.dragged() || handle.dragged() { 2.0 } else { 1.5 };
    painter.rect_stroke(rect, 2.0, Stroke::new(stroke, ACCENT), StrokeKind::Inside);
    painter.rect_filled(Rect::from_center_size(rect.max - Vec2::splat(4.0), Vec2::splat(9.0)), 2.0, ACCENT);
    ui.weak("Drag the box to move it, drag its corner to resize it.");
    ui.add_space(6.0);

    let (_, _, bw, bh) = o.pixels(vw, vh);
    egui::Grid::new("overlay_grid").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
        ui.label("Position");
        ui.horizontal(|ui| {
            ui.add(egui::DragValue::new(&mut o.x).range(0.0..=95.0).speed(0.2).prefix("x ").suffix(" %").max_decimals(1));
            ui.add(egui::DragValue::new(&mut o.y).range(0.0..=95.0).speed(0.2).prefix("y ").suffix(" %").max_decimals(1));
            for (label, x, y) in [("Top left", 0.0, 0.0), ("Top right", 100.0, 0.0), ("Bottom left", 0.0, 100.0), ("Bottom right", 100.0, 100.0)] {
                if ui.small_button(label).clicked() {
                    // 2% margin from the chosen corner
                    o.x = if x > 0.0 { 98.0 - o.width } else { 2.0 };
                    o.y = if y > 0.0 { 98.0 - o.height } else { 2.0 };
                }
            }
        });
        ui.end_row();

        ui.label("Size");
        ui.horizontal(|ui| {
            ui.add(egui::DragValue::new(&mut o.width).range(5.0..=100.0).speed(0.2).prefix("w ").suffix(" %").max_decimals(1));
            ui.add(egui::DragValue::new(&mut o.height).range(5.0..=100.0).speed(0.2).prefix("h ").suffix(" %").max_decimals(1));
            ui.weak(format!("{bw} x {bh} px"));
        });
        ui.end_row();

        ui.label("Background");
        ui.horizontal(|ui| {
            ui.color_edit_button_srgb(bg);
            ui.add(egui::Slider::new(&mut o.opacity, 0.0..=100.0).suffix(" %").max_decimals(0).text("opacity"));
        });
        ui.end_row();

        ui.label("Text");
        ui.checkbox(&mut o.outline, "Dark outline, easier to read on the stream");
        ui.end_row();
    });
    o.clamp();
}

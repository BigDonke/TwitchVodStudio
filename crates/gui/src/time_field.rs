//! Masked `hh:mm:ss` input. Digits fill the positions left to right and the
//! colons are inserted automatically. Unfilled positions count as zero.

use eframe::egui::{self, text::CCursor, text::CCursorRange, Color32};

pub enum TimeValue {
    Empty,
    Valid(f64),
    Invalid(&'static str),
}

/// Reads the masked text. `013` means 01:30:00.
pub fn value(text: &str, max: f64) -> TimeValue {
    let digits: String = text.chars().filter(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return TimeValue::Empty;
    }
    let padded = format!("{digits:0<6}");
    let n = |r: std::ops::Range<usize>| padded[r].parse::<u32>().unwrap_or(0);
    let (h, m, s) = (n(0..2), n(2..4), n(4..6));
    if m >= 60 || s >= 60 {
        return TimeValue::Invalid("minutes and seconds go up to 59");
    }
    let t = (h * 3600 + m * 60 + s) as f64;
    if t > max {
        return TimeValue::Invalid("past the end of the video");
    }
    TimeValue::Valid(t)
}

fn mask(digits: &str) -> String {
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i == 2 || i == 4 {
            out.push(':');
        }
        out.push(c);
    }
    // Trailing colon moves the cursor to the next position right away
    if digits.len() == 2 || digits.len() == 4 {
        out.push(':');
    }
    out
}

fn digits_of(seconds: f64) -> String {
    let s = seconds.max(0.0) as u64;
    format!("{:02}{:02}{:02}", (s / 3600).min(99), s / 60 % 60, s % 60)
}

pub fn short(seconds: f64) -> String {
    let s = seconds as u64;
    match (s / 3600, s / 60 % 60, s % 60) {
        (0, 0, s) => format!("{s}s"),
        (0, m, 0) => format!("{m}m"),
        (0, m, s) => format!("{m}m {s}s"),
        (h, 0, 0) => format!("{h}h"),
        (h, m, 0) => format!("{h}h {m}m"),
        (h, m, s) => format!("{h}h {m}m {s}s"),
    }
}

/// Shows the field and a note on how the input was read.
pub fn show(ui: &mut egui::Ui, text: &mut String, id: &str, hint: &str, max: f64) -> TimeValue {
    let before = text.clone();
    let out = egui::TextEdit::singleline(text).id_salt(id).hint_text(hint).desired_width(78.0).show(ui);
    if out.response.changed() {
        let old: String = before.chars().filter(char::is_ascii_digit).collect();
        let mut digits: String = text.chars().filter(char::is_ascii_digit).collect();
        if text.chars().count() > before.chars().count() + 1 {
            // A paste like 1:02:03 or 1h2m3s
            if let Some(t) = tvs_core::util::parse_time(text) {
                digits = digits_of(t);
            }
        } else if text.len() < before.len() && digits == old {
            // Backspace over an auto colon removes the digit before it
            digits.pop();
        }
        digits.truncate(6);
        *text = mask(&digits);
        let mut state = out.state;
        let end = CCursor::new(text.chars().count());
        state.cursor.set_char_range(Some(CCursorRange::one(end)));
        state.store(ui.ctx(), out.response.id);
    }
    let v = value(text, max);
    match &v {
        TimeValue::Empty => {}
        TimeValue::Valid(t) => {
            ui.weak(short(*t));
        }
        TimeValue::Invalid(why) => {
            ui.colored_label(Color32::LIGHT_RED, *why);
        }
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_and_reads() {
        assert_eq!(mask("0"), "0");
        assert_eq!(mask("01"), "01:");
        assert_eq!(mask("013"), "01:3");
        assert_eq!(mask("013000"), "01:30:00");
        assert!(matches!(value("01:3", 1e9), TimeValue::Valid(t) if t == 5400.0));
        assert!(matches!(value("00:00:05", 1e9), TimeValue::Valid(t) if t == 5.0));
        assert!(matches!(value("00:61", 1e9), TimeValue::Invalid(_)));
        assert!(matches!(value("09", 3600.0), TimeValue::Invalid(_)));
        assert!(matches!(value("", 1.0), TimeValue::Empty));
        assert_eq!(digits_of(3723.0), "010203");
        assert_eq!(short(5400.0), "1h 30m");
    }
}

/// Accepts `123456`, `https://www.twitch.tv/videos/123456?t=1h` and similar.
pub fn parse_video_id(input: &str) -> Option<String> {
    let input = input.trim();
    if !input.is_empty() && input.chars().all(|c| c.is_ascii_digit()) {
        return Some(input.to_string());
    }
    let rest = &input[input.find("videos/")? + "videos/".len()..];
    let id: String = rest.chars().take_while(char::is_ascii_digit).collect();
    (!id.is_empty()).then_some(id)
}

/// Clip slug from `clips.twitch.tv/<slug>`, `twitch.tv/<login>/clip/<slug>` or a
/// bare slug. Bare input only counts when it has a `-`, which logins cannot have.
pub fn parse_clip_slug(input: &str) -> Option<String> {
    let input = input.trim();
    let valid = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    let rest = if let Some(i) = input.find("clips.twitch.tv/") {
        &input[i + "clips.twitch.tv/".len()..]
    } else if let Some(i) = input.find("/clip/") {
        &input[i + "/clip/".len()..]
    } else {
        return (valid(input) && input.contains('-') && !input.contains("://")).then(|| input.to_string());
    };
    let slug = rest.split(['?', '/', '#']).next().unwrap_or_default();
    valid(slug).then(|| slug.to_string())
}

/// Removes characters Windows does not allow in file names, keeps Unicode.
pub fn sanitize_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .filter(|c| !matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') && !c.is_control())
        .collect();
    let cleaned = cleaned.trim().trim_end_matches('.').trim();
    let cut: String = cleaned.chars().take(120).collect();
    if cut.is_empty() { "video".into() } else { cut }
}

/// Parses `90`, `1:30`, `01:02:03`, `1h2m3s`, `45m` into seconds.
pub fn parse_time(input: &str) -> Option<f64> {
    let s = input.trim();
    if s.is_empty() {
        return None;
    }
    if s.contains(':') {
        let mut total = 0.0;
        for part in s.split(':') {
            total = total * 60.0 + part.trim().parse::<f64>().ok()?;
        }
        return Some(total);
    }
    if let Ok(v) = s.parse::<f64>() {
        return Some(v);
    }
    let (mut total, mut num) = (0.0, String::new());
    for c in s.chars() {
        match c {
            '0'..='9' | '.' => num.push(c),
            'h' | 'm' | 's' => {
                let v: f64 = num.parse().ok()?;
                total += v * match c { 'h' => 3600.0, 'm' => 60.0, _ => 1.0 };
                num.clear();
            }
            _ => return None,
        }
    }
    num.is_empty().then_some(total)
}

pub fn format_hms(seconds: f64) -> String {
    let s = seconds.max(0.0) as u64;
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_ids() {
        assert_eq!(parse_video_id("2944551787").as_deref(), Some("2944551787"));
        assert_eq!(
            parse_video_id("https://www.twitch.tv/videos/2944551787?t=1h2m").as_deref(),
            Some("2944551787")
        );
        assert_eq!(parse_video_id("https://twitch.tv/zackrawrr"), None);
    }

    #[test]
    fn clip_slugs() {
        let s = "SleepyShakingKleeEagleEye-acAHcBoJm_B5sVBV";
        assert_eq!(parse_clip_slug(&format!("https://clips.twitch.tv/{s}?x=1")).as_deref(), Some(s));
        assert_eq!(parse_clip_slug(&format!("https://www.twitch.tv/zackrawrr/clip/{s}")).as_deref(), Some(s));
        assert_eq!(parse_clip_slug(s).as_deref(), Some(s));
        assert_eq!(parse_clip_slug("AwkwardHelplessSalamander"), None);
        assert_eq!(parse_clip_slug("https://www.twitch.tv/videos/123"), None);
    }

    #[test]
    fn times() {
        assert_eq!(parse_time("90"), Some(90.0));
        assert_eq!(parse_time("1:30"), Some(90.0));
        assert_eq!(parse_time("01:02:03"), Some(3723.0));
        assert_eq!(parse_time("1h2m3s"), Some(3723.0));
        assert_eq!(parse_time("x"), None);
    }

    #[test]
    fn filenames() {
        assert_eq!(sanitize_filename("a: b/c?"), "a bc");
        assert_eq!(sanitize_filename("..."), "video");
    }
}

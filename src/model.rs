use std::collections::VecDeque;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Track {
    pub url: String,
    pub title: String,
    pub thumbnail: Option<String>,
}

#[derive(Default)]
pub struct GuildState {
    pub queue: VecDeque<Track>,
    pub current: Option<Track>,
    pub looping: bool,
    pub paused: bool,
    pub generation: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Completion {
    Stale,
    Play(Track, bool),
    Disconnect,
}

impl GuildState {
    pub fn start(&mut self, track: Track) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.current = Some(track);
        self.paused = false;
        self.generation
    }

    pub fn stop(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.queue.clear();
        self.current = None;
        self.looping = false;
        self.paused = false;
    }

    pub fn complete(&mut self, generation: u64) -> Completion {
        if generation != self.generation || self.current.is_none() {
            return Completion::Stale;
        }
        // Invalidate this completion before starting anything else, including on EOF.
        self.generation = self.generation.wrapping_add(1);
        if self.looping {
            return Completion::Play(self.current.clone().unwrap(), true);
        }
        if let Some(track) = self.queue.pop_front() {
            return Completion::Play(track, false);
        }
        self.current = None;
        self.paused = false;
        Completion::Disconnect
    }
}

pub fn extract_track(info: &serde_json::Value) -> Result<Track, &'static str> {
    let info = if let Some(entries) = info.get("entries").and_then(|v| v.as_array()) {
        entries.first().ok_or("No playable audio format found.")?
    } else {
        info
    };
    let mut best = None;
    let mut best_abr = f64::NEG_INFINITY;
    for format in info
        .get("formats")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
    {
        if format.get("acodec").and_then(|v| v.as_str()) == Some("none")
            || format.get("vcodec").and_then(|v| v.as_str()) != Some("none")
        {
            continue;
        }
        let Some(url) = format
            .get("url")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let abr = format.get("abr").and_then(|v| v.as_f64()).unwrap_or(0.0);
        if best.is_none() || abr > best_abr {
            best = Some(url);
            best_abr = abr;
        }
    }
    let url = best.ok_or("No playable audio format found.")?.to_owned();
    let thumbnail = info
        .get("thumbnail")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            let mut best: Option<&str> = None;
            let mut area = 0.0;
            for thumb in info
                .get("thumbnails")
                .and_then(|v| v.as_array())
                .into_iter()
                .flatten()
            {
                let Some(url) = thumb
                    .get("url")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                else {
                    continue;
                };
                let n = thumb.get("width").and_then(|v| v.as_f64()).unwrap_or(0.0)
                    * thumb.get("height").and_then(|v| v.as_f64()).unwrap_or(0.0);
                if best.is_none() || n > area {
                    best = Some(url);
                    area = n;
                }
            }
            best.map(str::to_owned)
        });
    Ok(Track {
        url,
        title: info
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or("Unknown")
            .to_owned(),
        thumbnail,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn track(title: &str) -> Track {
        Track {
            url: title.into(),
            title: title.into(),
            thumbnail: None,
        }
    }

    #[test]
    fn loop_skip_and_stale_events() {
        let mut s = GuildState::default();
        let first = s.start(track("A"));
        s.queue.push_back(track("B"));
        s.looping = true;
        assert_eq!(s.complete(first), Completion::Play(track("A"), true));
        let looped = s.start(track("A"));
        s.looping = false;
        assert_eq!(s.complete(looped), Completion::Play(track("B"), false));
        let second = s.start(track("B"));
        assert_eq!(s.complete(looped), Completion::Stale);
        assert_eq!(s.complete(second), Completion::Disconnect);
        let restarted = s.start(track("C"));
        s.stop();
        s.start(track("D"));
        assert_eq!(s.complete(restarted), Completion::Stale);
    }

    #[test]
    fn first_equal_audio_and_thumbnail_win() {
        let info = serde_json::json!({"entries":[{"title":"A", "formats":[
            {"acodec":"opus", "vcodec":"none", "abr":128, "url":"first"},
            {"acodec":"opus", "vcodec":"none", "abr":128, "url":"second"}],
            "thumbnails":[{"url":"one", "width":4, "height":4}, {"url":"two", "width":8, "height":2}]}]});
        let result = extract_track(&info).unwrap();
        assert_eq!(result.url, "first");
        assert_eq!(result.thumbnail.as_deref(), Some("one"));
    }

    #[test]
    fn ignores_unusable_urls_before_ranking() {
        let info = serde_json::json!({"thumbnail":"", "formats":[
            {"acodec":"opus","vcodec":"none","abr":128,"url":"good"},
            {"acodec":"opus","vcodec":"none","abr":256},
            {"acodec":"opus","vcodec":"none","abr":512,"url":""},
            {"acodec":"opus","vcodec":"none","abr":128,"url":"equal"}],
            "thumbnails":[{"url":"good-thumb","width":4,"height":4},
                {"width":100,"height":100},{"url":"","width":200,"height":200},
                {"url":"equal","width":8,"height":2}]});
        let track = extract_track(&info).unwrap();
        assert_eq!(track.url, "good");
        assert_eq!(track.thumbnail.as_deref(), Some("good-thumb"));
    }
}

use serde::Serialize;

#[derive(Serialize)]
pub(super) struct Quality {
    id: u16,
    height: Option<u32>,
    bandwidth: Option<u32>,
}

const VARIANT: &str = "#EXT-X-STREAM-INF:";

pub(super) fn choices(body: &str) -> Vec<Quality> {
    if body
        .trim_start_matches('\u{feff}')
        .lines()
        .next()
        .map(str::trim)
        != Some("#EXTM3U")
    {
        return Vec::new();
    }
    body.lines()
        .map(str::trim)
        .filter_map(|line| line.strip_prefix(VARIANT))
        .take(64)
        .enumerate()
        .map(|(id, fields)| {
            let mut quoted = false;
            let mut height = None;
            let mut bandwidth = None;
            for field in fields.split(|ch| {
                if ch == '"' {
                    quoted = !quoted;
                }
                ch == ',' && !quoted
            }) {
                let Some((key, value)) = field.split_once('=') else {
                    continue;
                };
                match key.trim() {
                    "RESOLUTION" => {
                        height = value.split_once('x').and_then(|(_, h)| h.parse().ok())
                    }
                    "BANDWIDTH" => bandwidth = value.parse().ok(),
                    _ => {}
                }
            }
            Quality {
                id: id as u16,
                height,
                bandwidth,
            }
        })
        .collect()
}

/// Retain the master and its rendition groups, even for a fixed resolution.
pub(super) fn master(body: &str, id: u16) -> Option<String> {
    let mut output = String::new();
    let mut index = 0;
    let mut variant = None;
    let mut selected = false;
    for line in body.lines().map(str::trim) {
        if line.starts_with(VARIANT) {
            let keep = index == usize::from(id);
            index += 1;
            variant = Some(keep);
            if !keep {
                continue;
            }
        } else if !line.is_empty() && !line.starts_with('#') {
            if let Some(keep) = variant.take() {
                if !keep {
                    continue;
                }
                selected = true;
            }
        } else if line.starts_with("#EXT-X-I-FRAME-STREAM-INF:") {
            continue;
        }
        output.push_str(line);
        output.push('\n');
    }
    selected.then_some(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_quality_keeps_rendition_groups_and_only_the_selected_variant() {
        let body = concat!(
            "#EXTM3U\n",
            "#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"ES, Latino\",URI=\"audio.m3u8\"\n",
            "#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"s\",NAME=\"ES\",URI=\"subs.m3u8\"\n",
            "#EXT-X-STREAM-INF:CODECS=\"avc1,mp4a\",BANDWIDTH=800000,RESOLUTION=640x360,AUDIO=\"a\",SUBTITLES=\"s\"\nlow.m3u8\n",
            "#EXT-X-STREAM-INF:BANDWIDTH=4000000,RESOLUTION=1920x1080,AUDIO=\"a\",SUBTITLES=\"s\"\nhigh.m3u8\n",
        );
        let expected = serde_json::json!([
            {"id":0,"height":360,"bandwidth":800000},
            {"id":1,"height":1080,"bandwidth":4000000},
        ]);
        assert_eq!(serde_json::to_value(choices(body)).unwrap(), expected);
        let filtered = master(body, 1).unwrap();
        assert!(filtered.contains("audio.m3u8") && filtered.contains("subs.m3u8"));
        assert!(filtered.contains("AUDIO=\"a\",SUBTITLES=\"s\""));
        assert!(filtered.contains("high.m3u8") && !filtered.contains("low.m3u8"));
        assert!(master(body, 2).is_none());
        assert!(choices("#EXTM3U\n#EXTINF:10,\nsegment.ts\n").is_empty());
    }
}

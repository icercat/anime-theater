//! Subtitle files next to a video: found by name, converted to WebVTT, whatever their encoding.

use std::path::Path;

use crate::torrents::{Kind, kind_of};

/// Folders that release groups and viewers commonly use for subtitles.
const FOLDERS: &[&str] = &[
    "sub",
    "subs",
    "subtitle",
    "subtitles",
    "字幕",
    "cht",
    "chs",
    "tc",
    "sc",
    "big5",
    "gb",
    "繁體",
    "繁体",
    "简体",
    "簡體",
];

fn stem(path: &str) -> String {
    Path::new(path)
        .file_stem()
        .map(|s| s.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

/// `Show 1.cht.ass` belongs to `Show 1.mkv`, but `Show 10.ass` does not.
pub fn belongs_to(subtitle: &str, video: &str) -> bool {
    let (s, v) = (stem(subtitle), stem(video));
    kind_of(subtitle) == Kind::Subtitle
        && !v.is_empty()
        && s.strip_prefix(&v)
            .is_some_and(|rest| rest.chars().next().is_none_or(|c| !c.is_alphanumeric()))
}

/// Subtitles the viewer put beside the video by hand, as paths relative to the video's folder.
pub fn beside(video: &Path) -> Vec<String> {
    let (Some(dir), Some(name)) = (video.parent(), video.file_name()) else {
        return Vec::new();
    };
    let name = name.to_string_lossy();
    let mut found = Vec::new();
    let mut scan = |dir: &Path, prefix: &str| {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut folders = Vec::new();
        for e in entries.flatten() {
            let file = e.file_name().to_string_lossy().into_owned();
            // `file_type` does not follow links, so nothing outside this folder is ever offered.
            match e.file_type() {
                Ok(t) if t.is_dir() => folders.push(file),
                Ok(t) if t.is_file() && belongs_to(&file, &name) => {
                    found.push(format!("{prefix}{file}"))
                }
                _ => {}
            }
        }
        folders
    };
    for folder in scan(dir, "") {
        if FOLDERS.contains(&folder.to_lowercase().as_str()) {
            scan(&dir.join(&folder), &format!("{folder}/"));
        }
    }
    found.sort();
    found
}

/// ffmpeg demuxer for a subtitle file.
pub fn format_of(path: &str) -> &'static str {
    match path
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "srt" => "srt",
        "vtt" => "webvtt",
        _ => "ass",
    }
}

/// Encoding to name to ffmpeg, or `None` for Unicode files, which it recognizes by itself.
pub fn legacy_encoding(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0xFF, 0xFE])
        || bytes.starts_with(&[0xFE, 0xFF])
        || std::str::from_utf8(bytes).is_ok()
    {
        return None;
    }
    // Very common Traditional Chinese characters start with 0xAA..=0xAF in Big5 (的, 是, 為),
    // a range that GB2312 leaves empty.
    let (mut pairs, mut big5) = (0u32, 0u32);
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] < 0x80 {
            i += 1;
        } else {
            pairs += 1;
            big5 += u32::from((0xAA..=0xAF).contains(&bytes[i]));
            i += 2;
        }
    }
    Some(if big5 * 25 > pairs { "BIG5" } else { "GB18030" })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_by_name() {
        assert!(belongs_to("Show 01.ass", "Show 01.mkv"));
        assert!(belongs_to("subs/show 01.CHT.srt", "x/Show 01.mkv"));
        assert!(belongs_to(
            "[A] X [01][1080p]_tc.ass",
            "[A] X [01][1080p].mkv"
        ));
        assert!(!belongs_to("Show 10.ass", "Show 1.mkv"));
        assert!(!belongs_to("Show 01.txt", "Show 01.mkv"));
        assert!(!belongs_to("Show 02.ass", "Show 01.mkv"));
    }

    #[test]
    fn finds_files_beside_the_video() {
        let dir = std::env::temp_dir().join(format!("theater-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("Subs")).unwrap();
        std::fs::create_dir_all(dir.join("other")).unwrap();
        for f in [
            "Ep 1.mkv",
            "Ep 1.ass",
            "Ep 10.ass",
            "Subs/Ep 1.cht.srt",
            "other/Ep 1.srt",
        ] {
            std::fs::write(dir.join(f), "x").unwrap();
        }
        assert_eq!(
            beside(&dir.join("Ep 1.mkv")),
            ["Ep 1.ass", "Subs/Ep 1.cht.srt"]
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn encodings() {
        assert_eq!(legacy_encoding("我是誰".as_bytes()), None);
        assert_eq!(legacy_encoding(&[0xFF, 0xFE, 0x11, 0x62]), None);
        // 這是我的字幕 in Big5
        let big5 = [
            0xB3, 0x6F, 0xAC, 0x4F, 0xA7, 0xDA, 0xAA, 0xBA, 0xA6, 0x72, 0xB9, 0xF5,
        ];
        assert_eq!(legacy_encoding(&big5), Some("BIG5"));
        // 这是我的字幕 in GBK
        let gbk = [
            0xD5, 0xE2, 0xCA, 0xC7, 0xCE, 0xD2, 0xB5, 0xC4, 0xD7, 0xD6, 0xC4, 0xBB,
        ];
        assert_eq!(legacy_encoding(&gbk), Some("GB18030"));
    }
}

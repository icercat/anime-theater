//! Finds whole seasons in search results: ready-made packs, and sets of single episodes from the
//! same release group that together make up a season.

use std::{collections::BTreeMap, sync::LazyLock};

use regex::{Captures, Regex};
use serde::Serialize;

use crate::search::Hit;

macro_rules! re {
    ($name:ident, $pattern:literal) => {
        static $name: LazyLock<Regex> =
            LazyLock::new(|| Regex::new($pattern).expect("valid pattern"));
    };
}
re!(
    PACK_WORDS,
    r"(?i)合集|全集|季度全|全\s*\d+\s*[話话集回]|\bbatch\b|\bcomplete\b|\bBD-?BOX\b|\bseasons?\s*\d+(-\d+|\s*[+~&]\s*\d+)?\s*(\[|\(|$)"
);
re!(
    RANGE,
    r"(?:^|[^\d.])(\d{1,3})\s*[-~～–]\s*(\d{1,3})(?:[^\d.pP]|$)"
);
re!(SEASON_ONLY, r"(?i)\bS\d{1,2}(\s*[-+~]\s*S?\d{1,2})?\b");
re!(EPISODE_1, r"(?i)\bS\d{1,2}\s?E(\d{1,3})\b");
re!(EPISODE_2, r"第\s*(\d{1,3})\s*[話话集回]");
re!(
    EPISODE_3,
    r"(?i)[\[【](\d{1,3})(?:v\d)?(?:\s*(?:END|FIN|完))?[\]】]"
);
re!(
    EPISODE_4,
    r"(?i)\s-\s(\d{1,3})(?:v\d)?(?:\s*(?:END|FIN))?(?:[\s\[(【.]|$)"
);
re!(EPISODE_5, r"(?i)\bEP?\.?\s?(\d{1,3})\b");
re!(NOISE, r"(?i)[\[(][0-9A-F]{8}[\])]|\bv\d\b|\b(?:END|FIN)\b");

const MIN_EPISODES: usize = 3;
/// More missing episodes in a row than this means a different season.
const MAX_GAP: u32 = 4;

fn episode(title: &str) -> Option<(u32, std::ops::Range<usize>)> {
    [&EPISODE_1, &EPISODE_2, &EPISODE_3, &EPISODE_4, &EPISODE_5]
        .iter()
        .find_map(|re| {
            let m = re.captures(title)?.get(1)?;
            Some((m.as_str().parse().ok()?, m.range()))
        })
}

fn has_range(title: &str) -> bool {
    RANGE.captures_iter(title).any(|c: Captures| {
        let n = |i: usize| c[i].parse::<u32>().unwrap_or(0);
        // "01-12" is a range; "S2 - 05" and dates such as "12-22" after a year are not.
        n(1) < n(2) && n(2) - n(1) >= 2 && c[1].len() == c[2].len()
    })
}

pub fn is_pack(title: &str) -> bool {
    if EPISODE_1.is_match(title) || EPISODE_2.is_match(title) {
        return PACK_WORDS.is_match(title) && has_range(title);
    }
    PACK_WORDS.is_match(title)
        || has_range(title)
        || (SEASON_ONLY.is_match(title) && episode(title).is_none())
}

#[derive(Serialize)]
pub struct Episode {
    number: u32,
    link: String,
    title: String,
    source: String,
}

#[derive(Serialize)]
pub struct Season {
    title: String,
    count: usize,
    first: u32,
    last: u32,
    missing: Vec<u32>,
    /// Total of the known sizes.
    size: u64,
    /// Of the episode with the fewest seeders, when known.
    seeders: Option<u32>,
    date: Option<i64>,
    sources: Vec<String>,
    episodes: Vec<Episode>,
}

#[derive(Serialize)]
pub struct Seasons {
    pub packs: Vec<Hit>,
    pub sets: Vec<Season>,
}

pub fn find(hits: Vec<Hit>) -> Seasons {
    let mut packs = Vec::new();
    let mut groups: BTreeMap<String, BTreeMap<u32, Hit>> = BTreeMap::new();
    for h in hits {
        if is_pack(&h.title) {
            packs.push(h);
            continue;
        }
        let Some((number, at)) = episode(&h.title) else {
            continue;
        };
        let rest = format!("{}{}", &h.title[..at.start], &h.title[at.end..]);
        let key: String = NOISE
            .replace_all(&rest, "")
            .chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect();
        let set = groups.entry(key).or_default();
        // Keep the better seeded one when an episode was posted twice.
        if set.get(&number).is_none_or(|old| old.seeders < h.seeders) {
            set.insert(number, h);
        }
    }
    let mut sets: Vec<Season> = groups
        .into_values()
        .flat_map(runs)
        .filter(|s| s.len() >= MIN_EPISODES)
        .filter_map(season)
        .collect();
    sets.sort_by_key(|s| std::cmp::Reverse((s.count, s.date)));
    packs.sort_by_key(|h| std::cmp::Reverse((h.seeders.unwrap_or(0) > 0, h.date)));
    Seasons { packs, sets }
}

/// Numbering that continues across seasons leaves a large gap where older episodes are not listed.
fn runs(set: BTreeMap<u32, Hit>) -> Vec<BTreeMap<u32, Hit>> {
    let mut out: Vec<BTreeMap<u32, Hit>> = Vec::new();
    let mut previous = None;
    for (n, h) in set {
        if previous.is_none_or(|p| n - p > MAX_GAP) {
            out.push(BTreeMap::new());
        }
        previous = Some(n);
        if let Some(run) = out.last_mut() {
            run.insert(n, h);
        }
    }
    out
}

fn season(set: BTreeMap<u32, Hit>) -> Option<Season> {
    let (first, last) = (*set.keys().next()?, *set.keys().next_back()?);
    let sample = &set[&last].title;
    let (_, at) = episode(sample)?;
    let mut sources: Vec<String> = Vec::new();
    for s in set.values().flat_map(|h| &h.sources) {
        if !sources.contains(s) {
            sources.push(s.clone());
        }
    }
    Some(Season {
        title: format!(
            "{}{first:02}-{last:02}{}",
            &sample[..at.start],
            &sample[at.end..]
        ),
        count: set.len(),
        first,
        last,
        missing: (first..=last).filter(|n| !set.contains_key(n)).collect(),
        size: set.values().filter_map(|h| h.size).sum(),
        seeders: set.values().filter_map(|h| h.seeders).min(),
        date: set.values().filter_map(|h| h.date).max(),
        sources,
        episodes: set
            .into_iter()
            .map(|(number, h)| Episode {
                number,
                source: h.sources.into_iter().next().unwrap_or_default(),
                link: h.link,
                title: h.title,
            })
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packs() {
        for t in [
            "【喵萌奶茶屋】★01月新番★[葬送的芙莉蓮 / Sousou no Frieren][29-38][BDRip][1080p][繁日雙語]",
            "[7³ACG] 葬送的芙莉莲/Sousou no Frieren S01 | 01-28+SPx11 [简繁字幕] BDrip 1080p",
            "[SubsPlease] Sousou no Frieren (01-28) (1080p) [Batch]",
            "[AI-Raws] 葬送のフリーレン S1-S2 BDRip 1080p MKV",
            "Sousou no Frieren S01 [1080p VVC xHE-AAC]",
            "[桜都字幕组] 某作品 [01-12 Fin][1080p]",
            "某作品 全12話 1080p",
            "[X] Show Season 1-3 (BD 1080p)",
            "[Spartanoah] Classroom of the Elite Season 4 (BD 1080p HEVC Opus 2.0) [Dual Audio]",
        ] {
            assert!(is_pack(t), "{t}");
        }
        for t in [
            "[SubsPlease] Sousou no Frieren - 28 (1080p) [ABCD1234].mkv",
            "[LoliHouse] Sousou no Frieren S2 - 05 [WebRip 1080p HEVC-10bit AAC]",
            "A Will Eternal - Season 4 Episode 25 [190] (4K)",
            "[黒ネズミたち] KERORO 軍曹☆ / Keroro Gunsou☆ - 12 (ABEMA 1920x1080 AVC AAC MKV)",
            "【喵萌奶茶屋】[葬送的芙莉蓮][38][1080p][繁日雙語]",
            "Show S01E12 1080p",
            "[Chihiro] Slime Taoshite 300-nen Season 2 - 07 [1080p HEVC AAC][1794B719].mkv",
        ] {
            assert!(!is_pack(t), "{t}");
        }
    }

    #[test]
    fn groups_single_episodes() {
        let hit = |t: String, seeders| Hit {
            title: t,
            link: "magnet:x".into(),
            size: Some(10),
            seeders: Some(seeders),
            ..Default::default()
        };
        let mut hits: Vec<Hit> = [1, 2, 3, 5]
            .iter()
            .map(|n| {
                hit(
                    format!("[A] Show - {n:02} (1080p) [0A1B2C{n:02}].mkv"),
                    5 + n,
                )
            })
            .collect();
        hits.push(hit("[A] Show - 02v2 (1080p) [FFFFFFFF].mkv".into(), 99));
        hits.push(hit("[A] Show - 01 (720p) [00000000].mkv".into(), 1));
        hits.push(hit("[B] Other 01".into(), 1));
        let s = find(hits);
        assert_eq!((s.packs.len(), s.sets.len()), (0, 1));
        let x = &s.sets[0];
        assert_eq!(
            (x.count, x.first, x.last, &x.missing[..], x.size),
            (4, 1, 5, &[4][..], 40)
        );
        assert_eq!(x.seeders, Some(6));
        assert!(
            x.title.starts_with("[A] Show - 01-05 (1080p)"),
            "{}",
            x.title
        );
        assert!(x.episodes[1].title.contains("02v2"));
        let long: Vec<Hit> = [5, 6, 7, 38, 39, 40, 41]
            .iter()
            .map(|n| hit(format!("[A] Long - {n} [1080p]"), 1))
            .collect();
        let sets = find(long).sets;
        assert_eq!(
            sets.iter().map(|s| (s.first, s.last)).collect::<Vec<_>>(),
            [(38, 41), (5, 7)]
        );
    }
}

//! Public index metadata only. Do not follow provider-supplied file URLs.
use super::{Hit, attr, fill, get, magnet_hash, normalize_hash, parse_date, tag, unescape};
use anyhow::{Result, ensure};
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

fn number(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_str()?.trim().parse().ok())
}

fn count(v: &Value) -> Option<u32> {
    number(v)?.try_into().ok()
}

fn timestamp(v: &Value) -> Option<i64> {
    i64::try_from(number(v)?).ok().filter(|n| *n > 0)
}

fn page(raw: &str) -> Option<String> {
    let url = url::Url::parse(raw).ok()?;
    (url.scheme() == "https"
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none())
    .then(|| url.to_string())
}

fn hit(title: &str, hash: &str) -> Option<Hit> {
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    let hash = normalize_hash(hash)?;
    if title.is_empty() || hash.bytes().all(|b| b == b'0') {
        return None;
    }
    let link = format!("magnet:?xt=urn:btih:{hash}&dn={}", fill("{query}", &title));
    Some(Hit {
        title,
        link,
        info_hash: Some(hash),
        ..Default::default()
    })
}

fn rows<'a>(v: &'a Value, name: &str) -> Result<&'a [Value]> {
    v.as_array()
        .map(|a| a.as_slice())
        .ok_or_else(|| anyhow::anyhow!("{name} 回應格式不符"))
}

pub(super) fn knaben(body: &str, only_1337x: bool) -> Result<Vec<Hit>> {
    let obj: Value = serde_json::from_str(body)?;
    Ok(rows(&obj["hits"], "Knaben")?
        .iter()
        .filter_map(|row| {
            if only_1337x && row["trackerId"].as_str() != Some("1337x") {
                return None;
            }
            let mut h = hit(row["title"].as_str()?, row["hash"].as_str()?)?;
            h.size = number(&row["bytes"]);
            h.seeders = count(&row["seeders"]);
            h.leechers = count(&row["peers"]);
            h.date = row["date"].as_str().and_then(|d| parse_date(d, 0));
            h.page = row["details"].as_str().and_then(page);
            Some(h)
        })
        .collect())
}

pub(super) fn pirate_bay(body: &str) -> Result<Vec<Hit>> {
    let obj: Value = serde_json::from_str(body)?;
    Ok(rows(&obj, "The Pirate Bay")?
        .iter()
        .filter_map(|row| {
            let id = number(&row["id"])?;
            if id == 0 || matches!(number(&row["category"]), Some(500..=599)) {
                return None;
            }
            let mut h = hit(row["name"].as_str()?, row["info_hash"].as_str()?)?;
            h.size = number(&row["size"]);
            h.seeders = count(&row["seeders"]);
            h.leechers = count(&row["leechers"]);
            h.date = timestamp(&row["added"]);
            h.page = Some(format!("https://thepiratebay.org/description.php?id={id}"));
            Some(h)
        })
        .collect())
}

pub(super) fn lime(xml: &str) -> Result<Vec<Hit>> {
    ensure!(
        xml.contains("<rss") && xml.contains("<channel"),
        "LimeTorrents 未回傳 RSS"
    );
    let values = |desc: &str, key: &str| -> Option<u32> {
        desc.split_once(key)?
            .1
            .trim_start_matches([' ', ':'])
            .split(|c: char| !c.is_ascii_digit())
            .next()?
            .parse()
            .ok()
    };
    Ok(xml
        .split("<item")
        .skip(1)
        .filter_map(|part| {
            let item = part.split_once("</item>")?.0;
            let file = attr(item, "enclosure", "url").or_else(|| tag(item, "link"))?;
            let hash = magnet_hash(&file).or_else(|| {
                let path = file.split(['?', '#']).next()?;
                normalize_hash(path.rsplit('/').next()?.strip_suffix(".torrent")?)
            })?;
            let mut h = hit(&tag(item, "title")?, &hash)?;
            let desc = tag(item, "description").unwrap_or_default();
            h.seeders = values(&desc, "Seeds");
            h.leechers = values(&desc, "Leechers");
            h.size = tag(item, "size")
                .or_else(|| attr(item, "enclosure", "length"))
                .and_then(|v| v.parse().ok());
            h.page = tag(item, "link").as_deref().and_then(page);
            h.date = tag(item, "pubDate").and_then(|v| parse_date(&v, 0));
            Some(h)
        })
        .collect())
}

pub(super) fn yts(body: &str) -> Result<Vec<Hit>> {
    let obj: Value = serde_json::from_str(body)?;
    ensure!(obj["status"] == "ok", "YTS 未回傳有效資料");
    if number(&obj["data"]["movie_count"]) == Some(0) {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for movie in rows(&obj["data"]["movies"], "YTS")? {
        let Some(title) = movie["title_long"]
            .as_str()
            .or_else(|| movie["title"].as_str())
        else {
            continue;
        };
        let Some(versions) = movie["torrents"].as_array() else {
            continue;
        };
        for t in versions {
            let attrs = ["quality", "type", "video_codec"]
                .into_iter()
                .filter_map(|k| t[k].as_str())
                .filter(|v| !v.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            let label = if attrs.is_empty() {
                title.to_owned()
            } else {
                format!("{title} [{attrs}]")
            };
            let Some(mut h) = hit(&label, t["hash"].as_str().unwrap_or("")) else {
                continue;
            };
            h.size = number(&t["size_bytes"]).or_else(|| super::parse_size(t["size"].as_str()?));
            h.seeders = count(&t["seeds"]);
            h.leechers = count(&t["peers"]);
            h.date = timestamp(&t["date_uploaded_unix"])
                .or_else(|| timestamp(&movie["date_uploaded_unix"]));
            h.page = movie["url"].as_str().and_then(page);
            out.push(h);
        }
    }
    Ok(out)
}

// EZTV's JSON API accepts IMDb numbers but ignores free-text title parameters.
static SERIES: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^(.*?)(?:[\s._-]+s(\d{1,2})(?:e(\d{1,3}))?)?$").unwrap());

fn imdb(s: &str) -> Option<u64> {
    let digits = s.strip_prefix("tt").or_else(|| s.strip_prefix("TT"))?;
    if !(5..=12).contains(&digits.len()) || !digits.bytes().all(|v| v.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok().filter(|n| *n > 0)
}

pub(super) async fn eztv(http: &reqwest::Client, template: &str, query: &str) -> Result<Vec<Hit>> {
    let parts = SERIES
        .captures(query)
        .ok_or_else(|| anyhow::anyhow!("請輸入劇名或 IMDb 編號"))?;
    let title = parts[1].trim();
    let season = parts.get(2).and_then(|v| v.as_str().parse::<u64>().ok());
    let episode = parts.get(3).and_then(|v| v.as_str().parse::<u64>().ok());
    let id = if let Some(id) = imdb(title) {
        id
    } else {
        let path = fill("https://api.tvmaze.com/search/shows?q={query}", title);
        let shows: Value = serde_json::from_str(&get(http, &path).await?)?;
        let Some(id) = rows(&shows, "TVmaze")?
            .iter()
            .find_map(|row| imdb(row["show"]["externals"]["imdb"].as_str()?))
        else {
            return Ok(Vec::new());
        };
        id
    };
    parse_eztv(
        &get(http, &fill(template, &id.to_string())).await?,
        Some((id, season, episode)),
    )
}

pub(super) fn parse_eztv(
    body: &str,
    filter: Option<(u64, Option<u64>, Option<u64>)>,
) -> Result<Vec<Hit>> {
    let obj: Value = serde_json::from_str(body)?;
    if number(&obj["torrents_count"]) == Some(0) {
        return Ok(Vec::new());
    }
    Ok(rows(&obj["torrents"], "EZTV")?
        .iter()
        .filter_map(|row| {
            if let Some((id, season, episode)) = filter {
                let found = number(&row["imdb_id"]).or_else(|| imdb(row["imdb_id"].as_str()?));
                if found != Some(id)
                    || season.is_some_and(|v| number(&row["season"]) != Some(v))
                    || episode.is_some_and(|v| number(&row["episode"]) != Some(v))
                {
                    return None;
                }
            }
            let mut h = hit(&unescape(row["title"].as_str()?), row["hash"].as_str()?)?;
            h.size = number(&row["size_bytes"]);
            h.seeders = count(&row["seeds"]);
            h.leechers = count(&row["peers"]);
            h.date = timestamp(&row["date_released_unix"]);
            Some(h)
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::{BUILTIN, merge};
    use serde_json::json;

    const A: &str = "1111111111111111111111111111111111111111";
    const B: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    #[test]
    fn all_requested_indexes_are_selectable_once() {
        for id in [
            "1337x",
            "thepiratebay",
            "limetorrents",
            "knaben",
            "yts",
            "eztv",
            "dmhy",
            "nyaa",
            "acgrip",
            "bangumi",
            "tokyotosho",
            "mikan",
        ] {
            assert_eq!(BUILTIN.iter().filter(|src| src.id == id).count(), 1);
        }
        assert_eq!(BUILTIN.len(), 12);
        assert!(
            fill("https://example.org/{query}/", "A &B?字/").ends_with("A%20%26B%3F%E5%AD%97%2F/")
        );
    }

    #[test]
    fn aggregate_supports_one_tracker_or_all() {
        let doc=json!({"hits":[
            {"title":"One & Two","hash":B,"trackerId":"1337x","bytes":12345,"seeders":8,"peers":2,"date":"2026-12-01T03:54:45Z","details":"https://1337x.to/torrent/1/demo/"},
            {"title":"Test","hash":A,"trackerId":"other","details":"javascript:ignored"},
            {"title":"Missing","hash":"invalid","trackerId":"1337x"}
        ]}).to_string();
        let hits = knaben(&doc, true).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(
            (hits[0].seeders, hits[0].size, hits[0].date),
            (Some(8), Some(12345), Some(1796097285))
        );
        assert!(hits[0].link.ends_with("dn=One%20%26%20Two"));
        let all = knaben(&doc, false).unwrap();
        assert_eq!(all.len(), 2);
        assert!(all[1].page.is_none());
        assert_eq!(merge([hits, all].concat()).len(), 2);
    }

    #[test]
    fn pirate_bay_filters_empty_marker_and_invalid_hashes() {
        let rows = json!([{"id":"0","name":"No results","info_hash":"0".repeat(40)},
            {"id":"42","name":"Example","info_hash":B.to_uppercase(),"added":"1700000000","seeders":"32","size":"4294967296"},
            {"id":"43","name":"No hash","info_hash":"bad"}]);
        let hits = pirate_bay(&rows.to_string()).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].size, Some(4294967296));
        assert_eq!(hits[0].info_hash.as_deref(), Some(B));
        assert_eq!(hits[0].seeders, Some(32));
        assert!(hits[0].page.as_ref().unwrap().ends_with("id=42"));
    }

    #[test]
    fn lime_uses_hash_not_html_page_and_reads_both_counter_formats() {
        let doc = format!(
            r#"<rss><channel><item><title>A &amp; B</title><size>123456</size>
        <link>https://example.org/film.html</link><description>Seeds: 0 , Leechers 9</description>
        <enclosure url="https://itorrents.net/torrent/{A}.torrent?title=ignored"/></item>
        <item><title>C</title><description><![CDATA[Seeds: 23<br />Leechers: 2]]></description>
        <enclosure url="https://itorrents.org/torrent/{B}.torrent"/></item>
        <item><title>D</title><link>https://example.org/not-a-file.html</link></item></channel></rss>"#
        );
        let h = lime(&doc).unwrap();
        assert_eq!(h.len(), 2);
        assert_eq!(
            (h[0].title.as_str(), h[0].seeders, h[0].leechers),
            ("A & B", Some(0), Some(9))
        );
        assert_eq!((h[1].seeders, h[1].leechers), (Some(23), Some(2)));
        assert_eq!(magnet_hash(&h[0].link).as_deref(), Some(A));
        assert!(lime("<html>challenge</html>").is_err());
    }

    #[test]
    fn yts_keeps_the_encodes_separate() {
        let data = json!({"status":"ok","data":{"movies":[{"title_long":"Example (2026)","url":"https://example.org/film",
            "torrents":[{"hash":A,"quality":"720p","type":"web","seeds":10},{"hash":B,"quality":"1080p","video_codec":"x265","size_bytes":7654321}]}]}});
        let h = yts(&data.to_string()).unwrap();
        assert_eq!(h.len(), 2);
        assert_eq!(h[1].title, "Example (2026) [1080p x265]");
        assert_eq!(h[1].size, Some(7654321));
        assert!(
            yts(r#"{"status":"ok","data":{"movie_count":0}}"#)
                .unwrap()
                .is_empty()
        );
        assert!(yts(r#"{"status":"error"}"#).is_err());
    }

    #[test]
    fn eztv_validates_imdb_and_filters_episodes() {
        let doc=json!({"torrents":[{"title":"Show S02E03","imdb_id":"0012345","season":"2","episode":"3","hash":A,"seeds":5,"size_bytes":"3456"},
            {"title":"Other","imdb_id":12346,"season":"2","episode":3,"hash":B}]}).to_string();
        assert_eq!(imdb("tt0012345"), Some(12345));
        assert_eq!(imdb("tt1&extra"), None);
        let parts = SERIES.captures("Show S02E03").unwrap();
        assert_eq!((&parts[1], &parts[2], &parts[3]), ("Show", "02", "03"));
        assert_eq!(parse_eztv(&doc, None).unwrap().len(), 2);
        assert_eq!(
            parse_eztv(&doc, Some((12345, Some(2), Some(3))))
                .unwrap()
                .len(),
            1
        );
        assert!(
            parse_eztv(&doc, Some((12345, Some(2), Some(1))))
                .unwrap()
                .is_empty()
        );
        assert!(
            parse_eztv(r#"{"torrents_count":0}"#, None)
                .unwrap()
                .is_empty()
        );
    }

    // Each request is metadata-only. This opt-in test never creates a torrent session.
    #[tokio::test]
    #[ignore = "contacts public index APIs"]
    async fn live_indexes() {
        let client = reqwest::Client::builder()
            .user_agent("icercat/anime-theater (+https://github.com/icercat/anime-theater)")
            .build()
            .unwrap();
        let mut failed = Vec::new();
        for (id, q) in [
            ("1337x", "Blender"),
            ("thepiratebay", "Big Buck Bunny"),
            ("limetorrents", "Big Buck Bunny"),
            ("knaben", "Big Buck Bunny"),
            ("yts", "Sintel"),
            ("eztv", ""),
            ("eztv", "tt6048596"),
            ("dmhy", "Sintel"),
            ("nyaa", "Sintel"),
            ("acgrip", "Sintel"),
        ] {
            let b = BUILTIN.iter().find(|b| b.id == id).unwrap();
            let result = crate::search::search(&client, q, vec![b], vec![]).await;
            eprintln!(
                "{} {:?} hits={} errors={:?}",
                id,
                q,
                result.results.len(),
                result.errors.iter().map(|e| &e.message).collect::<Vec<_>>()
            );
            if !result.errors.is_empty() {
                failed.push(id);
            }
            for hit in result.results {
                assert_eq!(hit.sources, [b.name]);
                assert!(!hit.title.is_empty());
            }
        }
        assert!(failed.is_empty(), "{failed:?}");
    }
}

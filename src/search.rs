//! Search across anime and general-purpose indexes. Pages are scanned as text instead of being parsed into a
//! DOM, so a search needs little more memory than the downloaded page itself.

use std::{collections::HashMap, time::Duration};

use futures_util::{StreamExt, stream};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde::Serialize;

use crate::store::CustomSource;

mod providers;

const MAX_PAGE: usize = 4 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(20);
const QUERY: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.');

#[derive(Serialize, Clone, Debug, Default, PartialEq)]
pub struct Hit {
    pub title: String,
    /// Magnet link or .torrent URL.
    pub link: String,
    pub info_hash: Option<String>,
    pub size: Option<u64>,
    pub seeders: Option<u32>,
    pub leechers: Option<u32>,
    pub date: Option<i64>,
    pub page: Option<String>,
    pub sources: Vec<String>,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Dmhy,
    Rss,
    Bangumi,
    Knaben,
    PirateBay,
    Lime,
    Yts,
    Eztv,
}

pub struct Builtin {
    pub id: &'static str,
    pub name: &'static str,
    kind: Kind,
    search: &'static str,
    latest: &'static str,
}

/// dmhy files complete seasons in a category of their own.
pub const DMHY_SEASONS: Builtin = Builtin {
    id: "dmhy",
    name: "動漫花園",
    kind: Kind::Dmhy,
    search: "https://share.dmhy.org/topics/list?keyword={query}&sort_id=31&order=date-desc",
    latest: "https://share.dmhy.org/topics/list/sort_id/31",
};

pub const BUILTIN: &[Builtin] = &[
    Builtin {
        id: "dmhy",
        name: "動漫花園",
        kind: Kind::Dmhy,
        search: "https://share.dmhy.org/topics/list?keyword={query}&sort_id=2&order=date-desc",
        latest: "https://share.dmhy.org/topics/list/sort_id/2",
    },
    Builtin {
        id: "nyaa",
        name: "Nyaa.si",
        kind: Kind::Rss,
        search: "https://nyaa.si/?page=rss&c=1_0&f=0&q={query}",
        latest: "https://nyaa.si/?page=rss&c=1_0&f=0",
    },
    Builtin {
        id: "mikan",
        name: "蜜柑計劃",
        kind: Kind::Rss,
        search: "https://mikanani.me/RSS/Search?searchstr={query}",
        latest: "https://mikanani.me/RSS/Classic",
    },
    Builtin {
        id: "acgrip",
        name: "ACG.RIP",
        kind: Kind::Rss,
        search: "https://acg.rip/1.xml?term={query}",
        latest: "https://acg.rip/1.xml",
    },
    Builtin {
        id: "bangumi",
        name: "萌番組",
        kind: Kind::Bangumi,
        search: "https://bangumi.moe/api/v2/torrent/search",
        latest: "https://bangumi.moe/rss/latest",
    },
    Builtin {
        id: "tokyotosho",
        name: "Tokyo Toshokan",
        kind: Kind::Rss,
        search: "https://www.tokyotosho.info/rss.php?filter=1&terms={query}",
        latest: "https://www.tokyotosho.info/rss.php?filter=1",
    },
    Builtin {
        id: "1337x",
        name: "1337x",
        kind: Kind::Knaben,
        search: "https://api.knaben.org/v2/search?t=1337x&s=50&q={query}",
        latest: "https://api.knaben.org/v2/browse?t=1337x&s=50",
    },
    Builtin {
        id: "thepiratebay",
        name: "The Pirate Bay",
        kind: Kind::PirateBay,
        search: "https://apibay.org/q.php?q={query}&cat=0",
        latest: "https://apibay.org/precompiled/data_top100_200.json",
    },
    Builtin {
        id: "limetorrents",
        name: "LimeTorrents",
        kind: Kind::Lime,
        search: "https://www.limetorrents.fun/searchrss/{query}/",
        latest: "https://www.limetorrents.fun/rss/",
    },
    Builtin {
        id: "knaben",
        name: "Knaben",
        kind: Kind::Knaben,
        search: "https://api.knaben.org/v2/search?s=80&q={query}",
        latest: "https://api.knaben.org/v2/browse?s=50&c=2000000,3000000,6000000",
    },
    Builtin {
        id: "yts",
        name: "YTS",
        kind: Kind::Yts,
        search: "https://movies-api.accel.li/api/v2/list_movies.json?limit=25&query_term={query}",
        latest: "https://movies-api.accel.li/api/v2/list_movies.json?limit=20&sort_by=date_added",
    },
    Builtin {
        id: "eztv",
        name: "EZTV",
        kind: Kind::Eztv,
        search: "https://eztvx.to/api/get-torrents?limit=100&imdb_id={query}",
        latest: "https://eztvx.to/api/get-torrents?limit=50&page=1",
    },
];

impl Builtin {
    pub fn description(&self) -> &'static str {
        match self.id {
            "1337x" => "綜合 · 透過 Knaben 的 1337x 索引",
            "thepiratebay" => "綜合 · 電影、影集與軟體",
            "limetorrents" => "綜合 · RSS",
            "knaben" => "聚合搜尋 · 跨站索引",
            "yts" => "電影 · 依畫質與檔案大小選擇版本",
            "eztv" => "歐美影集 · 以 TVmaze 比對劇名，也可輸入 IMDb 編號",
            "dmhy" => "中文字幕組動漫",
            "nyaa" => "動漫與亞洲內容",
            _ => "動漫",
        }
    }
}

#[derive(Serialize)]
pub struct SourceError {
    pub source: String,
    pub message: String,
}

#[derive(Serialize)]
pub struct SearchResult {
    pub results: Vec<Hit>,
    pub errors: Vec<SourceError>,
}

/// Query the chosen sources, a few at a time. One failing source never hides the others.
pub async fn search(
    http: &reqwest::Client,
    query: &str,
    builtin: Vec<&'static Builtin>,
    custom: Vec<CustomSource>,
) -> SearchResult {
    enum Src {
        Builtin(&'static Builtin),
        Custom(CustomSource),
    }
    let mut all: Vec<Src> = Vec::with_capacity(builtin.len() + custom.len());
    for b in builtin {
        all.push(Src::Builtin(b));
    }
    for c in custom {
        all.push(Src::Custom(c));
    }
    let mut results = Vec::new();
    let mut errors = Vec::new();
    let mut jobs = stream::iter(all.into_iter().map(|src| async move {
        let name = match &src {
            Src::Builtin(b) => b.name.to_owned(),
            Src::Custom(c) => c.name.clone(),
        };
        let r = tokio::time::timeout(TIMEOUT, async {
            match &src {
                Src::Builtin(b) => fetch_builtin(http, b, query).await,
                Src::Custom(c) => {
                    let page = get(http, &fill(&c.url, query)).await?;
                    Ok(parse_rss(&page))
                }
            }
        })
        .await
        .unwrap_or_else(|_| Err(anyhow::anyhow!("逾時")));
        (name, r)
    }))
    .buffer_unordered(4);
    while let Some((name, r)) = jobs.next().await {
        match r {
            Ok(hits) => results.extend(hits.into_iter().map(|mut h| {
                h.sources.push(name.clone());
                h
            })),
            Err(e) => errors.push(SourceError {
                source: name,
                message: format!("{e:#}"),
            }),
        }
    }
    SearchResult {
        results: merge(results),
        errors,
    }
}

fn fill(template: &str, query: &str) -> String {
    template.replace("{query}", &utf8_percent_encode(query, QUERY).to_string())
}

async fn fetch_builtin(
    http: &reqwest::Client,
    b: &Builtin,
    query: &str,
) -> anyhow::Result<Vec<Hit>> {
    if b.kind == Kind::Bangumi && !query.is_empty() {
        let req = http
            .post(b.search)
            .json(&serde_json::json!({ "query": query, "p": 1 }));
        return parse_bangumi(&read(req.send().await?).await?);
    }
    if b.kind == Kind::Eztv && !query.is_empty() {
        return providers::eztv(http, b.search, query).await;
    }
    if b.kind == Kind::Lime && matches!(query, "." | "..") {
        return Ok(Vec::new());
    }
    let url = if query.is_empty() {
        b.latest.to_owned()
    } else {
        fill(b.search, query)
    };
    let page = get(http, &url).await?;
    match b.kind {
        Kind::Dmhy => Ok(parse_dmhy(&page)),
        Kind::Rss | Kind::Bangumi => Ok(parse_rss(&page)),
        Kind::Knaben => providers::knaben(&page, b.id == "1337x"),
        Kind::PirateBay => providers::pirate_bay(&page),
        Kind::Lime => providers::lime(&page),
        Kind::Yts => providers::yts(&page),
        Kind::Eztv => providers::parse_eztv(&page, None),
    }
}

async fn get(http: &reqwest::Client, url: &str) -> anyhow::Result<String> {
    read(http.get(url).send().await?).await
}

async fn read(res: reqwest::Response) -> anyhow::Result<String> {
    let status = res.status();
    if !status.is_success() {
        anyhow::bail!("HTTP {}", status.as_u16());
    }
    Ok(String::from_utf8_lossy(&read_limited(res, MAX_PAGE).await?).into_owned())
}

pub async fn read_limited(mut res: reqwest::Response, limit: usize) -> anyhow::Result<Vec<u8>> {
    let mut buf =
        Vec::with_capacity(res.content_length().unwrap_or(65536).min(limit as u64) as usize);
    while let Some(chunk) = res.chunk().await? {
        if buf.len() + chunk.len() > limit {
            anyhow::bail!("回應過大");
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

/// The same release is often posted on several sites: keep one entry per info hash. Sites that do
/// not publish the hash are matched by exact title instead.
fn merge(hits: Vec<Hit>) -> Vec<Hit> {
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut titles: HashMap<String, usize> = HashMap::new();
    let mut out: Vec<Hit> = Vec::with_capacity(hits.len());
    for h in hits {
        let title: String = h
            .title
            .chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect();
        let known = h
            .info_hash
            .as_ref()
            .and_then(|k| index.get(k).copied())
            .or_else(|| {
                let i = *titles.get(&title)?;
                // Two different hashes are two different torrents, whatever the title says.
                (h.info_hash.is_none() || out[i].info_hash.is_none()).then_some(i)
            });
        if let Some(i) = known {
            let o = &mut out[i];
            o.seeders = o.seeders.max(h.seeders);
            o.leechers = o.leechers.max(h.leechers);
            o.size = o.size.or(h.size);
            o.date = o.date.or(h.date);
            // A magnet link adds instantly; a .torrent file has to be fetched from the site first.
            if h.link.starts_with("magnet:") && h.link.contains("&tr=") && !o.link.contains("&tr=")
            {
                o.link = h.link;
            }
            if let Some(k) = h.info_hash {
                index.insert(k.clone(), i);
                o.info_hash.get_or_insert(k);
            }
            for s in h.sources {
                if !o.sources.contains(&s) {
                    o.sources.push(s);
                }
            }
        } else {
            if let Some(k) = &h.info_hash {
                index.insert(k.clone(), out.len());
            }
            titles.entry(title).or_insert(out.len());
            out.push(h);
        }
    }
    out.sort_by_key(|h| std::cmp::Reverse(h.date.unwrap_or(0)));
    out
}

// ---- text helpers ----

fn between<'a>(s: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let i = s.find(start)? + start.len();
    let rest = &s[i..];
    Some(&rest[..rest.find(end)?])
}

/// Text of the first `<name ...>text</name>`, without CDATA wrapper, entities decoded.
fn tag(s: &str, name: &str) -> Option<String> {
    let open = format!("<{name}");
    let close = format!("</{name}>");
    let mut from = 0;
    loop {
        let i = from + s[from..].find(&open)?;
        let after = &s[i + open.len()..];
        // Do not mistake <linkfoo> for <link>.
        if !after.starts_with(['>', ' ', '\n', '\t', '\r']) {
            from = i + open.len();
            continue;
        }
        let gt = after.find('>')?;
        if after[..gt].ends_with('/') {
            from = i + open.len();
            continue;
        }
        let body = &after[gt + 1..];
        let body = body[..body.find(&close)?].trim();
        return Some(
            match body
                .strip_prefix("<![CDATA[")
                .and_then(|b| b.strip_suffix("]]>"))
            {
                Some(raw) => raw.trim().to_owned(),
                None => unescape(body),
            },
        );
    }
}

fn attr(s: &str, element: &str, name: &str) -> Option<String> {
    let el = between(s, &format!("<{element} "), ">")?;
    Some(unescape(between(el, &format!("{name}=\""), "\"")?))
}

fn torznab(item: &str, name: &str) -> Option<String> {
    let i = item.find(&format!("name=\"{name}\""))?;
    let start = item[..i].rfind('<')?;
    Some(unescape(between(
        &item[start..start + item[start..].find('>')?],
        "value=\"",
        "\"",
    )?))
}

pub fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let end = rest
            .char_indices()
            .take(10)
            .find(|(_, c)| *c == ';')
            .map(|(i, _)| i);
        let decoded = end.and_then(|e| {
            let c = match &rest[1..e] {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                "nbsp" => ' ',
                n => {
                    let n = n.strip_prefix('#')?;
                    let code = match n.strip_prefix(['x', 'X']) {
                        Some(h) => u32::from_str_radix(h, 16).ok()?,
                        None => n.parse().ok()?,
                    };
                    char::from_u32(code)?
                }
            };
            Some((c, e + 1))
        });
        let (c, used) = decoded.unwrap_or(('&', 1));
        out.push(c);
        rest = &rest[used..];
    }
    out.push_str(rest);
    out
}

fn strip_tags(s: &str) -> String {
    let mut out = String::new();
    let mut inside = false;
    for c in s.chars() {
        match c {
            '<' => inside = true,
            '>' => inside = false,
            c if !inside => out.push(c),
            _ => {}
        }
    }
    unescape(&out)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn parse_size(s: &str) -> Option<u64> {
    let s = s.trim();
    let split = s.find(|c: char| !(c.is_ascii_digit() || c == '.'))?;
    let n: f64 = s[..split].parse().ok()?;
    let unit = s[split..].trim().to_ascii_uppercase();
    let factor = match unit.chars().next()? {
        'B' => 1u64,
        'K' => 1 << 10,
        'M' => 1 << 20,
        'G' => 1 << 30,
        'T' => 1 << 40,
        _ => return None,
    };
    Some((n * factor as f64) as u64)
}

/// Accepts RFC 2822, ISO 8601 and dmhy's `2026/10/17 23:42`. `default_offset` is in hours.
fn parse_date(s: &str, default_offset: i64) -> Option<i64> {
    let s = s.trim();
    let nums = |t: &str| -> Vec<i64> {
        t.split(|c: char| !c.is_ascii_digit())
            .filter(|p| !p.is_empty())
            .filter_map(|p| p.parse().ok())
            .collect()
    };
    let (y, mo, d, time, zone): (i64, i64, i64, &str, &str);
    if s.as_bytes().first()?.is_ascii_digit() && s.get(4..5).is_some_and(|c| c == "-" || c == "/") {
        let n = nums(s.get(..10)?);
        (y, mo, d) = (*n.first()?, *n.get(1)?, *n.get(2)?);
        let t = s.get(11..)?;
        let z = t.find(['Z', '+', '-']).unwrap_or(t.len());
        (time, zone) = (&t[..z], &t[z..]);
    } else {
        let s = s.split_once(',').map_or(s, |(_, r)| r).trim();
        let mut p = s.split_whitespace();
        d = p.next()?.parse().ok()?;
        let m = p.next()?;
        const MONTHS: &str = "JanFebMarAprMayJunJulAugSepOctNovDec";
        mo = MONTHS.find(m.get(..3)?)? as i64 / 3 + 1;
        y = p.next()?.parse().ok()?;
        time = p.next()?;
        zone = p.next().unwrap_or("");
    }
    let t = nums(time.split('.').next()?);
    let (h, mi, sec) = (*t.first()?, *t.get(1)?, t.get(2).copied().unwrap_or(0));
    let offset = match zone.as_bytes().first() {
        Some(sign @ (b'+' | b'-')) => {
            let z: String = zone[1..].chars().filter(char::is_ascii_digit).collect();
            let m = z.get(..2)?.parse::<i64>().ok()? * 60
                + z.get(2..4).and_then(|m| m.parse().ok()).unwrap_or(0);
            if *sign == b'-' { -m } else { m }
        }
        Some(_) => 0,
        None => default_offset * 60,
    };
    // Days since 1970-01-01 (Howard Hinnant's algorithm).
    let yy = if mo <= 2 { y - 1 } else { y };
    let era = yy.div_euclid(400);
    let yoe = yy - era * 400;
    let doy = (153 * (mo + if mo > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let days = era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719468;
    Some(days * 86400 + h * 3600 + mi * 60 + sec - offset * 60)
}

/// Info hash as 40 lower-case hex digits; accepts hex or the base32 form dmhy uses.
pub fn normalize_hash(s: &str) -> Option<String> {
    let s = s.trim();
    if s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Some(s.to_ascii_lowercase());
    }
    if s.len() != 32 {
        return None;
    }
    let (mut acc, mut bits, mut out) = (0u32, 0, Vec::with_capacity(20));
    for b in s.bytes() {
        let v = match b.to_ascii_uppercase() {
            c @ b'A'..=b'Z' => c - b'A',
            c @ b'2'..=b'7' => c - b'2' + 26,
            _ => return None,
        };
        acc = (acc << 5) | v as u32;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(crate::util::hex(&out))
}

pub fn magnet_hash(link: &str) -> Option<String> {
    let i = link.find("urn:btih:")? + 9;
    normalize_hash(link[i..].split('&').next()?)
}

// ---- page parsers ----

fn parse_dmhy(html: &str) -> Vec<Hit> {
    let Some(body) = between(html, "<tbody", "</tbody>") else {
        return Vec::new();
    };
    body.split("<tr")
        .skip(1)
        .filter_map(|row| {
            let link = unescape(between(row, "href=\"magnet:", "\"")?);
            let link = format!("magnet:{link}");
            let title_cell = &row[row.find("class=\"title\"")?..];
            let view = title_cell.find("href=\"/topics/view/")?;
            let a = &title_cell[view..];
            let page = between(a, "href=\"", "\"")?;
            let title = strip_tags(between(a, ">", "</a>")?);
            let size = row
                .split("<td nowrap=\"nowrap\" align=\"center\">")
                .find_map(|c| parse_size(c.split('<').next()?));
            Some(Hit {
                title,
                info_hash: magnet_hash(&link),
                link,
                size,
                seeders: between(row, "btl_1\">", "<").and_then(|s| s.trim().parse().ok()),
                leechers: between(row, "bts_1\">", "<").and_then(|s| s.trim().parse().ok()),
                date: between(row, "display: none;\">", "<").and_then(|d| parse_date(d, 8)),
                page: Some(format!("https://share.dmhy.org{page}")),
                sources: Vec::new(),
            })
        })
        .collect()
}

fn parse_rss(xml: &str) -> Vec<Hit> {
    xml.split("<item")
        .skip(1)
        .filter_map(|item| {
            let item = item.split("</item>").next()?;
            let title = tag(item, "title")?;
            let page_link = tag(item, "link");
            let enclosure = attr(item, "enclosure", "url");
            let link = torznab(item, "magneturl")
                .or(enclosure)
                .or_else(|| page_link.clone())?;
            if !(link.starts_with("magnet:") || link.starts_with("http")) {
                return None;
            }
            // Mikan names its files after the info hash.
            let from_name = || normalize_hash(link.rsplit('/').next()?.strip_suffix(".torrent")?);
            let info_hash = tag(item, "nyaa:infoHash")
                .or_else(|| torznab(item, "infohash"))
                .and_then(|h| normalize_hash(&h))
                .or_else(|| magnet_hash(&link))
                .or_else(from_name)
                .or_else(|| magnet_hash(item));
            let size = tag(item, "nyaa:size")
                .and_then(|s| parse_size(&s))
                .or_else(|| tag(item, "torrent:contentLength")?.parse().ok())
                .or_else(|| tag(item, "contentLength")?.parse().ok())
                .or_else(|| tag(item, "size")?.parse().ok())
                .or_else(|| {
                    parse_size(between(
                        &strip_tags(&tag(item, "description")?),
                        "Size: ",
                        " ",
                    )?)
                })
                .or_else(|| attr(item, "enclosure", "length")?.parse().ok())
                // Some feeds put a placeholder such as 0 or 1 here.
                .filter(|s| *s > 1024);
            let page = tag(item, "guid")
                .filter(|g| g.starts_with("http"))
                .or(page_link);
            Some(Hit {
                info_hash,
                size,
                seeders: tag(item, "nyaa:seeders")
                    .or_else(|| torznab(item, "seeders"))
                    .and_then(|s| s.parse().ok()),
                leechers: tag(item, "nyaa:leechers").and_then(|s| s.parse().ok()),
                date: tag(item, "pubDate").and_then(|d| parse_date(&d, 8)),
                page: page.filter(|p| *p != link),
                title: title.split_whitespace().collect::<Vec<_>>().join(" "),
                link,
                sources: Vec::new(),
            })
        })
        .collect()
}

fn parse_bangumi(json: &str) -> anyhow::Result<Vec<Hit>> {
    let v: serde_json::Value = serde_json::from_str(json)?;
    let list = v["torrents"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("回應格式不符"))?;
    Ok(list
        .iter()
        .filter_map(|t| {
            let link = t["magnet"].as_str()?.to_owned();
            let num = |k: &str| t[k].as_u64().map(|n| n as u32);
            Some(Hit {
                title: t["title"].as_str()?.trim().to_owned(),
                info_hash: magnet_hash(&link),
                link,
                size: t["size"].as_str().and_then(parse_size),
                // The site reports 0 for torrents it does not track.
                seeders: num("seeders").filter(|n| *n > 0),
                leechers: num("leechers").filter(|n| *n > 0),
                date: t["publish_time"].as_str().and_then(|d| parse_date(d, 0)),
                page: t["_id"]
                    .as_str()
                    .map(|id| format!("https://bangumi.moe/torrent/{id}")),
                sources: Vec::new(),
            })
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(
            parse_date("Tue, 01 Dec 2026 03:54:45 -0000", 0),
            Some(1796097285)
        );
        assert_eq!(
            parse_date("Sat, 17 Oct 2026 23:42:42 +0800", 0),
            Some(1792251762)
        );
        assert_eq!(parse_date("2026/10/17 23:42", 8), Some(1792251720));
        assert_eq!(parse_date("2026-10-17T23:42:00", 8), Some(1792251720));
        assert_eq!(parse_date("2026-08-27T21:32:36.253Z", 8), Some(1787866356));
        assert_eq!(parse_date("garbage", 0), None);
        assert_eq!(parse_date("", 0), None);
    }

    #[test]
    fn sizes() {
        assert_eq!(parse_size("7.6GB"), Some(8160437862));
        assert_eq!(parse_size("70.2 GiB"), Some(75376676044));
        assert_eq!(parse_size("350 MB"), Some(367001600));
        assert_eq!(parse_size("abc"), None);
    }

    #[test]
    fn hashes() {
        let hex = "8e4e8471b226e311eb7b3b77476eec7834052dbd";
        assert_eq!(
            normalize_hash("RZHII4NSE3RRD233HN3UO3XMPA2AKLN5").as_deref(),
            Some(hex)
        );
        assert_eq!(normalize_hash(&hex.to_uppercase()).as_deref(), Some(hex));
        assert_eq!(
            magnet_hash(&format!("magnet:?xt=urn:btih:{hex}&dn=x")).as_deref(),
            Some(hex)
        );
        assert_eq!(normalize_hash("nope"), None);
    }

    #[test]
    fn entities() {
        assert_eq!(
            unescape("a &amp;&lt;b&gt; &#39;&#x4e2d; & c &bogus;"),
            "a &<b> '中 & c &bogus;"
        );
        assert_eq!(unescape("中文&中文中文中文中文"), "中文&中文中文中文中文");
    }

    #[test]
    fn dmhy_row() {
        let html = r#"<tbody><tr class=""><td width="98"> 2026/10/17 23:42 <span style="display: none;">2026/10/17 23:42</span></td>
<td class="title"><span class="tag"><a href="/topics/list/team_id/669" > 喵萌奶茶屋</a></span>
<a href="/topics/view/729092_x.html" target="_blank" > 【喵萌】[Sousou no <span class="keyword">Frieren</span>][29-38] &amp; 特典</a></td>
<td nowrap="nowrap" align="center"><a class="download-arrow" href="magnet:?xt=urn:btih:RZHII4NSE3RRD233HN3UO3XMPA2AKLN5&dn=&tr=http%3A%2F%2Fa">&nbsp;</a></td>
<td nowrap="nowrap" align="center">7.6GB</td><td nowrap="nowrap" align="center"><span class="btl_1">14</span></td>
<td nowrap="nowrap" align="center"><span class="bts_1">0</span></td></tr></tbody>"#;
        let h = &parse_dmhy(html)[0];
        assert_eq!(h.title, "【喵萌】[Sousou no Frieren][29-38] & 特典");
        assert_eq!(
            h.info_hash.as_deref(),
            Some("8e4e8471b226e311eb7b3b77476eec7834052dbd")
        );
        assert_eq!(
            (h.size, h.seeders, h.leechers),
            (Some(8160437862), Some(14), Some(0))
        );
        assert_eq!(
            h.page.as_deref(),
            Some("https://share.dmhy.org/topics/view/729092_x.html")
        );
    }

    #[test]
    fn rss_items() {
        let xml = r#"<rss><item><title>A &amp; B</title><link>https://nyaa.si/download/1.torrent</link>
<guid isPermaLink="true">https://nyaa.si/view/1</guid><pubDate>Tue, 01 Dec 2026 03:54:45 -0000</pubDate>
<nyaa:seeders>6</nyaa:seeders><nyaa:infoHash>26d677d7163e1441f8f60bf365e0ac8dbeedc237</nyaa:infoHash><nyaa:size>70.2 GiB</nyaa:size></item>
<item><link>https://mikanani.me/Home/Episode/8e4e8471b226e311eb7b3b77476eec7834052dbd</link><title>M</title>
<torrent xmlns="x"><contentLength>8160437760</contentLength><pubDate>2026-10-17T23:42:00</pubDate></torrent>
<enclosure type="application/x-bittorrent" length="8160437760" url="https://mikanani.me/Download/20261017/8e4e8471b226e311eb7b3b77476eec7834052dbd.torrent" /></item>
<item><title><![CDATA[T <1>]]></title><link><![CDATA[https://x/1.torrent]]></link><torznab:attr name="seeders" value="9"/><enclosure url="magnet:?xt=urn:btih:8e4e8471b226e311eb7b3b77476eec7834052dbd&amp;tr=u" length="0"/></item></rss>"#;
        let h = parse_rss(xml);
        assert_eq!(h.len(), 3);
        assert_eq!(
            (h[0].title.as_str(), h[0].seeders, h[0].size),
            ("A & B", Some(6), Some(75376676044))
        );
        assert_eq!(h[0].page.as_deref(), Some("https://nyaa.si/view/1"));
        assert_eq!(h[1].size, Some(8160437760));
        assert_eq!(h[1].date, Some(1792251720));
        assert_eq!((h[2].title.as_str(), h[2].seeders), ("T <1>", Some(9)));
        assert!(h[2].link.ends_with("&tr=u"));
        // The last two are the same torrent.
        let merged = merge(h);
        assert_eq!(merged.len(), 2);
    }

    #[test]
    fn merges_by_title_only_when_a_hash_is_missing() {
        let hit = |title: &str, hash: Option<&str>| Hit {
            title: title.into(),
            info_hash: hash.map(str::to_owned),
            ..Default::default()
        };
        assert_eq!(
            merge(vec![hit("[A] X 01", None), hit("[A]  x-01", Some("1"))]).len(),
            1
        );
        assert_eq!(
            merge(vec![hit("X", Some("2")), hit("X", Some("1"))]).len(),
            2
        );
    }

    #[test]
    fn broken_pages_do_not_panic() {
        for s in [
            "",
            "<item",
            "<item><title>",
            "<tbody><tr>magnet:",
            "<item><title>x</title><link/></item>",
        ] {
            parse_rss(s);
            parse_dmhy(s);
            assert!(parse_bangumi(s).is_err());
        }
    }
}

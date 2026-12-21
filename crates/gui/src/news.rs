//! The latest news of a game, read from Blizzard's news site: its pages carry the articles as JSON inside the HTML.
use crate::icons::{RawIcon, to_color_image};
use serde_json::Value;
use std::path::PathBuf;

/// How many articles are kept: the carousel and what is listed below it.
pub(crate) const KEEP: usize = 12;
/// Pictures are only taken from Blizzard's own hosts.
const IMAGE_HOSTS: [&str; 2] = ["https://bnetcmsus-a.akamaihd.net/", "https://blz-contentstack-images.akamaized.net/"];
const SITE: &str = "https://news.blizzard.com/";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NewsItem {
    pub id: String,
    pub title: String,
    pub summary: String,
    pub category: String,
    /// "Dec 18".
    pub date: String,
    pub url: String,
    pub thumb: String,
}

/// The news site's name for a game, empty for the page with everything.
pub(crate) fn slug(product: &str) -> &'static str {
    match product {
        p if p.starts_with("wow") => "world-of-warcraft",
        "fenris" => "diablo4",
        "d3" => "diablo3",
        "osi" => "diablo-2-resurrected",
        "hsb" => "hearthstone",
        "pro" => "overwatch",
        "s2" => "starcraft2",
        "s1" => "starcraft",
        "w3" => "warcraft3",
        "hero" => "heroes-of-the-storm",
        _ => "",
    }
}

/// The text of every `self.__next_f.push([1,"..."])` call of a page, joined: the page's data.
fn payload(html: &str) -> String {
    const MARK: &str = "self.__next_f.push([1,";
    let mut out = String::new();
    let mut rest = html;
    while let Some(i) = rest.find(MARK) {
        rest = &rest[i + MARK.len()..];
        let b = rest.as_bytes();
        if b.first() != Some(&b'"') {
            continue;
        }
        let mut j = 1;
        while j < b.len() && b[j] != b'"' {
            j += if b[j] == b'\\' { 2 } else { 1 };
        }
        if let Some(lit) = rest.get(..=j)
            && let Ok(s) = serde_json::from_str::<String>(lit)
        {
            out.push_str(&s);
        }
        rest = &rest[j.min(rest.len())..];
    }
    out
}

fn month_day(iso: &str) -> String {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let mut p = iso.split(['-', 'T']);
    let (_, m, d) = (p.next(), p.next().and_then(|m| m.parse::<usize>().ok()), p.next().and_then(|d| d.parse::<u32>().ok()));
    match (m.and_then(|m| MONTHS.get(m.wrapping_sub(1))), d) {
        (Some(m), Some(d)) => format!("{m} {d}"),
        _ => String::new(),
    }
}

fn item(o: &Value) -> Option<(String, NewsItem)> {
    let p = &o["properties"];
    let id = p["newsId"].as_str()?.to_string();
    let url = format!("{}{}", SITE.trim_end_matches('/'), p["newsPath"].as_str().filter(|u| u.starts_with('/') && !u.starts_with("//"))?);
    let thumb = p["staticAsset"]["imageUrl"].as_str().map(|u| if u.starts_with("//") { format!("https:{u}") } else { u.to_string() }).filter(|u| IMAGE_HOSTS.iter().any(|h| u.starts_with(h)));
    let when = p["lastUpdated"].as_str().unwrap_or_default();
    Some((
        when.to_string(),
        NewsItem {
            id,
            title: p["title"].as_str()?.trim().to_string(),
            summary: p["summary"].as_str().unwrap_or_default().trim().to_string(),
            category: p["category"].as_str().unwrap_or_default().to_string(),
            date: month_day(when),
            url,
            thumb: thumb.unwrap_or_default(),
        },
    ))
}

/// The articles on a news page, newest first.
pub(crate) fn parse(html: &str) -> Vec<NewsItem> {
    const START: &str = "{\"contentId\":\"";
    let text = payload(html);
    let mut found: Vec<(String, NewsItem)> = Vec::new();
    let mut at = 0;
    while let Some(i) = text[at..].find(START) {
        let from = at + i;
        let mut stream = serde_json::Deserializer::from_str(&text[from..]).into_iter::<Value>();
        match stream.next() {
            Some(Ok(o)) => {
                at = from + stream.byte_offset().max(1);
                if o["contentType"] == "blogs"
                    && let Some((when, it)) = item(&o)
                    && !found.iter().any(|(_, f)| f.id == it.id)
                {
                    found.push((when, it));
                }
            }
            _ => at = from + START.len(),
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found.into_iter().map(|(_, i)| i).take(KEEP).collect()
}

/// The news page of a game in a locale (`base` is the site's address with the locale, no slash at the end).
pub(crate) async fn fetch(client: &reqwest::Client, base: &str, slug: &str) -> Option<Vec<NewsItem>> {
    let url = if slug.is_empty() { base.to_string() } else { format!("{base}/{slug}") };
    let html = client.get(url).send().await.ok()?.error_for_status().ok()?.text().await.ok()?;
    let items = parse(&html);
    (!items.is_empty()).then_some(items)
}

fn cache_dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))?;
    Some(base.join("bnet-client").join("news"))
}

/// Takes out pictures nobody asked for in two weeks.
pub(crate) fn prune() {
    let Some(dir) = cache_dir() else { return };
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age.as_secs() > 14 * 86_400);
        if old {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// An article's picture, `width` pixels wide at most: from the cache or else the site (which scales it for us).
pub(crate) async fn thumb(client: &reqwest::Client, url: &str, width: u32) -> Option<RawIcon> {
    if !IMAGE_HOSTS.iter().any(|h| url.starts_with(h)) {
        return None;
    }
    let tag = url.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    let file = cache_dir()?.join(format!("{tag:016x}-{width}.img"));
    let decode = |b: &[u8]| image::load_from_memory(b).ok().map(|i| to_color_image(&i).fit(width));
    if let Some(art) = std::fs::read(&file).ok().and_then(|b| decode(&b)) {
        return Some(art);
    }
    let bytes = client.get(format!("{url}?imwidth={width}")).send().await.ok()?.error_for_status().ok()?.bytes().await.ok()?;
    if bytes.len() > 6_000_000 {
        return None;
    }
    let art = decode(&bytes)?;
    let _ = std::fs::create_dir_all(file.parent()?);
    let _ = std::fs::write(&file, &bytes);
    Some(art)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A page like the site's: the data sits in escaped strings of push calls, an article may be split across two of them.
    fn page(items: &[(&str, &str, &str)], host: &str) -> String {
        let mut text = String::from("0:[\"$\",\"div\",null,{\"children\":[");
        for (id, title, when) in items {
            let title = title.replace('"', "\\\"");
            text.push_str(&format!(
                "{{\"contentId\":\"blt{id}\",\"contentType\":\"blogs\",\"properties\":{{\"title\":\"{title}\",\"summary\":\"About {title}\",\"category\":\"News\",\"staticAsset\":{{\"imageUrl\":\"//{host}/cms/blog_thumbnail/aa/{id}.png\"}},\"lastUpdated\":\"{when}\",\"newsPath\":\"/en-us/article/{id}/x\",\"newsId\":\"{id}\"}}}},"
            ));
        }
        text.push_str("{\"contentId\":\"bltother\",\"contentType\":\"sidebar\",\"properties\":{}}]}]");
        let (a, b) = text.split_at(text.len() / 2);
        let push = |s: &str| format!("<script>self.__next_f.push([1,{}])</script>", serde_json::to_string(s).unwrap());
        format!("<html>{}{}</html>", push(a), push(b))
    }

    #[test]
    fn articles_come_out_newest_first_once_each() {
        let html = page(&[("1", "Old", "2026-12-01T10:00:00Z"), ("2", "New \"quoted\"", "2026-12-18T10:00:00Z"), ("1", "Old", "2026-12-01T10:00:00Z")], "bnetcmsus-a.akamaihd.net");
        let items = parse(&html);
        assert_eq!(items.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(), ["2", "1"]);
        assert_eq!(items[0].title, "New \"quoted\"");
        assert_eq!(items[0].date, "Dec 18");
        assert_eq!(items[0].url, "https://news.blizzard.com/en-us/article/2/x");
        assert_eq!(items[0].thumb, "https://bnetcmsus-a.akamaihd.net/cms/blog_thumbnail/aa/2.png");
    }

    #[test]
    fn a_picture_from_another_host_is_dropped() {
        let html = page(&[("1", "A", "2026-12-01T10:00:00Z")], "evil.example");
        assert_eq!(parse(&html)[0].thumb, "");
    }

    #[test]
    fn games_have_their_own_news_page() {
        assert_eq!((slug("wowf"), slug("wow_classic"), slug("fenris"), slug("w1r")), ("world-of-warcraft", "world-of-warcraft", "diablo4", ""));
    }
}

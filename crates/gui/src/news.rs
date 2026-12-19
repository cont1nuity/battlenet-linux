//! Blizzard's news, read from the public news site: the page carries its article list as data for its own scripts.
use anyhow::Result;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Article {
    pub title: String,
    /// The game it is about, when there is one.
    pub game: String,
    pub category: String,
    /// Day it was published or last changed, `YYYY-MM-DD`.
    pub date: String,
    pub url: String,
    pub image: String,
}

/// News site language for a game region.
pub(crate) fn locale_for(region: &str) -> &'static str {
    match region.to_lowercase().as_str() {
        "us" => "en-us",
        "kr" => "ko-kr",
        "tw" => "zh-tw",
        _ => "en-gb",
    }
}

pub(crate) async fn fetch(client: &reqwest::Client, region: &str) -> Result<Vec<Article>> {
    let url = format!("https://news.blizzard.com/{}", locale_for(region));
    let html = client.get(&url).header("User-Agent", "Mozilla/5.0").send().await?.error_for_status()?.text().await?;
    let list = parse(&html);
    if list.is_empty() {
        anyhow::bail!("the news page has a layout this client does not know");
    }
    Ok(list)
}

/// The text of the page's data chunks (`self.__next_f.push([1,"..."])`), unescaped and joined.
fn page_data(html: &str) -> String {
    const START: &str = "self.__next_f.push([1,\"";
    let mut out = String::new();
    let mut rest = html;
    while let Some(i) = rest.find(START) {
        rest = &rest[i + START.len()..];
        let Some(end) = rest.find("\"])</script>") else { break };
        if let Ok(s) = serde_json::from_str::<String>(&format!("\"{}\"", &rest[..end])) {
            out.push_str(&s);
        }
        rest = &rest[end..];
    }
    out
}

/// The JSON string that starts right after `key` (which ends in an opening quote) in `text`.
fn string_after(text: &str, key: &str) -> Option<String> {
    let i = text.find(key)? + key.len() - 1;
    serde_json::Deserializer::from_str(&text[i..]).into_iter::<String>().next()?.ok()
}

fn last_string_after(text: &str, key: &str) -> Option<String> {
    let i = text.rfind(key)? + key.len() - 1;
    serde_json::Deserializer::from_str(&text[i..]).into_iter::<String>().next()?.ok()
}

pub(crate) fn parse(html: &str) -> Vec<Article> {
    let data = page_data(html);
    let mut out: Vec<Article> = Vec::new();
    let mut from = 0;
    while let Some(p) = data[from..].find("\"newsUrl\":\"").map(|i| i + from) {
        from = p + 1;
        let Some(start) = data[..p].rfind("\"properties\":{\"title\":\"") else { continue };
        let seg = &data[start..p];
        let (Some(title), Some(url)) = (string_after(seg, "\"title\":\""), string_after(&data[p..], "\"newsUrl\":\"")) else { continue };
        if out.iter().any(|a| a.url == url) || !url.starts_with("https://news.blizzard.com/") {
            continue;
        }
        let game = seg.find("\"cxpProduct\":{").and_then(|i| string_after(&seg[i..], "\"title\":\"")).unwrap_or_default();
        let image = last_string_after(seg, "\"imageUrl\":\"").map(|u| if u.starts_with("//") { format!("https:{u}") } else { u }).unwrap_or_default();
        out.push(Article {
            title,
            game,
            category: last_string_after(seg, "\"category\":\"").unwrap_or_default(),
            date: last_string_after(seg, "\"lastUpdated\":\"").map(|d| d.chars().take(10).collect()).unwrap_or_default(),
            url,
            image,
        });
    }
    out
}

/// One piece of an article, in reading order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Block {
    Heading(String),
    Text(String),
    Item { depth: u8, text: String },
    Rule,
    /// A picture, as an absolute address.
    Image(String),
}

pub(crate) async fn fetch_body(client: &reqwest::Client, url: &str) -> Result<Vec<Block>> {
    let html = client.get(url).header("User-Agent", "Mozilla/5.0").send().await?.error_for_status()?.text().await?;
    let blocks = parse_body(&html);
    if blocks.is_empty() {
        anyhow::bail!("the article has a layout this client does not know");
    }
    Ok(blocks)
}

/// The article text from the page, which carries it as plain HTML (`<section class="blog">`).
pub(crate) fn parse_body(html: &str) -> Vec<Block> {
    let Some(start) = html.find("<section class=\"blog\"") else { return vec![] };
    let body = &html[start..];
    let body = &body[..body.find("</section>").unwrap_or(body.len())];
    let mut out: Vec<Block> = Vec::new();
    let (mut text, mut depth, mut heading, mut item) = (String::new(), 0u8, false, false);
    let flush = |text: &mut String, out: &mut Vec<Block>, heading: bool, item: bool, depth: u8| {
        let t = text.split_whitespace().collect::<Vec<_>>().join(" ");
        text.clear();
        if t.is_empty() {
            return;
        }
        out.push(if heading {
            Block::Heading(t)
        } else if item {
            Block::Item { depth: depth.saturating_sub(1), text: t }
        } else {
            Block::Text(t)
        });
    };
    let mut rest = body;
    while let Some(lt) = rest.find('<') {
        text.push_str(&decode_entities(&rest[..lt]));
        rest = &rest[lt..];
        let Some(gt) = rest.find('>') else { break };
        let tag = &rest[1..gt];
        rest = &rest[gt + 1..];
        let closing = tag.starts_with('/');
        let name: String = tag.trim_start_matches('/').chars().take_while(|c| c.is_ascii_alphanumeric()).collect::<String>().to_lowercase();
        match (name.as_str(), closing) {
            ("script" | "style", false) => {
                let end = format!("</{name}");
                rest = rest.find(&end).map_or("", |i| &rest[i..]);
            }
            ("p" | "div" | "blockquote" | "table" | "tr", _) => flush(&mut text, &mut out, heading, item, depth),
            ("h1" | "h2" | "h3" | "h4" | "h5" | "h6", c) => {
                flush(&mut text, &mut out, heading, item, depth);
                heading = !c;
            }
            ("ul" | "ol", c) => {
                flush(&mut text, &mut out, heading, item, depth);
                depth = if c { depth.saturating_sub(1) } else { depth.saturating_add(1) };
                item = false;
            }
            ("li", c) => {
                flush(&mut text, &mut out, heading, item, depth);
                item = !c;
            }
            ("br", _) => text.push(' '),
            ("hr", _) => {
                flush(&mut text, &mut out, heading, item, depth);
                out.push(Block::Rule);
            }
            ("img", _) => {
                flush(&mut text, &mut out, heading, item, depth);
                if let Some(src) = attribute(tag, "src").or_else(|| attribute(tag, "data-src")) {
                    out.push(Block::Image(absolute(&src)));
                }
            }
            _ => {}
        }
    }
    flush(&mut text, &mut out, heading, item, depth);
    out
}

fn absolute(src: &str) -> String {
    if let Some(rest) = src.strip_prefix("//") {
        format!("https://{rest}")
    } else if src.starts_with('/') {
        format!("https://news.blizzard.com{src}")
    } else {
        src.to_string()
    }
}

/// The value of an attribute in the inside of a tag.
fn attribute(tag: &str, name: &str) -> Option<String> {
    let key = format!(" {name}=");
    let i = tag.find(&key)? + key.len();
    let rest = &tag[i..];
    let quote = rest.chars().next().filter(|c| *c == '"' || *c == '\'')?;
    let end = rest[1..].find(quote)?;
    Some(decode_entities(&rest[1..1 + end]))
}

fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let decoded = rest.find(';').filter(|e| *e <= 10).and_then(|e| {
            let name = &rest[1..e];
            let ch = match name {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some(' '),
                "rsquo" | "lsquo" => Some('\''),
                "rdquo" | "ldquo" => Some('"'),
                "ndash" => Some('\u{2013}'),
                "mdash" => Some('\u{2014}'),
                "hellip" => Some('\u{2026}'),
                _ => name
                    .strip_prefix('#')
                    .and_then(|n| n.strip_prefix(['x', 'X']).map_or_else(|| n.parse().ok(), |h| u32::from_str_radix(h, 16).ok()))
                    .and_then(char::from_u32),
            }?;
            Some((ch, e + 1))
        });
        match decoded {
            Some((ch, used)) => {
                out.push(ch);
                rest = &rest[used..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // One article as the page carries it, cut from the real page.
    const ARTICLE: &str = r##""properties":{"title":"WoW Holiday Build-a-Bundle: Pick Your Ride, Pick Your Pals","internalTitle":"WoW Holiday Build-a-Bundle: Pick Your Ride, Pick Your Pals:24315290","cxpProduct":{"cxpProductId":"blt2caca37e42f19839","titleId":5730135,"title":"World of Warcraft","internalTitle":"World of Warcraft","productCode":"WoW","segment":"world-of-warcraft","logo":{"imageUrl":"https://blz-contentstack-images.akamaized.net/v3/assets/blt286175c11a6b3f4c/blt637a995645d7e161/5d48a388a58fc57f3dafd9f1/world-of-warcraft.svg","imageFileType":"image/svg+xml","imageAltText":"World of Warcraft","url":"https://blz-contentstack-images.akamaized.net/v3/assets/blt286175c11a6b3f4c/blt637a995645d7e161/5d48a388a58fc57f3dafd9f1/world-of-warcraft.svg","fileType":"image/svg+xml","altText":"World of Warcraft","width":512,"height":512},"context":{"locale":"en-gb"},"tactProductCode":"wow","gamePackageId":""},"cxpProductId":"blt2caca37e42f19839","summary":"Looking for your next trusty ride or a new companion for the road? Through 5 January, mix and match mounts and pets from the in-game shop to create your own World of Warcraft Holiday Build-a-Bundle. Choose any combination of four mounts and pets from nine selected options to create a collection that’s uniquely yours, or grab your favorites individually. ","cardActions":[],"category":"News","staticAsset":{"imageUrl":"//bnetcmsus-a.akamaihd.net/cms/blog_thumbnail/0m/0MF81DUONI6O1797265128321.png","imageFileType":"image/png","imageAltText":"WoW Holiday Build-a-Bundle: Pick Your Ride, Pick Your Pals","url":"//bnetcmsus-a.akamaihd.net/cms/blog_thumbnail/0m/0MF81DUONI6O1797265128321.png","fileType":"image/png","altText":"WoW Holiday Build-a-Bundle: Pick Your Ride, Pick Your Pals"},"lastUpdated":"2026-12-18T22:47:00Z","author":"Blizzard Entertainment","newsUrl":"https://news.blizzard.com/en-gb/article/24315290/wow-holiday-build-a-bundle-pick-your-ride-pick-your-pals","newsSSOUrl":"https://news.blizzard.com/login?redirect=/en-gb/article/24315290/wow"##;

    fn page(data: &str) -> String {
        let escaped = serde_json::to_string(data).unwrap();
        format!("<html><script>self.__next_f.push([1,{escaped}])</script><body></body></html>")
    }

    #[test]
    fn articles_are_read_from_the_pages_data() {
        let data = format!("junk{ARTICLE},\"x\":1}}junk{ARTICLE}");
        let list = parse(&page(&data));
        assert_eq!(list.len(), 1, "the same article twice is listed once");
        let a = &list[0];
        assert_eq!(a.title, "WoW Holiday Build-a-Bundle: Pick Your Ride, Pick Your Pals");
        assert_eq!(a.game, "World of Warcraft");
        assert_eq!(a.category, "News");
        assert_eq!(a.date, "2026-12-18");
        assert_eq!(a.url, "https://news.blizzard.com/en-gb/article/24315290/wow-holiday-build-a-bundle-pick-your-ride-pick-your-pals");
        assert_eq!(a.image, "https://bnetcmsus-a.akamaihd.net/cms/blog_thumbnail/0m/0MF81DUONI6O1797265128321.png", "not the product logo, and with a scheme");
    }

    #[test]
    fn a_page_without_articles_gives_none() {
        assert!(parse("<html>nothing here</html>").is_empty());
        assert_eq!((locale_for("us"), locale_for("eu"), locale_for("kr")), ("en-us", "en-gb", "ko-kr"));
    }

    #[test]
    fn an_article_body_becomes_blocks_in_reading_order() {
        let html = r#"<html><section class="blog"><p>Hello &amp; welcome, <strong>friends</strong>.</p>
<h2><strong>Hotfixes</strong></h2><hr />
<ul><li>Top
  <ul><li><em>Nested</em> note&nbsp;one</li></ul></li><li>Second</li></ul>
<img src="//cdn.example/x.jpg" alt="a"><script>var x = "<p>no</p>";</script><p>Last &#8217;one&#x2019;</p></section><p>outside</p>"#;
        assert_eq!(
            parse_body(html),
            vec![
                Block::Text("Hello & welcome, friends.".into()),
                Block::Heading("Hotfixes".into()),
                Block::Rule,
                Block::Item { depth: 0, text: "Top".into() },
                Block::Item { depth: 1, text: "Nested note one".into() },
                Block::Item { depth: 0, text: "Second".into() },
                Block::Image("https://cdn.example/x.jpg".into()),
                Block::Text("Last \u{2019}one\u{2019}".into()),
            ]
        );
    }

    #[test]
    fn a_page_without_the_article_section_gives_no_blocks() {
        assert!(parse_body("<html><p>nothing</p></html>").is_empty());
    }
}

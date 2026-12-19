//! Friend avatars: the id from a friend's presence is looked up in Blizzard's avatar list and the picture fetched once.
use crate::icons::RawIcon;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

const BASE: &str = "https://blzprofile.akamaized.net";
/// Shown at most 48 points wide, drawn on screens up to twice as dense.
const SIZE: u32 = 96;

fn cache_dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))?;
    Some(base.join("bnet-client").join("avatars"))
}

/// Avatar id to the name of its picture, from the list's `avatarHashes`.
pub(crate) fn parse_manifest(json: &str) -> Option<HashMap<u32, String>> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let map = v.get("avatarHashes")?.as_object()?;
    let out: HashMap<u32, String> = map.iter().filter_map(|(k, h)| Some((k.parse().ok()?, h.as_str()?.to_string()))).filter(|(_, h)| h.len() <= 64 && h.chars().all(|c| c.is_ascii_alphanumeric())).collect();
    (!out.is_empty()).then_some(out)
}

/// The avatars to choose from: groups by game, each with the ids in it, and the avatars' names.
pub(crate) struct Catalog {
    pub groups: Vec<(String, Vec<u32>)>,
    pub names: HashMap<u32, String>,
}

fn group_label(code: &str) -> String {
    match code {
        "app" | "bnet" => "Battle.net",
        "wow" => "World of Warcraft",
        "pro" => "Overwatch",
        "wtcg" => "Hearthstone",
        "d3" => "Diablo III",
        "d4" => "Diablo IV",
        "hero" => "Heroes of the Storm",
        "s1" => "StarCraft",
        "w3" => "Warcraft III",
        other => return other.to_uppercase(),
    }
    .to_string()
}

pub(crate) fn parse_catalog(json: &str) -> Option<Catalog> {
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let mut groups: Vec<(String, Vec<u32>)> = Vec::new();
    for (code, ids) in v.get("avatarCollection")?.as_object()? {
        let ids: Vec<u32> = ids.as_array()?.iter().filter_map(|i| i.as_str()?.parse().ok()).collect();
        let label = group_label(code);
        // "app" and "bnet" share one name.
        match groups.iter_mut().find(|(l, _)| *l == label) {
            Some((_, list)) => list.extend(ids),
            None => groups.push((label, ids)),
        }
    }
    groups.retain(|(_, ids)| !ids.is_empty());
    // Named games first, the ones known only by a code after them.
    groups.sort_by_key(|(label, _)| (label.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()) && label.len() <= 8, label.clone()));
    let names = v.get("avatarMetaData").and_then(|m| m.as_object()).map(|m| m.iter().filter_map(|(k, v)| Some((k.parse().ok()?, v.get("name")?.as_str()?.to_string()))).collect()).unwrap_or_default();
    (!groups.is_empty()).then_some(Catalog { groups, names })
}

/// Read from the copy of the list the avatar worker keeps; `None` until that exists.
pub(crate) fn catalog() -> Option<Catalog> {
    parse_catalog(&std::fs::read_to_string(cache_dir()?.join("manifest.json")).ok()?)
}

async fn manifest(client: &reqwest::Client) -> Option<HashMap<u32, String>> {
    let file = cache_dir().map(|d| d.join("manifest.json"));
    let fresh = file.as_ref().and_then(|f| std::fs::metadata(f).ok()?.modified().ok()?.elapsed().ok()).is_some_and(|age| age < Duration::from_secs(24 * 3600));
    if fresh && let Some(m) = file.as_ref().and_then(|f| std::fs::read_to_string(f).ok()).and_then(|t| parse_manifest(&t)) {
        return Some(m);
    }
    let fetched = async { client.get(format!("{BASE}/static/avatar/account/manifest.json")).send().await.ok()?.error_for_status().ok()?.text().await.ok() }.await;
    if let Some(m) = fetched.as_deref().and_then(parse_manifest) {
        if let Some(f) = &file {
            let _ = std::fs::create_dir_all(f.parent()?);
            let _ = std::fs::write(f, fetched.as_deref()?);
        }
        return Some(m);
    }
    // An old copy beats none.
    file.and_then(|f| std::fs::read_to_string(f).ok()).and_then(|t| parse_manifest(&t))
}

async fn picture(client: &reqwest::Client, hash: &str) -> Option<RawIcon> {
    let file = cache_dir().map(|d| d.join(format!("{hash}.jpg")));
    let bytes = match file.as_ref().and_then(|f| std::fs::read(f).ok()) {
        Some(b) => b,
        None => {
            let b = client.get(format!("{BASE}/static/avatar/hashed/{hash}.jpg")).send().await.ok()?.error_for_status().ok()?.bytes().await.ok()?.to_vec();
            if let Some(f) = &file {
                let _ = std::fs::create_dir_all(f.parent()?);
                let _ = std::fs::write(f, &b);
            }
            b
        }
    };
    decode(&bytes, SIZE)
}

/// A picture in any format the client reads, scaled down to at most `max` pixels.
pub(crate) fn decode(bytes: &[u8], max: u32) -> Option<RawIcon> {
    let img = image::load_from_memory(bytes).ok()?.to_rgba8();
    Some(RawIcon { w: img.width(), h: img.height(), rgba: img.into_raw() }.fit(max))
}

/// Starts the worker; send it avatar ids and it answers through `done` with the picture (or `None` when there is none).
pub(crate) fn spawn(done: impl Fn(u32, Option<RawIcon>) + Send + Sync + 'static) -> tokio::sync::mpsc::UnboundedSender<u32> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<u32>();
    std::thread::spawn(move || {
        let Ok(rt) = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build() else { return };
        rt.block_on(async move {
            let client = reqwest::Client::builder().timeout(Duration::from_secs(30)).build().unwrap_or_default();
            let hashes: Arc<tokio::sync::OnceCell<Option<HashMap<u32, String>>>> = Arc::default();
            let gate = Arc::new(tokio::sync::Semaphore::new(8));
            let done = Arc::new(done);
            while let Some(id) = rx.recv().await {
                let (client, hashes, gate, done) = (client.clone(), hashes.clone(), gate.clone(), done.clone());
                tokio::spawn(async move {
                    let Ok(_permit) = gate.acquire().await else { return };
                    let list = hashes.get_or_init(|| manifest(&client)).await;
                    let icon = match list.as_ref().and_then(|l| l.get(&id)) {
                        Some(h) => picture(&client, h).await,
                        None => None,
                    };
                    done(id, icon);
                });
            }
        });
    });
    tx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_avatar_list_maps_ids_to_picture_names() {
        let m = parse_manifest(r#"{"avatarUrl":"/x/{avatarId}.jpg","avatarHashes":{"1":"4eb8607aa53cb802","38":"2b63e701","x":"bad","7":"../evil"}}"#).unwrap();
        assert_eq!((m.get(&1).map(String::as_str), m.get(&38).map(String::as_str), m.len()), (Some("4eb8607aa53cb802"), Some("2b63e701"), 2), "ids must be numbers and names plain letters and digits");
        assert!(parse_manifest("{}").is_none() && parse_manifest("nope").is_none());
    }

    #[test]
    fn the_catalog_groups_avatars_by_game_with_names() {
        let c = parse_catalog(r#"{"avatarCollection":{"anbs":["9"],"app":["1"],"bnet":["662"],"wow":["38","3"],"zzz":[]},"avatarMetaData":{"38":{"name":"Eye"}},"avatarHashes":{}}"#).unwrap();
        assert_eq!(c.groups, vec![("Battle.net".to_string(), vec![1, 662]), ("World of Warcraft".to_string(), vec![38, 3]), ("ANBS".to_string(), vec![9])]);
        assert_eq!(c.names.get(&38).map(String::as_str), Some("Eye"));
        assert!(parse_catalog("{}").is_none());
    }

    #[test]
    fn pictures_are_decoded_and_scaled_to_the_size_shown() {
        let mut jpg = std::io::Cursor::new(Vec::new());
        image::RgbImage::from_pixel(256, 256, image::Rgb([200, 30, 30])).write_to(&mut jpg, image::ImageFormat::Jpeg).unwrap();
        let icon = decode(jpg.get_ref(), SIZE).unwrap();
        assert_eq!((icon.w, icon.h), (SIZE, SIZE));
        assert!(decode(b"not an image", SIZE).is_none());
    }
}

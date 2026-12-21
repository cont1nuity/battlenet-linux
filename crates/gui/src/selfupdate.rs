//! Looks for a newer release of the launcher on GitHub, and replaces a running AppImage with it.
use anyhow::{Context, Result, bail};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::AsyncWriteExt;

pub(crate) const REPOSITORY: &str = env!("CARGO_PKG_REPOSITORY");
pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");

/// People who wrote code before the list could be asked for, and what is shown when GitHub cannot be reached.
pub(crate) const CONTRIBUTORS: &[&str] = &["muleyo"];

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Asset {
    pub(crate) name: String,
    pub(crate) url: String,
    pub(crate) size: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Release {
    /// Without the leading "v".
    pub(crate) version: String,
    pub(crate) page: String,
    pub(crate) appimage: Option<Asset>,
    pub(crate) sums: Option<Asset>,
}

/// The GitHub API of the repository. `BNET_CLIENT_UPDATE_API` points it elsewhere (for testing against a local server).
fn api() -> String {
    if let Some(v) = std::env::var("BNET_CLIENT_UPDATE_API").ok().filter(|v| !v.is_empty()) {
        return v.trim_end_matches('/').to_string();
    }
    format!("https://api.github.com/repos/{}", REPOSITORY.trim_start_matches("https://github.com/"))
}

fn client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder().user_agent(concat!("bnet-client/", env!("CARGO_PKG_VERSION"))).connect_timeout(Duration::from_secs(15)).build()?)
}

/// "v1.2.3-rc1" as [1, 2, 3].
fn parse_version(s: &str) -> Option<Vec<u64>> {
    let core = s.trim().trim_start_matches('v').split(['-', '+']).next()?;
    let parts = core.split('.').map(|p| p.parse::<u64>().ok()).collect::<Option<Vec<_>>>()?;
    (!parts.is_empty()).then_some(parts)
}

/// Whether `latest` is a later version than `current`; anything that is not a version is not newer.
pub(crate) fn newer(latest: &str, current: &str) -> bool {
    let (Some(mut a), Some(mut b)) = (parse_version(latest), parse_version(current)) else { return false };
    let n = a.len().max(b.len());
    a.resize(n, 0);
    b.resize(n, 0);
    a > b
}

fn asset(v: &Value) -> Option<Asset> {
    Some(Asset { name: v["name"].as_str()?.to_string(), url: v["browser_download_url"].as_str()?.to_string(), size: v["size"].as_u64().unwrap_or(0) })
}

fn parse_release(v: &Value) -> Result<Release> {
    let tag = v["tag_name"].as_str().context("the release has no tag")?;
    let assets = v["assets"].as_array().map(|a| a.iter().filter_map(asset).collect::<Vec<_>>()).unwrap_or_default();
    Ok(Release {
        version: tag.trim_start_matches('v').to_string(),
        page: v["html_url"].as_str().map_or_else(|| format!("{REPOSITORY}/releases/latest"), str::to_string),
        appimage: assets.iter().find(|a| a.name.ends_with(".AppImage") && a.name.contains("x86_64")).cloned(),
        sums: assets.iter().find(|a| a.name == "SHA256SUMS").cloned(),
    })
}

/// A release is only worth offering once its files are up: it is published first and built afterwards, and a release
/// whose build is still running (or failed) has nothing to install.
fn complete(r: &Release) -> bool {
    r.appimage.is_some() && r.sums.is_some()
}

/// The newest of the published releases that has its files, skipping drafts and pre-releases.
fn pick(list: &Value) -> Option<Release> {
    let mut best: Option<Release> = None;
    for v in list.as_array()? {
        if v["draft"].as_bool().unwrap_or(false) || v["prerelease"].as_bool().unwrap_or(false) {
            continue;
        }
        let Some(r) = parse_release(v).ok().filter(complete) else { continue };
        if best.as_ref().is_none_or(|b| newer(&r.version, &b.version)) {
            best = Some(r);
        }
    }
    best
}

/// The newest complete release, or none when there is not one (yet).
pub(crate) async fn latest() -> Result<Option<Release>> {
    let resp = client()?.get(format!("{}/releases?per_page=15", api())).header("Accept", "application/vnd.github+json").timeout(Duration::from_secs(20)).send().await?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    let resp = resp.error_for_status().context("GitHub did not answer")?;
    Ok(pick(&serde_json::from_slice(&resp.bytes().await?)?))
}

/// Who has contributed to the repository, most active first.
pub(crate) async fn contributors() -> Result<Vec<String>> {
    let resp = client()?.get(format!("{}/contributors?per_page=100", api())).header("Accept", "application/vnd.github+json").timeout(Duration::from_secs(20)).send().await?;
    let v: Value = serde_json::from_slice(&resp.error_for_status()?.bytes().await?)?;
    let names = v.as_array().context("not a list")?.iter().filter(|c| c["type"] != "Bot").filter_map(|c| c["login"].as_str()).map(str::to_string).collect::<Vec<_>>();
    if names.is_empty() {
        bail!("no contributors listed");
    }
    Ok(names)
}

/// The AppImage this launcher runs from, if it does.
pub(crate) fn running_appimage() -> Option<PathBuf> {
    std::env::var_os("APPIMAGE").map(PathBuf::from).filter(|p| p.is_file())
}

/// Where an update is put: over the AppImage that runs (`true`), or, when this is not an AppImage, as a new one in
/// `~/.local/bin`, which most shells already search.
pub(crate) fn install_destination() -> Option<(PathBuf, bool)> {
    if let Some(p) = running_appimage() {
        return Some((p, true));
    }
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    Some((home.join(".local/bin/bnet-client.AppImage"), false))
}

/// The checksum listed for `name` in a `sha256sum` file.
fn checksum_for(sums: &str, name: &str) -> Option<String> {
    sums.lines().find_map(|l| {
        let (hash, file) = l.split_once(char::is_whitespace)?;
        (file.trim().trim_start_matches('*') == name).then(|| hash.to_lowercase())
    })
}

/// Downloads the AppImage of `release` over `dest`. The new file is written beside it, checked against the published
/// checksum and moved into place only when it is whole, so a failure leaves the running version as it was.
pub(crate) async fn install(release: &Release, dest: &Path, progress: impl Fn(u64, u64)) -> Result<()> {
    let image = release.appimage.as_ref().context("the release has no AppImage")?;
    let sums = release.sums.as_ref().context("the release has no checksum file")?;
    let client = client()?;
    let sums = client.get(&sums.url).timeout(Duration::from_secs(30)).send().await?.error_for_status()?.text().await?;
    let want = checksum_for(&sums, &image.name).with_context(|| format!("no checksum listed for {}", image.name))?;

    if let Some(dir) = dest.parent() {
        tokio::fs::create_dir_all(dir).await.with_context(|| format!("cannot create {}", dir.display()))?;
    }
    let mut part = dest.as_os_str().to_owned();
    part.push(".part");
    let part = PathBuf::from(part);
    let result = download(&client, image, &part, &want, &progress).await;
    if result.is_err() {
        let _ = tokio::fs::remove_file(&part).await;
        return result;
    }
    tokio::fs::rename(&part, dest).await.context("could not replace the AppImage")
}

async fn download(client: &reqwest::Client, image: &Asset, part: &Path, want: &str, progress: &impl Fn(u64, u64)) -> Result<()> {
    let mut resp = client.get(&image.url).send().await?.error_for_status()?;
    let total = resp.content_length().unwrap_or(image.size);
    let mut file = tokio::fs::File::create(part).await.with_context(|| format!("cannot write {}", part.display()))?;
    let (mut hash, mut done) = (Sha256::new(), 0u64);
    while let Some(chunk) = resp.chunk().await? {
        hash.update(&chunk);
        file.write_all(&chunk).await?;
        done += chunk.len() as u64;
        progress(done, total);
    }
    file.flush().await?;
    drop(file);
    if hex::encode(hash.finalize()) != want {
        bail!("the download does not match its checksum");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tokio::fs::set_permissions(part, std::fs::Permissions::from_mode(0o755)).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn versions_compare_by_number_not_by_text() {
        assert!(newer("v0.10.0", "0.9.0"));
        assert!(newer("1.0", "0.99.9"));
        assert!(newer("0.1.1", "0.1"));
        assert!(!newer("v0.1.0", "0.1.0"));
        assert!(!newer("0.1.0", "0.2.0"));
        assert!(!newer("nightly", "0.1.0"));
        // a pre-release suffix does not change the number
        assert!(newer("0.2.0-rc1", "0.1.0"));
    }

    #[test]
    fn release_picks_the_x86_64_appimage_and_the_checksums() {
        let v: Value = serde_json::json!({
            "tag_name": "v0.2.0", "html_url": "https://github.com/o/r/releases/tag/v0.2.0",
            "assets": [
                {"name": "battlenet-linux-0.2.0-x86_64.tar.gz", "browser_download_url": "https://x/t", "size": 1},
                {"name": "battlenet-linux-0.2.0-x86_64.AppImage", "browser_download_url": "https://x/a", "size": 9},
                {"name": "SHA256SUMS", "browser_download_url": "https://x/s", "size": 3},
            ]
        });
        let r = parse_release(&v).unwrap();
        assert_eq!(r.version, "0.2.0");
        assert_eq!(r.appimage.unwrap().url, "https://x/a");
        assert_eq!(r.sums.unwrap().url, "https://x/s");
    }

    #[test]
    fn a_release_without_its_files_is_not_offered() {
        let asset = |n: &str| serde_json::json!({"name": n, "browser_download_url": format!("https://x/{n}"), "size": 1});
        let rel = |tag: &str, assets: Vec<Value>| serde_json::json!({"tag_name": tag, "html_url": "https://x", "assets": assets});
        let full = |tag: &str| rel(tag, vec![asset(&format!("b-{tag}-x86_64.AppImage")), asset("SHA256SUMS")]);
        // the newest is still being built
        let list = serde_json::json!([rel("v0.2.0", vec![]), full("v0.1.1"), full("v0.1.0")]);
        assert_eq!(pick(&list).unwrap().version, "0.1.1");
        // the files that are there must be the AppImage and the checksums
        assert!(pick(&serde_json::json!([rel("v0.2.0", vec![asset("SHA256SUMS")])])).is_none());
        assert!(pick(&serde_json::json!([])).is_none());
        // drafts and pre-releases do not count
        let mut draft = full("v0.3.0");
        draft["draft"] = true.into();
        let mut pre = full("v0.4.0");
        pre["prerelease"] = true.into();
        assert_eq!(pick(&serde_json::json!([draft, pre, full("v0.1.1")])).unwrap().version, "0.1.1");
    }

    #[test]
    fn checksum_lines_are_matched_by_file_name() {
        let sums = "AAA  one.tar.gz\nBeEf *two.AppImage\n";
        assert_eq!(checksum_for(sums, "two.AppImage").as_deref(), Some("beef"));
        assert_eq!(checksum_for(sums, "three"), None);
    }

    /// Serves `files` (path, body) to every request, until the test ends.
    async fn serve(files: Vec<(&'static str, Vec<u8>)>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = listener.accept().await else { return };
                let files = files.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 4096];
                    let n = s.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let path = req.split_whitespace().nth(1).unwrap_or("").to_string();
                    let body = files.iter().find(|(p, _)| *p == path).map(|(_, b)| b.clone());
                    let head = if body.is_some() { "200 OK" } else { "404 Not Found" };
                    let body = body.unwrap_or_default();
                    let _ = s.write_all(format!("HTTP/1.1 {head}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()).as_bytes()).await;
                    let _ = s.write_all(&body).await;
                });
            }
        });
        format!("http://{addr}")
    }

    fn release(base: &str, name: &str) -> Release {
        let asset = |n: &str, p: &str| Asset { name: n.into(), url: format!("{base}{p}"), size: 0 };
        Release { version: "0.2.0".into(), page: String::new(), appimage: Some(asset(name, "/image")), sums: Some(asset("SHA256SUMS", "/sums")) }
    }

    #[tokio::test]
    async fn a_new_install_creates_its_folder() {
        let body = b"fresh appimage".to_vec();
        let good = hex::encode(Sha256::digest(&body));
        let base = serve(vec![("/image", body.clone()), ("/sums", format!("{good}  app-x86_64.AppImage\n").into_bytes())]).await;
        let dir = std::env::temp_dir().join(format!("bnet-client-selfupdate-new-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let dest = dir.join("bin/bnet-client.AppImage");
        install(&release(&base, "app-x86_64.AppImage"), &dest, |_, _| {}).await.unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), body);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn install_replaces_the_file_only_with_a_matching_download() {
        let body = b"new appimage".to_vec();
        let good = hex::encode(Sha256::digest(&body));
        let base = serve(vec![("/image", body.clone()), ("/sums", format!("{good}  app-x86_64.AppImage\n").into_bytes())]).await;
        let dir = std::env::temp_dir().join(format!("bnet-client-selfupdate-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let dest = dir.join("app.AppImage");
        std::fs::write(&dest, b"old").unwrap();

        install(&release(&base, "app-x86_64.AppImage"), &dest, |_, _| {}).await.unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), body);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&dest).unwrap().permissions().mode() & 0o111, 0o111);
        }

        // a checksum that does not fit leaves the file alone and cleans up
        std::fs::write(&dest, b"old").unwrap();
        let base = serve(vec![("/image", body), ("/sums", b"00  app-x86_64.AppImage\n".to_vec())]).await;
        assert!(install(&release(&base, "app-x86_64.AppImage"), &dest, |_, _| {}).await.is_err());
        assert_eq!(std::fs::read(&dest).unwrap(), b"old");
        assert!(!dir.join("app.AppImage.part").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

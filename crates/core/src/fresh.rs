//! Installing a game from nothing: read the product's own configuration, pick tags, create the storage
//! and `.build.info`, then run the normal update.
use crate::config::Game;
use crate::install::Install;
use crate::update::{self, Event, Options, Reporter, fetch_manifest};
use anyhow::{Context, Result, bail};
use bnet_ngdp::buildinfo::{BuildInfo, BuildInfoRow};
use bnet_ngdp::cdn::CdnClient;
use bnet_ngdp::patch::{CdnEntry, PatchClient, VersionEntry};
use bnet_tact::config::{BuildConfig, CdnConfig};
use bnet_tact::download::DownloadManifest;
use std::path::Path;

/// One product's current build as the patch server and CDN describe it.
pub struct Remote {
    pub version: VersionEntry,
    pub cdn_entry: CdnEntry,
    pub cdn: CdnClient,
    pub bc_text: String,
    pub cc_text: String,
    pub bc: BuildConfig,
    pub cc: CdnConfig,
}

pub async fn fetch_remote(region: &str, product: &str) -> Result<Remote> {
    let version = update::remote_version(region, product).await?;
    let cdns = PatchClient::new().cdns(region, product).await?;
    let cdn_entry = cdns.iter().find(|c| c.name == region).or(cdns.first()).context("no CDN entry")?.clone();
    let cdn = CdnClient::from_entry(&cdn_entry);
    let bc_text = cdn.fetch_config(&version.build_config).await?;
    let cc_text = cdn.fetch_config(&version.cdn_config).await?;
    let bc = BuildConfig::parse(&bc_text)?;
    let cc = CdnConfig::parse(&cc_text)?;
    Ok(Remote { version, cdn_entry, cdn, bc_text, cc_text, bc, cc })
}

pub async fn download_manifest(r: &Remote) -> Result<DownloadManifest> {
    let key = r.bc.download.1.context("build config has no download ekey")?;
    Ok(DownloadManifest::parse(&fetch_manifest(&r.cdn, &key).await?)?)
}

/// What the product's own configuration says about installing it on Windows.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProductInfo {
    /// Folder name the app would create, e.g. "Diablo IV".
    pub dirname: String,
    pub locales: Vec<String>,
    /// Tags that always apply on Windows.
    pub tags: Vec<String>,
    /// The game's executable, relative to its folder.
    pub exe: Option<String>,
    pub args: Vec<String>,
    /// No CASC storage: the install manifest's files are plain files on disk.
    pub containerless: bool,
    /// Extra content the user may leave out (e.g. high-resolution assets).
    pub packages: Vec<Package>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Package {
    pub id: String,
    pub title: String,
    pub tags: Vec<String>,
    pub default_checked: bool,
}

impl ProductInfo {
    pub fn parse(json: &[u8]) -> Result<Self> {
        let v: serde_json::Value = serde_json::from_slice(json).context("product configuration")?;
        let all = &v["all"]["config"];
        let win = &v["platform"]["win"]["config"];
        let strings = |x: &serde_json::Value| x.as_array().map(|a| a.iter().filter_map(|s| s.as_str().map(String::from)).collect::<Vec<_>>()).unwrap_or_default();
        let game = &win["binaries"]["game"];
        let exe = game["relative_path_64"].as_str().or_else(|| game["relative_path"].as_str()).map(String::from);
        let mut locales = strings(&all["supported_locales"]);
        if locales.is_empty() {
            locales = strings(&all["display_locales"]);
        }
        Ok(ProductInfo {
            dirname: all["form"]["game_dir"]["dirname"].as_str().unwrap_or_default().to_string(),
            locales,
            tags: strings(&win["tags"]),
            exe,
            args: strings(&game["launch_arguments"]),
            containerless: all["update_method"].as_str().is_some_and(|m| m.contains("containerless")),
            packages: all["opaque_complex_data"]["tags_config_uri"]["install_packages"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter(|p| p["required"].as_bool() != Some(true) && !strings(&p["tags"]).is_empty())
                        .map(|p| Package {
                            id: p["package_id"].as_str().unwrap_or_default().to_string(),
                            title: p["title_string"]["default"].as_str().unwrap_or_default().to_string(),
                            tags: strings(&p["tags"]),
                            default_checked: p["default_checked"].as_bool().unwrap_or(false),
                        })
                        .collect()
                })
                .unwrap_or_default(),
        })
    }
}

pub async fn product_info(r: &Remote) -> Result<ProductInfo> {
    let hash = r.version.product_config.as_deref().context("the patch server lists no product configuration")?;
    ProductInfo::parse(&r.cdn.fetch_product_config(&r.cdn_entry.config_path, hash).await?)
}

fn is_locale(t: &str) -> bool {
    let b = t.as_bytes();
    b.len() == 4 && b[..2].iter().all(u8::is_ascii_lowercase) && b[2..].iter().all(u8::is_ascii_uppercase)
}

/// The tags to install: the product's Windows tags, the chosen locale and region, and for every other kind of
/// content all of it (one architecture only, the 64-bit one when offered). Optional kinds and `skip` tags are left out.
pub fn choose_tags(manifest: &[(String, u16)], platform_tags: &[String], skip: &[String], region: &str, locale: &str) -> Result<Vec<String>> {
    let has = |n: &str| manifest.iter().any(|(t, _)| t == n);
    let mut req: Vec<String> = manifest.iter().map(|(t, _)| t.clone()).filter(|t| platform_tags.contains(t)).collect();
    let available: Vec<&str> = manifest.iter().map(|(t, _)| t.as_str()).filter(|t| is_locale(t)).collect();
    if !available.is_empty() {
        if !has(locale) {
            bail!("this game is not available in {locale}; it has {}", available.join(", "));
        }
        req.push(locale.to_string());
    }
    let upper = region.to_uppercase();
    if has(&upper) {
        req.push(upper);
    }
    let mut kinds: std::collections::BTreeMap<u16, Vec<&str>> = Default::default();
    for (t, k) in manifest {
        if k & crate::select::OPTIONAL_KIND == 0 {
            kinds.entry(*k).or_default().push(t);
        }
    }
    const ARCH: [&str; 4] = ["x86_32", "x86_64", "arm64", "arm64ec"];
    for tags in kinds.values() {
        let tags: Vec<&str> = tags.iter().copied().filter(|t| !skip.iter().any(|s| s == t)).collect();
        if tags.is_empty() || tags.iter().any(|t| req.iter().any(|r| r == t)) {
            continue;
        }
        if tags.iter().all(|t| ARCH.contains(t)) && tags.contains(&"x86_64") {
            req.push("x86_64".into());
        } else {
            req.extend(tags.iter().map(|t| t.to_string()));
        }
    }
    req.dedup();
    Ok(req)
}

/// What an install would fetch.
pub struct Offer {
    pub info: ProductInfo,
    pub version: String,
    pub tags: Vec<String>,
    pub bytes: u64,
    pub files: usize,
}

/// `skip_packages` are ids of optional packages left out.
pub async fn offer(remote: &Remote, region: &str, locale: &str, skip_packages: &[String]) -> Result<Offer> {
    let info = product_info(remote).await?;
    let skip: Vec<String> = info.packages.iter().filter(|p| skip_packages.contains(&p.id)).flat_map(|p| p.tags.clone()).collect();
    if info.containerless {
        let key = remote.bc.install.1.context("build config has no install ekey")?;
        let man = bnet_tact::install::InstallManifest::parse(&fetch_manifest(&remote.cdn, &key).await?)?;
        let mtags: Vec<(String, u16)> = man.tags.iter().map(|t| (t.name.clone(), t.kind)).collect();
        let tags = choose_tags(&mtags, &info.tags, &skip, region, locale)?;
        let wanted = crate::select::Wanted::new(&mtags, &tags);
        let sel: Vec<_> = man.entries.iter().filter(|e| wanted.accepts(|t| man.entry_has_tag(e, t))).collect();
        let bytes = sel.iter().map(|e| e.size).sum();
        return Ok(Offer { info, version: remote.version.versions_name.clone(), tags, bytes, files: sel.len() });
    }
    let dl = download_manifest(remote).await?;
    let mtags: Vec<(String, u16)> = dl.tags.iter().map(|t| (t.name.clone(), t.kind)).collect();
    let tags = choose_tags(&mtags, &info.tags, &skip, region, locale)?;
    let wanted = crate::select::Wanted::new(&mtags, &tags);
    let (mut bytes, mut files) = (0u64, 0usize);
    for e in &dl.entries {
        if wanted.accepts(|t| dl.entry_has_tag(e, t)) {
            bytes += e.size;
            files += 1;
        }
    }
    Ok(Offer { info, version: remote.version.versions_name.clone(), tags, bytes, files })
}

/// Free bytes on the filesystem holding `dir` (or its nearest existing parent).
pub fn free_space(dir: &Path) -> Option<u64> {
    let mut p = dir.to_path_buf();
    while !p.exists() {
        p = p.parent()?.to_path_buf();
    }
    let out = std::process::Command::new("df").args(["-Pk"]).arg(&p).output().ok()?;
    let line = String::from_utf8_lossy(&out.stdout).lines().nth(1)?.to_string();
    line.split_whitespace().nth(3)?.parse::<u64>().ok().map(|k| k * 1024)
}

fn render_row(game: &Game, remote: &Remote, tags: &[String], complete: bool) -> BuildInfoRow {
    BuildInfoRow {
        branch: game.region.to_lowercase(),
        active: true,
        build_key: if complete { remote.version.build_config.clone() } else { String::new() },
        cdn_key: if complete { remote.version.cdn_config.clone() } else { String::new() },
        install_key: Some(bnet_tact::hex_key(&remote.bc.install.0)),
        cdn_path: remote.cdn_entry.path.clone(),
        cdn_hosts: remote.cdn_entry.hosts.clone(),
        cdn_servers: remote.cdn_entry.servers.clone(),
        tags: tags.join(" "),
        version: remote.version.versions_name.clone(),
        key_ring: remote.version.key_ring.clone(),
        product: game.product.clone(),
    }
}

/// Where the game's CASC storage says it lives: the Wine path of the data directory.
fn storage_key_path(root: &Path) -> String {
    format!("z:{}/Data/data", root.display())
}

/// The config entry for a game installed by `install`: its executable and arguments come from the product's own configuration.
pub fn new_game(product: &str, root: &Path, region: &str, prefix: Option<std::path::PathBuf>, info: &ProductInfo, choice: crate::config::InstallChoice) -> Game {
    let program = crate::catalog::find(product).map(|e| e.program.to_string());
    let wow = product.starts_with("wow");
    Game {
        product: product.to_string(),
        root: root.to_path_buf(),
        region: region.to_string(),
        prefix,
        runtime: None,
        launcher: crate::config::Launcher::Proton,
        // WoW's flavor folders and arguments are handled by the launcher itself.
        launcher_login: wow,
        launch_key: if wow { None } else { program },
        exe: if wow { None } else { info.exe.clone() },
        args: if wow { vec![] } else { info.args.clone() },
        env: Default::default(),
        install: Some(choice),
        update_mode: None,
    }
}

/// Installs `game.product` into `game.root`, or finishes an install that was interrupted.
pub async fn install(game: &Game, locale: &str, skip_packages: &[String], opts: &Options, rep: Reporter<'_>) -> Result<()> {
    let existing = Install::open(&game.root).ok().and_then(|i| i.info.product(&game.product).cloned());
    if existing.as_ref().is_some_and(|r| !r.build_key.is_empty()) {
        bail!("{} is already installed in {}", game.product, game.root.display());
    }
    rep(Event::Log(format!("looking up {}", game.product)));
    let remote = fetch_remote(&game.region, &game.product).await?;
    let offer = offer(&remote, &game.region, locale, skip_packages).await?;
    // Warcraft III and StarCraft: Remastered name no folder.
    let name = if offer.info.dirname.is_empty() { crate::catalog::display_name(&game.product) } else { &offer.info.dirname };
    rep(Event::Log(format!("{name} {}: {} files, {:.1} GiB to download", offer.version, offer.files, offer.bytes as f64 / 1073741824.0)));
    if !opts.dry_run && let Some(free) = free_space(&game.root) && free < offer.bytes + offer.bytes / 20 {
        bail!("not enough space in {}: {:.1} GiB needed, {:.1} GiB free", game.root.display(), offer.bytes as f64 / 1073741824.0, free as f64 / 1073741824.0);
    }
    if opts.dry_run {
        return Ok(());
    }
    std::fs::create_dir_all(&game.root)?;
    let info_path = game.root.join(".build.info");
    let row = render_row(game, &remote, &offer.tags, false);
    std::fs::write(&info_path, BuildInfo { rows: vec![row] }.render())?;

    if offer.info.containerless {
        update::install_files(&game.root, &remote, &offer.tags, opts, rep).await?;
    } else {
        let data = game.root.join("Data").join("data");
        if !data.join("shmem").exists() {
            bnet_casc::Storage::create(&data, &storage_key_path(&game.root))?;
        }
        let inst = Install::open(&game.root)?;
        let forced = Options { force: true, ..opts.clone_shallow() };
        update::update(&inst, game, &forced, rep).await?;
        return Ok(());
    }
    // Containerless: no storage to commit; record the finished build.
    let row = render_row(game, &remote, &offer.tags, true);
    update::write_replace(&info_path, BuildInfo { rows: vec![row] }.render().as_bytes())?;
    rep(Event::Log(format!("installed {}", offer.version)));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags(v: &[(&str, u16)]) -> Vec<(String, u16)> {
        v.iter().map(|(n, k)| (n.to_string(), *k)).collect()
    }

    #[test]
    fn wow_style_tags_pick_windows_64_bit_region_locale_and_both_content_kinds() {
        let m = tags(&[("Windows", 1), ("OSX", 1), ("x86_32", 2), ("x86_64", 2), ("arm64", 2), ("Alternate", 0x4000), ("enUS", 3), ("deDE", 3), ("EU", 4), ("US", 4), ("speech", 5), ("text", 5)]);
        let t = choose_tags(&m, &["Windows".into()], &[], "eu", "enUS").unwrap();
        assert_eq!(t, ["Windows", "enUS", "EU", "x86_64", "speech", "text"]);
    }

    #[test]
    fn unknown_kinds_take_everything_and_optional_kinds_nothing() {
        let m = tags(&[("Windows", 1), ("base", 2), ("speech", 2), ("text", 2), ("hires", 3), ("lowres", 3), ("code", 0x4000), ("enUS", 5)]);
        let t = choose_tags(&m, &["Windows".into()], &[], "eu", "enUS").unwrap();
        assert_eq!(t, ["Windows", "enUS", "base", "speech", "text", "hires", "lowres"]);
        // Leaving a package out drops its tags from the choice.
        let t = choose_tags(&m, &["Windows".into()], &["hires".into()], "eu", "enUS").unwrap();
        assert_eq!(t, ["Windows", "enUS", "base", "speech", "text", "lowres"]);
    }

    #[test]
    fn product_tags_win_and_a_missing_locale_is_an_error() {
        let m = tags(&[("TPWin", 1), ("SPWin", 2), ("CN", 3), ("DevReg", 3), ("KR", 3), ("enUS", 4), ("deDE", 4)]);
        let t = choose_tags(&m, &["TPWin".into(), "SPWin".into(), "DevReg".into()], &[], "eu", "enUS").unwrap();
        assert_eq!(t, ["TPWin", "SPWin", "DevReg", "enUS"]);
        let e = choose_tags(&m, &[], &[], "eu", "frFR").unwrap_err().to_string();
        assert!(e.contains("frFR") && e.contains("enUS, deDE"), "{e}");
    }

    #[test]
    fn product_configuration_is_read() {
        let json = br#"{"all":{"config":{"form":{"game_dir":{"dirname":"Diablo III"}},"supported_locales":["enUS","deDE"],"update_method":"ngdp","opaque_complex_data":{"tags_config_uri":{"install_packages":[{"package_id":"d-base","required":true},{"package_id":"d-hd","default_checked":true,"tags":["hires"],"title_string":{"default":"High-Resolution Assets"}}]}}}},
            "platform":{"win":{"config":{"tags":["Windows"],"binaries":{"game":{"launch_arguments":["-launch"],"relative_path":"Diablo III.exe","relative_path_64":"x64/Diablo III64.exe"}}}}}}"#;
        let p = ProductInfo::parse(json).unwrap();
        assert_eq!((p.dirname.as_str(), p.exe.as_deref(), p.containerless), ("Diablo III", Some("x64/Diablo III64.exe"), false));
        assert_eq!(p.packages, vec![Package { id: "d-hd".into(), title: "High-Resolution Assets".into(), tags: vec!["hires".into()], default_checked: true }]);
        assert_eq!((p.locales, p.tags, p.args), (vec!["enUS".to_string(), "deDE".into()], vec!["Windows".to_string()], vec!["-launch".to_string()]));
    }
}

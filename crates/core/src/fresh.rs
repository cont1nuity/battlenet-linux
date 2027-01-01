//! Installing a game from nothing: read the product's own configuration, pick tags, create the storage
//! and `.build.info`, then run the normal update.
use crate::config::Game;
use crate::install::Install;
use crate::select::Wanted;
use crate::update::{self, Event, Options, Reporter, fetch_manifest};
use anyhow::{Context, Result, bail};
use bnet_ngdp::buildinfo::{BuildInfo, BuildInfoRow, tag_groups};
use bnet_ngdp::cdn::CdnClient;
use bnet_ngdp::patch::{CdnEntry, PatchClient, VersionEntry};
use bnet_tact::blte::KeyRing;
use bnet_tact::config::{BuildConfig, CdnConfig};
use bnet_tact::download::DownloadManifest;
use std::collections::HashMap;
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
    pub keys: KeyRing,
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
    let keys = update::fetch_keys(&cdn, &version).await;
    Ok(Remote { version, cdn_entry, cdn, bc_text, cc_text, bc, cc, keys })
}

async fn download_manifest(r: &Remote, storage: Option<&bnet_casc::Storage>) -> Result<DownloadManifest> {
    let key = r.bc.download.1.context("build config has no download ekey")?;
    Ok(DownloadManifest::parse(&fetch_manifest(&r.cdn, &key, &r.keys, storage).await?)?)
}

/// What the product's own configuration says about installing it on Windows.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProductInfo {
    /// Folder name the app would create, e.g. "Diablo IV".
    pub dirname: String,
    /// Folder of the game's storage inside the install folder: "Data", "SC2Data", "data/casc", ...
    pub storage: String,
    /// Folder inside the install folder that holds this version's own files (`_retail_`), for games that share one install.
    pub subfolder: Option<String>,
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
    /// The tags of the packages that may not be left out.
    pub required: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Package {
    pub id: String,
    pub title: String,
    pub tags: Vec<String>,
    pub default_checked: bool,
}

impl ProductInfo {
    /// The name of the game's own folder. Warcraft III and StarCraft: Remastered name none.
    pub fn folder<'a>(&'a self, product: &'a str) -> &'a str {
        if self.dirname.is_empty() { crate::catalog::display_name(product) } else { &self.dirname }
    }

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
        let listed = all["opaque_complex_data"]["tags_config_uri"]["install_packages"].as_array().map(Vec::as_slice).unwrap_or_default();
        let (required, optional): (Vec<_>, Vec<_>) = listed.iter().partition(|p| p["required"].as_bool() == Some(true));
        Ok(ProductInfo {
            dirname: all["form"]["game_dir"]["dirname"].as_str().unwrap_or_default().to_string(),
            storage: all["data_dir"].as_str().map(|d| d.trim_end_matches('/')).filter(|d| d.split('/').all(is_folder_name)).unwrap_or("Data").to_string(),
            subfolder: all["shared_container_default_subfolder"].as_str().filter(|s| is_folder_name(s)).map(String::from),
            locales,
            tags: strings(&win["tags"]),
            exe,
            args: strings(&game["launch_arguments"]),
            containerless: all["update_method"].as_str().is_some_and(|m| m.contains("containerless")),
            required: required.iter().flat_map(|p| strings(&p["tags"])).collect(),
            packages: optional
                .into_iter()
                .filter(|p| !strings(&p["tags"]).is_empty())
                .map(|p| Package {
                    id: p["package_id"].as_str().unwrap_or_default().to_string(),
                    title: p["title_string"]["default"].as_str().unwrap_or_default().to_string(),
                    tags: strings(&p["tags"]),
                    default_checked: p["default_checked"].as_bool().unwrap_or(false),
                })
                .collect(),
        })
    }
}

/// The game's configuration, with the languages it really comes in, and the tags of its files. Fails for a game whose
/// files this launcher cannot install.
pub async fn installable(r: &Remote) -> Result<(ProductInfo, Vec<(String, u16)>)> {
    let man = update::install_manifest(&r.cdn, &r.bc, &r.keys).await?;
    let tags: Vec<_> = man.tags.into_iter().map(|t| (t.name, t.kind)).collect();
    let mut info = product_info(r).await?;
    info.locales = offered_locales(info.locales, &tags);
    Ok((info, tags))
}

/// The languages of the configuration that the files have too, or those of the files if it names none of them. Warcraft
/// Rumble lists enGB without having it, Cyberpunk 2077 lists nothing.
pub(crate) fn offered_locales(mut listed: Vec<String>, manifest: &[(String, u16)]) -> Vec<String> {
    let has: Vec<&String> = manifest.iter().map(|(t, _)| t).filter(|t| is_locale(t)).collect();
    if !has.is_empty() {
        listed.retain(|l| has.contains(&l));
        if listed.is_empty() {
            listed = has.into_iter().cloned().collect();
        }
    }
    listed
}

pub async fn product_info(r: &Remote) -> Result<ProductInfo> {
    fetch_info(&r.cdn, &r.cdn_entry, &r.version).await
}

pub(crate) async fn fetch_info(cdn: &CdnClient, entry: &CdnEntry, version: &VersionEntry) -> Result<ProductInfo> {
    let hash = version.product_config.as_deref().context("the patch server lists no product configuration")?;
    ProductInfo::parse(&cdn.fetch_product_config(&entry.config_path, hash).await?)
}

/// One plain folder name: it is joined to the install folder and must not lead out of it.
fn is_folder_name(s: &str) -> bool {
    !s.contains('\\') && matches!(Path::new(s).components().collect::<Vec<_>>()[..], [std::path::Component::Normal(c)] if c == s)
}

pub(crate) fn is_locale(t: &str) -> bool {
    let b = t.as_bytes();
    b.len() == 4 && b[..2].iter().all(u8::is_ascii_lowercase) && b[2..].iter().all(u8::is_ascii_uppercase)
}

/// The language to use of the `available` ones: the system's or the closest to it, else English.
pub fn default_locale(available: &[String]) -> String {
    let system = ["LC_ALL", "LC_MESSAGES", "LANG"].iter().find_map(|v| std::env::var(v).ok().filter(|s| !s.is_empty())).unwrap_or_default();
    closest_locale(available, &system)
}

/// `system` is written as in `LANG` ("en_GB.UTF-8"). The closest is the same language of another country.
fn closest_locale(available: &[String], system: &str) -> String {
    let own = system.split(['.', '@']).next().unwrap_or_default().replace('_', "");
    let language = own.get(..2).unwrap_or("en");
    let find = |f: &dyn Fn(&str) -> bool| available.iter().find(|l| f(l));
    find(&|l| l == own).or_else(|| find(&|l| l.starts_with(language))).or_else(|| find(&|l| l == "enUS")).or(available.first()).cloned().unwrap_or_else(|| "enUS".into())
}

/// A copy of a tag group for the `kind` ("text" or "speech") of another language.
pub(crate) fn in_language(group: &str, locale: &str, kind: &str) -> String {
    let keep = |t: &&str| !is_locale(t.trim_end_matches('?')) && !["text", "speech"].contains(&t.trim_end_matches('?'));
    group.split_whitespace().filter(keep).chain([locale, kind]).collect::<Vec<_>>().join(" ")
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

/// Whether another language can be spoken than written.
pub fn has_own_speech(manifest: &[(String, u16)], locales: &[String]) -> bool {
    locales.len() > 1 && manifest.iter().any(|(t, _)| t == "speech")
}

/// One group of tags, or two when another language is spoken than written.
fn install_tags(tags: Vec<String>, locale: &str, speech: Option<&str>) -> String {
    let all = tags.join(" ");
    match speech.filter(|s| *s != locale && tags.iter().any(|t| t == "speech")) {
        Some(s) => format!("{}:{}", in_language(&all, locale, "text"), in_language(&all, s, "speech")),
        None => all,
    }
}

/// Fails when leaving out `skip_packages` leaves nothing of a kind of content: `.build.info` cannot say "none of it",
/// and a kind it does not name is downloaded whole.
pub fn check_choice(manifest: &[(String, u16)], packages: &[Package], skip_packages: &[String]) -> Result<()> {
    let left_out = |tag: &String| packages.iter().any(|p| skip_packages.contains(&p.id) && p.tags.contains(tag));
    let gone = |kind: u16| kind & crate::select::OPTIONAL_KIND == 0 && manifest.iter().filter(|(_, k)| *k == kind).all(|(t, _)| left_out(t));
    if manifest.iter().any(|(_, k)| gone(*k)) {
        bail!("choose at least one part of the game");
    }
    Ok(())
}

/// The packages to leave out when nobody chose: those the game does not tick itself.
pub fn default_skip(packages: &[Package]) -> Vec<String> {
    packages.iter().filter(|p| !p.default_checked).map(|p| p.id.clone()).collect()
}

/// The `.build.info` tags of an install without the packages of `skip_packages` (by id).
pub fn pick_tags(manifest: &[(String, u16)], info: &ProductInfo, region: &str, locale: &str, speech: Option<&str>, skip_packages: &[String]) -> Result<String> {
    check_choice(manifest, &info.packages, skip_packages)?;
    let (skipped, ticked): (Vec<&Package>, Vec<&Package>) = info.packages.iter().partition(|p| skip_packages.contains(&p.id));
    let skip: Vec<String> = skipped.iter().flat_map(|p| p.tags.clone()).collect();
    let mut tags = choose_tags(manifest, &info.tags, &skip, region, locale)?;
    let optional = |t: &&String| manifest.iter().any(|(n, k)| n == *t && k & crate::select::OPTIONAL_KIND != 0);
    tags.extend(info.required.iter().chain(ticked.iter().flat_map(|p| &p.tags)).filter(optional).cloned());
    Ok(install_tags(tags, locale, speech))
}

/// How large the files of a game are, by their tags.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct FileSizes {
    pub tags: Vec<(String, u16)>,
    /// For every set of tags some file has: the bytes of its files, and of those not on the disk yet.
    pub sizes: Vec<(Vec<bool>, (u64, u64))>,
}

impl FileSizes {
    /// `root` is the install folder, if there is one yet, and `installed` the `.build.info` tags it has of the game.
    pub async fn fetch(r: &Remote, info: &ProductInfo, root: Option<&Path>, installed: Option<&str>) -> Result<Self> {
        let data = root.map(|r| r.join(&info.storage).join("data")).filter(|d| d.join("shmem").is_file());
        let mut sizes: HashMap<Vec<bool>, (u64, u64)> = HashMap::new();
        let mut add = |tags: Vec<bool>, size: u64, there: bool| {
            let s = sizes.entry(tags).or_default();
            s.0 += size;
            s.1 += if there { 0 } else { size };
        };
        let named = |tags: &[bnet_tact::download::Tag]| tags.iter().map(|t| (t.name.clone(), t.kind)).collect::<Vec<_>>();
        let tags;
        if info.containerless && data.is_none() {
            let man = update::install_manifest(&r.cdn, &r.bc, &r.keys).await?;
            tags = named(&man.tags);
            let now = installed.map(|i| Wanted::new(&tags, &tag_groups(i)));
            for e in &man.entries {
                // shortcut: files a newer version changes are not counted, hash them if the size shown is too far off
                let there = match &now {
                    Some(n) => n.accepts(|t| man.entry_has_tag(e, t)),
                    None => root.is_some_and(|r| has_file(r, &e.name, e.size)),
                };
                add(man.tags_of(e), e.size, there);
            }
        } else {
            let storage = data.map(|d| bnet_casc::Storage::open(&d)).transpose()?;
            let dl = download_manifest(r, storage.as_ref()).await?;
            tags = named(&dl.tags);
            for e in &dl.entries {
                add(dl.tags_of(e), e.size, storage.as_ref().is_some_and(|s| s.contains(&e.ekey)));
            }
        }
        Ok(FileSizes { tags, sizes: sizes.into_iter().collect() })
    }

    /// Bytes of all files that the `.build.info` tags `tags` install, and of those that are not on the disk yet.
    pub fn size(&self, tags: &str) -> (u64, u64) {
        let wanted = Wanted::new(&self.tags, &tag_groups(tags));
        let has = |set: &[bool], tag: &str| self.tags.iter().position(|(n, _)| n == tag).is_some_and(|i| set[i]);
        self.sizes.iter().filter(|(set, _)| wanted.accepts(|t| has(set, t))).fold((0, 0), |sum, (_, s)| (sum.0 + s.0, sum.1 + s.1))
    }
}

/// Whether an interrupted install has this file already, by its size: the install itself checks the content.
fn has_file(root: &Path, name: &str, size: u64) -> bool {
    std::fs::metadata(update::resolve_case(root, name)).is_ok_and(|m| m.is_file() && m.len() == size)
}

/// Free space that a download of `bytes` asks for: a little more, for the storage's own index and the like.
pub fn space_needed(bytes: u64) -> u64 {
    bytes + bytes / 20
}

/// What an install would fetch.
pub struct Offer {
    pub info: ProductInfo,
    pub version: String,
    /// As in `.build.info`.
    pub tags: String,
    /// Of the files that are not in the install folder yet.
    pub bytes: u64,
}

/// `root` is the install folder, `skip_packages` are ids of optional packages left out, if someone chose. Else it
/// goes by the tags `before` of what was installed there, languages included.
pub async fn offer(remote: &Remote, root: Option<&Path>, region: &str, locale: &str, speech: Option<&str>, skip_packages: Option<&[String]>, before: Option<&str>) -> Result<Offer> {
    let info = product_info(remote).await?;
    let files = FileSizes::fetch(remote, &info, root, None).await?;
    let tags = match (skip_packages, before) {
        (Some(chosen), _) => pick_tags(&files.tags, &info, region, locale, speech, chosen)?,
        (None, Some(tags)) => in_region(tags, &files.tags, region),
        (None, None) => {
            // The language comes from another version in the folder or from the system: this one may not have it.
            let offered = offered_locales(info.locales.clone(), &files.tags);
            let (locale, speech) = (&one_of(&offered, locale), speech.map(|s| one_of(&offered, s)));
            let skip = default_skip(&info.packages);
            // This happens outside the install dialog, which is the place to choose.
            check_choice(&files.tags, &info.packages, &skip).map_err(|e| anyhow::anyhow!("{e}: remove it from the launcher and install it again from there"))?;
            pick_tags(&files.tags, &info, region, locale, speech.as_deref(), &skip)?
        }
    };
    let (_, bytes) = files.size(&tags);
    Ok(Offer { info, version: remote.version.versions_name.clone(), tags, bytes })
}

fn one_of(offered: &[String], locale: &str) -> String {
    if offered.is_empty() || offered.iter().any(|l| l == locale) { locale.to_string() } else { default_locale(offered) }
}

/// The remembered `tags` for `region`: another one may have been set since.
pub(crate) fn in_region(tags: &str, manifest: &[(String, u16)], region: &str) -> String {
    let (upper, separator) = (region.to_uppercase(), [' ', ':', '?']);
    let kind = |tag: &str| manifest.iter().find(|(t, _)| t == tag).map(|(_, k)| k);
    let Some(regions) = kind(&upper) else { return tags.to_string() };
    let word = |w: &str| {
        let name = w.trim_end_matches(separator);
        if kind(name) == Some(regions) { w.replacen(name, &upper, 1) } else { w.to_string() }
    };
    tags.split_inclusive(separator).map(word).collect()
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

pub(crate) fn render_row(game: &Game, remote: &Remote, tags: &str, complete: bool) -> BuildInfoRow {
    BuildInfoRow {
        branch: game.region.to_lowercase(),
        active: true,
        build_key: if complete { remote.version.build_config.clone() } else { String::new() },
        cdn_key: if complete { remote.version.cdn_config.clone() } else { String::new() },
        install_key: Some(bnet_tact::hex_key(&remote.bc.install.0)),
        cdn_path: remote.cdn_entry.path.clone(),
        cdn_hosts: remote.cdn_entry.hosts.clone(),
        cdn_servers: remote.cdn_entry.servers.clone(),
        tags: tags.to_string(),
        version: remote.version.versions_name.clone(),
        key_ring: remote.version.key_ring.clone(),
        product: game.product.clone(),
    }
}

/// Where the game's CASC storage says it lives: the Wine path of the data directory.
fn storage_key_path(root: &Path, storage: &str) -> String {
    // A folder typed as `/games/x/` must not end up as `/games/x//Data`.
    let root: std::path::PathBuf = root.components().collect();
    format!("z:{}/{storage}/data", root.display())
}

/// Where the game goes when the user picked `dir`: into a folder of its own there, unless that is the game's already or not there yet. Deleting
/// the game deletes its whole folder.
pub fn install_root(dir: &Path, product: &str, info: &ProductInfo) -> std::path::PathBuf {
    let (name, family) = (info.folder(product), crate::catalog::family_id(product));
    // By its name too: the player's own files of a deleted game are kept there.
    let its_own = || dir.file_name().is_some_and(|n| n.eq_ignore_ascii_case(name));
    let installed = || Install::open(dir).is_ok_and(|i| i.info.rows.iter().map(|r| &r.product).chain(&i.unlisted()).any(|p| crate::catalog::family_id(p) == family));
    if !dir.exists() || its_own() || installed() { dir.to_path_buf() } else { dir.join(name) }
}

/// The config entry for a game installed by `install`: its executable and arguments come from the product's own configuration.
pub fn new_game(product: &str, root: &Path, region: &str, prefix: Option<std::path::PathBuf>, info: &ProductInfo, choice: crate::config::InstallChoice) -> Game {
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
        launch_key: None,
        exe: if wow { None } else { info.exe.clone() },
        args: if wow { vec![] } else { info.args.clone() },
        env: Default::default(),
        update_mode: None,
        locale: Some(choice.locale.clone()),
        speech: choice.speech.clone().or(Some(choice.locale.clone())),
        install: Some(choice),
        modify: None,
        installed_tags: None,
    }
}

/// Takes unfinished installs out of the `.build.info` of `root` when another version there is finished: with a build key
/// missing in any row, WoW rejects the whole file and none of its versions starts.
pub(crate) fn drop_unfinished(root: &Path) -> Result<()> {
    let path = root.join(".build.info");
    let mut info = crate::install::read_build_info(root)?;
    let all = info.rows.len();
    info.rows.retain(|r| !r.build_key.is_empty());
    if (1..all).contains(&info.rows.len()) {
        let _ = std::fs::copy(&path, root.join("Data").join(".build.info.bnr-bak"));
        update::write_replace(&path, info.render().as_bytes())?;
    }
    Ok(())
}

/// Puts `row` into the `.build.info` of `root`. The other versions installed there keep theirs, and a file that cannot
/// be read is an error, not something to replace.
fn put_row(root: &Path, storage: &str, row: BuildInfoRow) -> Result<()> {
    let path = root.join(".build.info");
    let mut info = if path.try_exists()? { crate::install::read_build_info(root)? } else { BuildInfo::default() };
    match info.rows.iter_mut().find(|r| r.product == row.product) {
        Some(r) => *r = row,
        None => info.rows.push(row),
    }
    let _ = std::fs::copy(&path, root.join(storage).join(".build.info.bnr-bak"));
    update::write_replace(&path, info.render().as_bytes())?;
    Ok(())
}

/// The install in `root` with `row` for the version that is now installed. The file lists it only when no other version is
/// there: those are played meanwhile.
fn begin(root: &Path, storage: &str, row: BuildInfoRow) -> Result<Install> {
    if !Install::open(root).is_ok_and(|i| i.info.rows.iter().any(|r| !r.build_key.is_empty())) {
        put_row(root, storage, row)?;
        return Install::open(root);
    }
    drop_unfinished(root)?;
    let mut inst = Install::open(root)?;
    inst.info.rows.push(row);
    Ok(inst)
}

/// Whether `name` in a version's folder is the user's: settings, addons, fonts or screenshots. Addon managers and copies
/// from Windows write them in any case.
pub fn personal(name: &str) -> bool {
    ["WTF", "Interface", "Fonts", "Screenshots"].iter().any(|d| d.eq_ignore_ascii_case(name))
}

/// `dir` is what a deleted version left: whatever else gets there is from the new install.
fn only_personal(dir: &Path) -> bool {
    !dir.is_symlink() && std::fs::read_dir(dir).is_ok_and(|mut d| d.all(|e| e.is_ok_and(|e| personal(&e.file_name().to_string_lossy()))))
}

/// Makes the folder of this version and marks it as the product's, which is how its files find their place.
fn make_version_folder(inst: &Install, product: &str, subfolder: &str) -> Result<()> {
    if inst.game_dir(product).is_some() {
        return Ok(());
    }
    let dir = inst.root.join(subfolder);
    let mark = dir.join(".flavor.info");
    if mark.try_exists()? {
        bail!("{} belongs to another version of the game", dir.display());
    }
    std::fs::create_dir_all(&dir)?;
    std::fs::write(mark, format!("Product Flavor!STRING:0\n{product}\n"))?;
    Ok(())
}

/// Installs `game.product` into `game.root`, or finishes an install that was interrupted.
pub async fn install(game: &Game, choice: &crate::config::InstallChoice, opts: &Options, rep: Reporter<'_>) -> Result<()> {
    let there = Install::open(&game.root).ok();
    if there.as_ref().and_then(|i| i.info.product(&game.product)).is_some_and(|r| !r.build_key.is_empty()) {
        bail!("{} is already installed in {}", game.product, game.root.display());
    }
    rep(Event::Log(format!("looking up {}", game.product)));
    let remote = fetch_remote(&game.region, &game.product).await?;
    let before = there.map_or_else(|| game.installed_tags.clone(), |i| i.tags_of(game));
    let offer = offer(&remote, Some(&game.root), &game.region, &choice.locale, choice.speech.as_deref(), choice.skip.as_deref(), before.as_deref()).await?;
    let name = offer.info.folder(&game.product);
    rep(Event::Log(format!("{name} {}: {:.1} GiB to download", offer.version, offer.bytes as f64 / 1073741824.0)));
    let needed = space_needed(offer.bytes);
    if !opts.dry_run && let Some(free) = free_space(&game.root) && free < needed {
        bail!("not enough space in {}: {:.1} GiB needed, {:.1} GiB free", game.root.display(), needed as f64 / 1073741824.0, free as f64 / 1073741824.0);
    }
    if opts.dry_run {
        return Ok(());
    }
    update::check_cancel(opts)?;
    std::fs::create_dir_all(&game.root)?;
    let lock = update::lock_folder(&game.root)?;
    let storage = (!offer.info.containerless).then_some(offer.info.storage.as_str());
    let made = [Some(".build.info"), storage, offer.info.subfolder.as_deref()].into_iter().flatten().map(|n| game.root.join(n)).collect::<Vec<_>>();
    update::report_new(&game.root, made.iter(), rep);
    if let Some(sub) = offer.info.subfolder.as_ref().filter(|s| only_personal(&game.root.join(s))) {
        rep(Event::New(vec![sub.clone()]));
    }
    let inst = begin(&game.root, &offer.info.storage, render_row(game, &remote, &offer.tags, false))?;

    if offer.info.containerless {
        update::install_files(&game.root, &remote, &tag_groups(&offer.tags), opts, rep).await?;
    } else {
        let data = game.root.join(&offer.info.storage).join("data");
        if !data.join("shmem").exists() {
            bnet_casc::Storage::create(&data, &storage_key_path(&game.root, &offer.info.storage))?;
        }
        if let Some(sub) = &offer.info.subfolder {
            make_version_folder(&inst, &game.product, sub)?;
        }
        let forced = Options { force: true, ..opts.clone_shallow() };
        // The update takes it itself.
        drop(lock);
        update::update(&inst, game, &forced, rep).await?;
        return Ok(());
    }
    // Not after a cancel, which may delete the files. Containerless: no storage to commit; record the finished build.
    update::check_cancel(opts)?;
    put_row(&game.root, &offer.info.storage, render_row(game, &remote, &offer.tags, true))?;
    rep(Event::Log(format!("installed {}", offer.version)));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_version_folder_with_only_settings_is_what_a_deleted_one_left() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("_ptr_");
        assert!(!only_personal(&dir), "not there, so it is reported as new anyway");
        std::fs::create_dir_all(dir.join("wtf")).unwrap();
        std::fs::create_dir_all(dir.join("Interface")).unwrap();
        std::fs::create_dir_all(dir.join("Fonts")).unwrap();
        assert!(only_personal(&dir));
        std::os::unix::fs::symlink(&dir, d.path().join("link")).unwrap();
        assert!(!only_personal(&d.path().join("link")));
        std::fs::write(dir.join("notes.txt"), "x").unwrap();
        assert!(!only_personal(&dir));
    }

    fn tags(v: &[(&str, u16)]) -> Vec<(String, u16)> {
        v.iter().map(|(n, k)| (n.to_string(), *k)).collect()
    }

    #[test]
    fn the_language_is_the_systems_or_the_closest_to_it() {
        let pick = |available: &[&str], system: &str| closest_locale(&available.iter().map(|l| l.to_string()).collect::<Vec<_>>(), system);
        assert_eq!(pick(&["deDE", "enUS"], "en_GB.UTF-8"), "enUS", "the same language, not the first one");
        assert_eq!(pick(&["deDE", "enUS", "enGB"], "en_GB.UTF-8"), "enGB");
        assert_eq!(pick(&["enUS", "deDE"], "de_AT@euro"), "deDE");
        assert_eq!(pick(&["deDE", "enUS"], "nl_NL.UTF-8"), "enUS", "none is close");
        assert_eq!(pick(&["deDE", "enUS"], "C"), "enUS");
        assert_eq!(pick(&["deDE", "frFR"], ""), "deDE", "no English either");
        assert_eq!(pick(&[], "de_DE.UTF-8"), "enUS");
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
    fn only_languages_the_files_have_are_offered() {
        let offered = |listed: &[&str], files: &[(&str, u16)]| offered_locales(listed.iter().map(|l| l.to_string()).collect(), &tags(files)).join(" ");
        assert_eq!(offered(&["enUS", "enGB", "deDE"], &[("Win64", 1), ("deDE", 3), ("enUS", 3)]), "enUS deDE");
        assert_eq!(offered(&[], &[("Windows", 1), ("deDE", 2), ("plPL", 2)]), "deDE plPL");
        assert_eq!(offered(&["enUS", "deDE"], &[("Windows", 1)]), "enUS deDE", "the files do not say");
    }

    #[test]
    fn a_language_a_version_does_not_have_gives_way_to_one_it_has() {
        let offered = ["deDE", "enUS"].map(String::from);
        assert_eq!(one_of(&offered, "deDE"), "deDE");
        assert!(offered.contains(&one_of(&offered, "itIT")), "Retail beside it may be Italian");
        assert_eq!(one_of(&[], "itIT"), "itIT", "nothing tells what it has");
    }

    #[test]
    fn remembered_tags_follow_the_region() {
        let files = tags(&[("EU", 5), ("US", 5), ("enUS", 3), ("HighRes", 6)]);
        let kept = "Windows EU? enUS speech?:Windows EU enUS text? HighRes";
        assert_eq!(in_region(kept, &files, "us"), "Windows US? enUS speech?:Windows US enUS text? HighRes");
        assert_eq!((in_region(kept, &files, "eu").as_str(), in_region(kept, &files, "tw").as_str()), (kept, kept));
    }

    #[test]
    fn a_ticked_optional_package_is_installed() {
        let m = tags(&[("Windows", 1), ("enUS", 3), ("HighRes", 0x4000), ("Alternate", 0x4000)]);
        let info = ProductInfo { tags: vec!["Windows".into()], packages: vec![Package { id: "hd".into(), title: String::new(), tags: vec!["HighRes".into()], default_checked: false }], ..Default::default() };
        assert_eq!(pick_tags(&m, &info, "eu", "enUS", None, &[]).unwrap(), "Windows enUS HighRes");
        assert_eq!(pick_tags(&m, &info, "eu", "enUS", None, &["hd".into()]).unwrap(), "Windows enUS");
        assert_eq!(default_skip(&info.packages), ["hd"], "58 GB nobody asked for");
        let info = ProductInfo { required: vec!["Alternate".into()], ..info };
        assert_eq!(pick_tags(&m, &info, "eu", "enUS", None, &["hd".into()]).unwrap(), "Windows enUS Alternate", "not left out with it");
    }

    #[test]
    fn a_game_of_parts_needs_one_of_them() {
        // Black Ops Cold War: the packages are all there is, and none is ticked by default.
        let m = tags(&[("Windows", 1), ("enUS", 3), ("cp", 4), ("mp", 4)]);
        let part = |t: &str| Package { id: format!("zeus-{t}"), title: String::new(), tags: vec![t.into()], default_checked: false };
        let info = ProductInfo { tags: vec!["Windows".into()], packages: vec![part("cp"), part("mp")], ..Default::default() };
        assert!(pick_tags(&m, &info, "eu", "enUS", None, &["zeus-cp".into(), "zeus-mp".into()]).is_err());
        assert_eq!(pick_tags(&m, &info, "eu", "enUS", None, &["zeus-cp".into()]).unwrap(), "Windows enUS mp");
        assert!(pick_tags(&m, &info, "eu", "enUS", None, &default_skip(&info.packages)).is_err(), "nothing is chosen, so it asks and does not take all");
    }

    #[test]
    fn a_spoken_language_of_its_own_makes_two_groups() {
        let tags = || ["Windows", "enUS", "EU", "speech", "text"].map(String::from).to_vec();
        assert_eq!(install_tags(tags(), "enUS", Some("enUS")), "Windows enUS EU speech text");
        assert_eq!(install_tags(tags(), "enUS", Some("deDE")), "Windows EU enUS text:Windows EU deDE speech");
    }

    #[test]
    fn product_tags_win_and_a_missing_locale_is_an_error() {
        let m = tags(&[("TPWin", 1), ("SPWin", 2), ("CN", 3), ("DevReg", 3), ("KR", 3), ("enUS", 4), ("deDE", 4)]);
        let t = choose_tags(&m, &["TPWin".into(), "SPWin".into(), "DevReg".into()], &[], "eu", "enUS").unwrap();
        assert_eq!(t, ["TPWin", "SPWin", "DevReg", "enUS"]);
        let e = choose_tags(&m, &[], &[], "eu", "frFR").unwrap_err().to_string();
        assert!(e.contains("frFR") && e.contains("enUS, deDE"), "{e}");
    }

    fn row(product: &str, build: &str) -> BuildInfoRow {
        BuildInfoRow { branch: "eu".into(), active: true, build_key: build.into(), cdn_key: "cdn".into(), install_key: None, cdn_path: "tpr/wow".into(), cdn_hosts: vec!["h".into()], cdn_servers: vec![], tags: "Windows enUS".into(), version: "1.0".into(), key_ring: None, product: product.into() }
    }

    #[test]
    fn installing_a_version_keeps_the_others_in_the_folder() {
        let d = tempfile::tempdir().unwrap();
        // A copy of the storage beside the real one stays as it is.
        for folder in ["Data", "Data_old/data", "Backup/Data/data"] {
            std::fs::create_dir_all(d.path().join(folder)).unwrap();
        }
        std::fs::write(d.path().join("Data_old/data/shmem"), "").unwrap();
        std::fs::write(d.path().join("Backup/Data/data/shmem"), "").unwrap();
        let builds = || Install::open(d.path()).unwrap().info.rows.into_iter().map(|r| (r.product, r.build_key)).collect::<Vec<_>>();
        let pair = |p: &str, b: &str| (p.to_string(), b.to_string());
        for r in [row("wow", "aa"), row("wowt", "bb")] {
            put_row(d.path(), "Data", r).unwrap();
        }
        // Started, interrupted and started again: still one row of its own.
        put_row(d.path(), "Data", row("wowf", "")).unwrap();
        put_row(d.path(), "Data", row("wowf", "")).unwrap();
        assert_eq!(builds(), [pair("wow", "aa"), pair("wowt", "bb"), pair("wowf", "")]);
        put_row(d.path(), "Data", row("wowf", "cc")).unwrap();
        assert_eq!(builds(), [pair("wow", "aa"), pair("wowt", "bb"), pair("wowf", "cc")]);
        let backup = |folder: &str| d.path().join(folder).join(".build.info.bnr-bak").exists();
        assert_eq!([backup("Data"), backup("Data_old"), backup("Backup/Data")], [true, false, false]);
    }

    #[test]
    fn an_install_is_listed_when_it_is_done_unless_it_is_alone() {
        let d = tempfile::tempdir().unwrap();
        let again = BuildInfoRow { tags: "Windows deDE".into(), ..row("wowt", "") };
        let listed = || crate::install::read_build_info(d.path()).unwrap().rows;
        for r in [row("wowt", ""), again.clone()] {
            assert_eq!(begin(d.path(), "Data", r.clone()).unwrap().info.rows, [r]);
        }
        assert_eq!(listed(), std::slice::from_ref(&again), "alone");
        // Beside another one the file does not change, and an older start of its own is gone.
        put_row(d.path(), "Data", row("wow", "aa")).unwrap();
        for _ in 0..2 {
            assert_eq!(begin(d.path(), "Data", again.clone()).unwrap().info.rows, [row("wow", "aa"), again.clone()]);
            assert_eq!(listed(), [row("wow", "aa")]);
        }
    }

    #[test]
    fn an_unfinished_install_is_not_listed_beside_a_finished_version() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join(".build.info");
        let after = |rows: &[BuildInfoRow]| {
            std::fs::write(&path, BuildInfo { rows: rows.to_vec() }.render()).unwrap();
            drop_unfinished(d.path()).unwrap();
            crate::install::read_build_info(d.path()).unwrap().rows
        };
        let (wow, wowt, wowf) = (row("wow", "aa"), row("wowt", ""), row("wowf", ""));
        assert_eq!(after(&[wowt.clone(), wow.clone(), wowf.clone()]), [wow]);
        assert_eq!(after(&[wowt.clone(), wowf.clone()]), [wowt, wowf], "no other version to protect");
        // Nothing to take out: the columns only the official launcher fills stay.
        let theirs = BuildInfo { rows: vec![row("wow", "aa")] }.render().replace("||1.0|", "|today|1.0|");
        assert!(theirs.contains("today"));
        std::fs::write(&path, &theirs).unwrap();
        drop_unfinished(d.path()).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), theirs);
    }

    #[test]
    fn an_unreadable_build_info_is_not_replaced() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join(".build.info");
        std::fs::write(&path, "damaged").unwrap();
        assert!(put_row(d.path(), "Data", row("wow", "aa")).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "damaged");
    }

    #[test]
    fn a_folder_with_other_things_in_it_does_not_become_the_games() {
        let d = tempfile::tempdir().unwrap();
        let info = ProductInfo { dirname: "World of Warcraft".into(), ..Default::default() };
        let root = |dir: &Path| install_root(dir, "wow_classic", &info);
        let (games, own, wow) = (d.path().join("Games"), d.path().join("Games/World of Warcraft"), d.path().join("Games/w"));
        assert_eq!(root(&games), games, "nothing is there");
        std::fs::create_dir(&games).unwrap();
        assert_eq!(root(&games), own, "empty: the next game may come here too");
        std::fs::create_dir_all(own.join("_retail_/WTF")).unwrap();
        assert_eq!((root(&games), root(&own)), (own.clone(), own));
        // Next to another version of it, but not in another game's folder.
        std::fs::create_dir(&wow).unwrap();
        for (product, expected) in [("wow", wow.clone()), ("fenris", wow.join("World of Warcraft"))] {
            let _ = std::fs::remove_file(wow.join(".build.info"));
            put_row(&wow, "Data", row(product, "")).unwrap();
            assert_eq!(root(&wow), expected, "{product}");
        }
    }

    #[test]
    fn each_version_gets_its_own_folder() {
        let d = tempfile::tempdir().unwrap();
        let inst = Install { root: d.path().into(), info: BuildInfo::default() };
        make_version_folder(&inst, "wow", "_retail_").unwrap();
        make_version_folder(&inst, "wowf", "_forever_").unwrap();
        make_version_folder(&inst, "wow", "_retail_").unwrap();
        assert_eq!((inst.play_dir("wow"), inst.play_dir("wowf")), (d.path().join("_retail_"), d.path().join("_forever_")));
        assert!(make_version_folder(&inst, "wowt", "_retail_").is_err(), "that folder is another version's");
        assert_eq!(inst.play_dir("wow"), d.path().join("_retail_"));
    }

    #[test]
    fn the_storage_folder_follows_the_configuration() {
        for root in ["/games/x", "/games/x/", "/games//x"] {
            assert_eq!(storage_key_path(Path::new(root), "SC2Data"), "z:/games/x/SC2Data/data");
        }
        let storage = |d: &str| ProductInfo::parse(serde_json::json!({"all": {"config": {"data_dir": d}}}).to_string().as_bytes()).unwrap().storage;
        assert_eq!([storage("data/casc/"), storage("SC2Data/"), storage("Data/")], ["data/casc", "SC2Data", "Data"]);
        assert_eq!([storage(""), storage("/"), storage("../x"), storage("/etc"), storage("a//b")], ["Data"; 5], "never outside the install");
    }

    /// Asks Blizzard how every game of the catalog is laid out and lists what this launcher would get wrong:
    /// `cargo test -p bnet-client every_catalog_game -- --ignored --nocapture`
    #[tokio::test]
    #[ignore = "asks Blizzard's servers"]
    async fn every_catalog_game_has_a_layout_this_launcher_knows() {
        let (mut wrong, mut unknown) = (vec![], vec![]);
        println!("{:<20} {:<10} {:<20} {:<14} executable", "product", "storage", "version folder", "containerless");
        for e in crate::catalog::CATALOG {
            let checked = async {
                let mut remote = fetch_remote("us", e.product).await;
                if remote.is_err() {
                    remote = fetch_remote("eu", e.product).await;
                }
                let remote = remote?;
                let hash = remote.version.product_config.as_deref().context("no product configuration")?;
                let raw = remote.cdn.fetch_product_config(&remote.cdn_entry.config_path, hash).await?;
                let named = serde_json::from_slice::<serde_json::Value>(&raw)?["all"]["config"]["data_dir"].as_str().unwrap_or("Data").trim_end_matches('/').to_string();
                let info = ProductInfo::parse(&raw)?;
                let files = update::install_manifest(&remote.cdn, &remote.bc, &remote.keys).await?;
                offer(&remote, None, "us", "enUS", None, None, None).await?;
                anyhow::Ok((info, named, files.entries.into_iter().map(|f| f.name.replace('\\', "/")).collect::<Vec<_>>()))
            };
            let (info, named, files) = match checked.await {
                Ok(c) => c,
                Err(err) => {
                    unknown.push(format!("{}: {err:#}", e.product));
                    continue;
                }
            };
            println!("{:<20} {:<10} {:<20} {:<14} {}", e.product, info.storage, info.subfolder.as_deref().unwrap_or("-"), info.containerless, info.exe.as_deref().unwrap_or("-"));
            if !info.containerless && info.storage != named {
                wrong.push(format!("{}: storage is {named:?}, not {:?}", e.product, info.storage));
            }
            if info.containerless && info.subfolder.is_some() {
                wrong.push(format!("{}: plain files that belong in {:?} go to the install folder", e.product, info.subfolder));
            }
            // WoW's executable is found by its known names.
            if let Some(exe) = info.exe.as_deref().filter(|_| !e.product.starts_with("wow"))
                && !files.iter().any(|f| f.eq_ignore_ascii_case(&exe.replace('\\', "/")))
            {
                wrong.push(format!("{}: {exe} is not among its {} files", e.product, files.len()));
            }
        }
        println!("\nnot answered:\n  {}\nmismatches:\n  {}", unknown.join("\n  "), wrong.join("\n  "));
        assert!(unknown.len() < crate::catalog::CATALOG.len(), "nothing was checked");
        assert!(wrong.is_empty());
    }

    /// Downloads a small game that is plain files, breaks it and updates it:
    /// `cargo test -p bnet-client plain_files -- --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "downloads a game from Blizzard's servers"]
    async fn a_game_of_plain_files_updates_only_what_changed() {
        let d = tempfile::tempdir().unwrap();
        let remote = fetch_remote("us", "drtl").await.unwrap();
        let info = product_info(&remote).await.unwrap();
        assert!(info.containerless);
        let game = new_game("drtl", d.path(), "us", None, &info, crate::config::InstallChoice { locale: "enUS".into(), speech: None, skip: None, own_folder: false, own: vec![], own_prefix: false, cancelled: false });
        let total = std::sync::atomic::AtomicUsize::new(0);
        let rep = |e: Event| match e {
            Event::Log(l) => println!("{l}"),
            Event::Progress { total: t, bytes_total: 1.., .. } => total.store(t, std::sync::atomic::Ordering::Relaxed),
            _ => {}
        };
        let opts = Options { dry_run: false, force: false, concurrency: 8, cancel: Default::default(), limiter: crate::throttle::RateLimiter::new(0) };
        install(&game, game.install.as_ref().unwrap(), &opts, &rep).await.unwrap();
        let exe = d.path().join(info.exe.unwrap());
        let good = std::fs::read(&exe).unwrap();
        std::fs::write(&exe, "old").unwrap();
        let mut old = crate::install::read_build_info(d.path()).unwrap().rows[0].clone();
        old.build_key = "0".repeat(32);
        put_row(d.path(), "Data", old).unwrap();
        update::update(&Install::open(d.path()).unwrap(), &game, &opts, &rep).await.unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), good);
        assert_eq!(total.into_inner(), 1, "files fetched by the update");
        let row = crate::install::read_build_info(d.path()).unwrap().rows[0].clone();
        assert_eq!(row.build_key, remote.version.build_config);
    }

    #[test]
    fn an_interrupted_install_has_the_files_of_the_right_size() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("Main")).unwrap();
        std::fs::write(d.path().join("Main/Game.exe"), "1234").unwrap();
        assert!(has_file(d.path(), "main\\game.exe", 4), "found whatever the case");
        assert!(!has_file(d.path(), "main\\game.exe", 5), "another version of it");
        assert!(!has_file(d.path(), "main\\other.exe", 4));
        assert!(!has_file(d.path(), "main", std::fs::metadata(d.path().join("Main")).unwrap().len()), "a folder");
    }

    #[test]
    fn a_version_folder_stays_inside_the_install() {
        let sub = |s: &str| ProductInfo::parse(serde_json::json!({"all": {"config": {"shared_container_default_subfolder": s}}}).to_string().as_bytes()).unwrap().subfolder;
        assert_eq!(sub("_retail_").as_deref(), Some("_retail_"));
        for bad in ["", ".", "..", "../x", "/etc", "a/b", "a\\b", "a/"] {
            assert_eq!(sub(bad), None, "{bad}");
        }
    }

    #[test]
    fn product_configuration_is_read() {
        let json = br#"{"all":{"config":{"form":{"game_dir":{"dirname":"Diablo III"}},"supported_locales":["enUS","deDE"],"update_method":"ngdp","opaque_complex_data":{"tags_config_uri":{"install_packages":[{"package_id":"d-base","required":true,"tags":["base"]},{"package_id":"d-hd","default_checked":true,"tags":["hires"],"title_string":{"default":"High-Resolution Assets"}}]}}}},
            "platform":{"win":{"config":{"tags":["Windows"],"binaries":{"game":{"launch_arguments":["-launch"],"relative_path":"Diablo III.exe","relative_path_64":"x64/Diablo III64.exe"}}}}}}"#;
        let p = ProductInfo::parse(json).unwrap();
        assert_eq!((p.dirname.as_str(), p.exe.as_deref(), p.containerless), ("Diablo III", Some("x64/Diablo III64.exe"), false));
        assert_eq!(p.packages, vec![Package { id: "d-hd".into(), title: "High-Resolution Assets".into(), tags: vec!["hires".into()], default_checked: true }]);
        assert_eq!(p.required, ["base"]);
        assert_eq!((p.locales, p.tags, p.args), (vec!["enUS".to_string(), "deDE".into()], vec!["Windows".to_string()], vec!["-launch".to_string()]));
    }
}

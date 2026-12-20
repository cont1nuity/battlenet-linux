//! Game and launcher icons: taken from the executables already on this machine, and for the games that are not installed
//! downloaded once from Blizzard's site. Only the launcher's own icon is bundled, for when no Battle.net install is around.
use std::path::{Path, PathBuf};

fn cache_file(exe: &Path) -> Option<PathBuf> {
    let meta = std::fs::metadata(exe).ok()?;
    let mtime = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
    // FNV-1a over path, size and mtime: a changed exe gets a fresh cache entry.
    let key = format!("{}|{}|{}", exe.display(), meta.len(), mtime);
    let h = key.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    let base = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))?;
    Some(base.join("bnet-client").join("icons").join(format!("{h:016x}.png")))
}

/// The main icon of a Windows executable; the decoded result is cached as a PNG.
/// Decoded RGBA pixels, ready to become a texture on the UI thread.
#[derive(Clone)]
pub struct RawIcon {
    pub w: u32,
    pub h: u32,
    pub rgba: Vec<u8>,
}

/// The launcher's own icon (packaging/linux/bnet-client.svg rendered at 256 px).
pub fn bundled() -> Option<RawIcon> {
    let img = image::load_from_memory_with_format(include_bytes!("../assets/app-icon.png"), image::ImageFormat::Png).ok()?;
    Some(to_color_image(&img))
}

pub fn exe_icon(exe: &Path) -> Option<RawIcon> {
    let cache = cache_file(exe);
    if let Some(img) = cache.as_ref().and_then(|c| image::open(c).ok()) {
        return Some(to_color_image(&img));
    }
    let data = std::fs::read(exe).ok()?;
    let img = ico_bytes(&data).into_iter().find_map(|ico| image::load_from_memory_with_format(&ico, image::ImageFormat::Ico).ok())?;
    if let Some(c) = cache {
        if let Some(dir) = c.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = img.save_with_format(&c, image::ImageFormat::Png);
    }
    Some(to_color_image(&img))
}

impl RawIcon {
    /// Scaled down to at most `max` pixels with a proper filter; a big icon squeezed into a small tile on the fly looks jagged.
    pub fn fit(&self, max: u32) -> RawIcon {
        if self.w <= max && self.h <= max {
            return RawIcon { w: self.w, h: self.h, rgba: self.rgba.clone() };
        }
        // Filter with premultiplied colors so transparent edges do not bleed their hidden color in.
        let mut px = self.rgba.clone();
        for p in px.as_chunks_mut::<4>().0 {
            let a = u32::from(p[3]);
            for c in &mut p[..3] {
                *c = ((u32::from(*c) * a + 127) / 255) as u8;
            }
        }
        let Some(img) = image::RgbaImage::from_raw(self.w, self.h, px) else { return RawIcon { w: self.w, h: self.h, rgba: self.rgba.clone() } };
        let (w, h) = if self.w >= self.h { (max, (max * self.h / self.w).max(1)) } else { ((max * self.w / self.h).max(1), max) };
        let mut out = image::imageops::resize(&img, w, h, image::imageops::FilterType::Lanczos3).into_raw();
        for p in out.as_chunks_mut::<4>().0 {
            let a = u32::from(p[3]);
            for c in &mut p[..3] {
                *c = (u32::from(*c) * 255 + a / 2).checked_div(a).map_or(0, |v| v.min(255)) as u8;
            }
        }
        RawIcon { w, h, rgba: out }
    }
}

fn to_color_image(img: &image::DynamicImage) -> RawIcon {
    let rgba = img.to_rgba8();
    RawIcon { w: rgba.width(), h: rgba.height(), rgba: rgba.into_raw() }
}

// Every icon group as an .ico file. A group can come out broken: the classic PTRs keep each icon id in two languages
// with different pictures, and the group is put together from the other language's, so the caller tries them in turn.
macro_rules! icon_groups {
    ($pe:ident, $file:expr) => {{
        use pelite::$pe::Pe;
        let Ok(res) = $file.resources() else { return vec![] };
        res.icons()
            .filter_map(Result::ok)
            .filter_map(|(_, group)| {
                let mut out = Vec::new();
                group.write(&mut out).ok()?;
                Some(out)
            })
            .collect()
    }};
}

fn ico_bytes(data: &[u8]) -> Vec<Vec<u8>> {
    match pelite::PeFile::from_bytes(data) {
        Ok(pelite::PeFile::T64(f)) => icon_groups!(pe64, f),
        Ok(pelite::PeFile::T32(f)) => icon_groups!(pe32, f),
        Err(_) => vec![],
    }
}

/// The picture (SVG) of a game that is not installed, from the cache or else from Blizzard's site.
pub(crate) async fn game_svg(client: &reqwest::Client, product: &str) -> Option<Vec<u8>> {
    let base = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))?;
    let file = base.join("bnet-client").join("gameicons").join(format!("{product}.svg"));
    if let Ok(bytes) = std::fs::read(&file) {
        return Some(bytes);
    }
    let bytes = client.get(bnet_core::catalog::icon_url(product)?).send().await.ok()?.error_for_status().ok()?.bytes().await.ok()?;
    // Only vector pictures: anything else is not what was asked for.
    if !bytes.starts_with(b"<") || bytes.len() > 2_000_000 {
        return None;
    }
    let _ = std::fs::create_dir_all(file.parent()?);
    let _ = std::fs::write(&file, &bytes);
    Some(bytes.to_vec())
}

/// A game's key art, from the cache or else from Blizzard's CDN (scaled to 1280 px wide there), decoded.
pub(crate) async fn background(client: &reqwest::Client, product: &str) -> Option<RawIcon> {
    let url = bnet_core::catalog::background_url(product)?;
    let base = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))?;
    // The address is part of the name, so a new picture in a later version is fetched instead of the old one.
    let tag = url.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    let file = base.join("bnet-client").join("backgrounds").join(format!("{product}-{tag:08x}.img"));
    let decode = |bytes: &[u8]| image::load_from_memory(bytes).ok().map(|i| to_color_image(&i).fit(1280));
    if let Some(art) = std::fs::read(&file).ok().and_then(|b| decode(&b)) {
        return Some(art);
    }
    let bytes = client.get(format!("{url}?imwidth=1280")).send().await.ok()?.error_for_status().ok()?.bytes().await.ok()?;
    if bytes.len() > 8_000_000 {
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

    #[test]
    fn scaling_down_keeps_the_aspect_and_does_not_bleed_transparent_pixels() {
        // Left half opaque red, right half fully transparent with a hidden green color.
        let (w, h) = (64u32, 32u32);
        let mut rgba = Vec::new();
        for _ in 0..h {
            for x in 0..w {
                rgba.extend(if x < w / 2 { [255, 0, 0, 255] } else { [0, 255, 0, 0] });
            }
        }
        let small = RawIcon { w, h, rgba }.fit(16);
        assert_eq!((small.w, small.h), (16, 8));
        for p in small.rgba.as_chunks::<4>().0.iter().filter(|p| p[3] == 255) {
            assert_eq!(&p[..3], &[255, 0, 0], "opaque pixels stay red");
        }
        for p in small.rgba.as_chunks::<4>().0.iter().filter(|p| p[3] > 0) {
            assert!(p[1] < 8, "no green leaks into partly transparent pixels: {p:?}");
        }
        assert_eq!(RawIcon { w: 8, h: 8, rgba: vec![9; 256] }.fit(16).w, 8, "small icons are left alone");
    }

    #[test]
    fn bundled_icon_decodes() {
        let icon = bundled().expect("the bundled icon decodes");
        assert_eq!((icon.w, icon.h, icon.rgba.len()), (256, 256, 256 * 256 * 4));
    }

    // Needs real Windows executables, so it only runs when BNET_CLIENT_TEST_EXES lists some (colon separated).
    #[test]
    fn extracts_and_caches_icons_from_real_exes() {
        let Some(list) = std::env::var_os("BNET_CLIENT_TEST_EXES") else {
            eprintln!("skipping: BNET_CLIENT_TEST_EXES not set");
            return;
        };
        let cache = std::env::temp_dir().join(format!("bnet-client-icon-test-{}", std::process::id()));
        // SAFETY: this is the only test touching the environment.
        unsafe { std::env::set_var("XDG_CACHE_HOME", &cache) };
        for exe in std::env::split_paths(&list) {
            let first = exe_icon(&exe).unwrap_or_else(|| panic!("no icon in {}", exe.display()));
            assert!(first.w >= 32 && first.w == first.h, "{}x{}", first.w, first.h);
            let cached = cache_file(&exe).unwrap();
            assert!(cached.is_file(), "no cache file for {}", exe.display());
            assert_eq!(exe_icon(&exe).unwrap().w, first.w, "cached copy differs");
            eprintln!("{}: {}x{}", exe.file_name().unwrap().to_string_lossy(), first.w, first.h);
        }
        let _ = std::fs::remove_dir_all(cache);
    }
}

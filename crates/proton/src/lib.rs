use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};
use std::env;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Runtime {
    pub name: String,
    pub dir: PathBuf,
}

impl Runtime {
    pub fn proton_script(&self) -> PathBuf {
        self.dir.join("proton")
    }
}

pub fn default_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let home = env::var_os("HOME").map(PathBuf::from);
    if let Some(home) = &home {
        roots.push(home.join(".local/share/Steam/compatibilitytools.d"));
        roots.push(home.join(".steam/root/compatibilitytools.d"));
        roots.push(home.join(".steam/steam/compatibilitytools.d"));
    }
    roots.push(PathBuf::from("/usr/share/steam/compatibilitytools.d"));
    if let Some(home) = &home {
        roots.push(home.join(".local/share/Steam/steamapps/common"));
    }
    if let Some(dirs) = env::var_os("BNET_CLIENT_PROTON_DIRS") {
        roots.extend(env::split_paths(&dirs).filter(|p| !p.as_os_str().is_empty()));
    }
    roots
}

pub fn discover_runtimes() -> Vec<Runtime> {
    discover_runtimes_in(&default_roots())
}

pub fn discover_runtimes_in(roots: &[PathBuf]) -> Vec<Runtime> {
    let mut seen: HashMap<PathBuf, Runtime> = HashMap::new();
    for root in roots {
        let is_common = root.ends_with(Path::new("steamapps/common"));
        let Ok(entries) = fs::read_dir(root) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if !file_type.is_dir() && !path.is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if is_common && !name.starts_with("Proton") {
                continue;
            }
            if !path.join("proton").is_file() {
                continue;
            }
            let Ok(canonical) = fs::canonicalize(&path) else {
                continue;
            };
            let real_name = canonical
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let runtime = Runtime { name, dir: path };
            match seen.get(&canonical) {
                Some(existing) => {
                    if runtime.name == real_name && existing.name != real_name {
                        seen.insert(canonical, runtime);
                    }
                }
                None => {
                    seen.insert(canonical, runtime);
                }
            }
        }
    }
    let mut runtimes: Vec<Runtime> = seen.into_values().collect();
    runtimes.sort_by(|a, b| natural_cmp(&b.name, &a.name).then_with(|| a.name.cmp(&b.name)));
    runtimes
}

pub fn find_runtime(name_or_path: &str) -> Option<Runtime> {
    if let Some(runtime) = runtime_at_path(Path::new(name_or_path)) {
        return Some(runtime);
    }
    find_runtime_in(&discover_runtimes(), name_or_path)
}

fn find_runtime_in(runtimes: &[Runtime], query: &str) -> Option<Runtime> {
    if let Some(runtime) = runtimes.iter().find(|r| r.name == query) {
        return Some(runtime.clone());
    }
    let needle = query.to_lowercase();
    runtimes
        .iter()
        .find(|r| r.name.to_lowercase().contains(&needle))
        .cloned()
}

fn runtime_at_path(path: &Path) -> Option<Runtime> {
    if !path.is_dir() || !path.join("proton").is_file() {
        return None;
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .or_else(|| {
            fs::canonicalize(path)
                .ok()
                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        })
        .unwrap_or_default();
    Some(Runtime {
        name,
        dir: path.to_path_buf(),
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchSpec {
    pub runtime: Runtime,
    pub prefix: PathBuf,
    pub exe: PathBuf,
    pub args: Vec<OsString>,
    pub cwd: Option<PathBuf>,
    pub env: BTreeMap<OsString, OsString>,
    pub steam_client_path: Option<PathBuf>,
    pub game_id: String,
}

impl LaunchSpec {
    pub fn new(runtime: Runtime, prefix: PathBuf, exe: PathBuf) -> Self {
        Self {
            runtime,
            prefix,
            exe,
            args: Vec::new(),
            cwd: None,
            env: BTreeMap::new(),
            steam_client_path: None,
            // Names the window class `steam_app_default`, as umu and Lutris do, so window rules made there still match.
            game_id: "default".to_string(),
        }
    }

    pub fn command(&self) -> Command {
        let script = self.runtime.proton_script();
        let executable = fs::metadata(&script)
            .map(|m| m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false);
        let mut cmd = if executable {
            Command::new(&script)
        } else {
            let mut cmd = Command::new("python3");
            cmd.arg(&script);
            cmd
        };
        cmd.arg("run").arg(&self.exe).args(&self.args);
        cmd.env("STEAM_COMPAT_DATA_PATH", &self.prefix);
        let client_path = self
            .steam_client_path
            .clone()
            .or_else(default_steam_client_path);
        if let Some(client_path) = client_path {
            cmd.env("STEAM_COMPAT_CLIENT_INSTALL_PATH", client_path);
        }
        cmd.env("STEAM_COMPAT_APP_ID", &self.game_id);
        cmd.env("SteamAppId", &self.game_id);
        cmd.env("SteamGameId", &self.game_id);
        cmd.env_remove("WINEPREFIX");
        for (key, value) in &self.env {
            if value.is_empty() {
                cmd.env_remove(key);
            } else {
                cmd.env(key, value);
            }
        }
        let cwd = self.cwd.clone().or_else(|| {
            self.exe
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .map(Path::to_path_buf)
        });
        if let Some(cwd) = cwd {
            cmd.current_dir(cwd);
        }
        cmd
    }

    pub fn spawn(&self) -> io::Result<Child> {
        fs::create_dir_all(&self.prefix)?;
        self.command()
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .spawn()
    }
}

fn default_steam_client_path() -> Option<PathBuf> {
    let home = PathBuf::from(env::var_os("HOME")?);
    [
        home.join(".local/share/Steam"),
        home.join(".steam/root"),
        home.join(".steam/steam"),
    ]
    .into_iter()
    .find(|p| p.exists())
}

fn natural_cmp(a: &str, b: &str) -> Ordering {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let (mut i, mut j) = (0, 0);
    while i < ab.len() && j < bb.len() {
        let a_digit = ab[i].is_ascii_digit();
        let b_digit = bb[j].is_ascii_digit();
        if a_digit && b_digit {
            let a_start = i;
            while i < ab.len() && ab[i].is_ascii_digit() {
                i += 1;
            }
            let b_start = j;
            while j < bb.len() && bb[j].is_ascii_digit() {
                j += 1;
            }
            let a_num = &a[a_start..i];
            let b_num = &b[b_start..j];
            let a_trim = a_num.trim_start_matches('0');
            let b_trim = b_num.trim_start_matches('0');
            let ord = a_trim
                .len()
                .cmp(&b_trim.len())
                .then_with(|| a_trim.cmp(b_trim));
            if ord != Ordering::Equal {
                return ord;
            }
        } else if !a_digit && !b_digit {
            let a_start = i;
            while i < ab.len() && !ab[i].is_ascii_digit() {
                i += 1;
            }
            let b_start = j;
            while j < bb.len() && !bb[j].is_ascii_digit() {
                j += 1;
            }
            let a_part = &ab[a_start..i];
            let b_part = &bb[b_start..j];
            let common = a_part.len().min(b_part.len());
            for k in 0..common {
                let ord = a_part[k]
                    .to_ascii_lowercase()
                    .cmp(&b_part[k].to_ascii_lowercase());
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            let ord = a_part.len().cmp(&b_part.len());
            if ord != Ordering::Equal {
                return ord;
            }
        } else {
            return ab[i].cmp(&bb[j]);
        }
    }
    ab.len().cmp(&bb.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runtime(name: &str) -> Runtime {
        Runtime {
            name: name.to_string(),
            dir: PathBuf::from("/tmp").join(name),
        }
    }

    #[test]
    fn finds_by_exact_and_substring() {
        let runtimes = vec![
            runtime("Proton-GE Latest"),
            runtime("GE-Proton10-10"),
            runtime("GE-Proton10-9"),
        ];
        assert_eq!(
            find_runtime_in(&runtimes, "GE-Proton10-10").unwrap().name,
            "GE-Proton10-10"
        );
        assert_eq!(find_runtime_in(&runtimes, "cachy").map(|r| r.name), None);
        assert_eq!(
            find_runtime_in(&runtimes, "proton10-9").unwrap().name,
            "GE-Proton10-9"
        );
    }

    #[test]
    fn natural_cmp_orders_versions_numerically() {
        assert_eq!(
            natural_cmp("GE-Proton10-9", "GE-Proton10-10"),
            Ordering::Less
        );
        assert_eq!(
            natural_cmp("GE-Proton10-10", "GE-Proton10-9"),
            Ordering::Greater
        );
        assert_eq!(
            natural_cmp("GE-Proton10-9", "GE-Proton10-9"),
            Ordering::Equal
        );
    }
}

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;

use bnet_proton::{LaunchSpec, Runtime, discover_runtimes_in, find_runtime};
use tempfile::tempdir;

fn make_runtime(root: &std::path::Path, name: &str) -> PathBuf {
    let dir = root.join(name);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("proton"), "#!/usr/bin/env python3\n").unwrap();
    dir
}

fn env_map(spec: &LaunchSpec) -> HashMap<OsString, Option<OsString>> {
    spec.command()
        .get_envs()
        .map(|(k, v)| (k.to_os_string(), v.map(OsStr::to_os_string)))
        .collect()
}

#[test]
fn discovers_dedups_and_sorts() {
    let tmp = tempdir().unwrap();
    let root = tmp.path();
    let ge9 = make_runtime(root, "GE-Proton10-9");
    let ge10 = make_runtime(root, "GE-Proton10-10");
    let cachy = make_runtime(root, "Proton-CachyOS");
    symlink(&ge9, root.join("Proton-GE Latest")).unwrap();
    symlink(&cachy, root.join("Proton-CachyOS Latest")).unwrap();

    let no_proton = root.join("NotRuntime");
    fs::create_dir(&no_proton).unwrap();
    let stray_file = root.join("stray");
    fs::write(&stray_file, "x").unwrap();

    let runtimes = discover_runtimes_in(&[root.to_path_buf()]);
    let names: Vec<&str> = runtimes.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names.len(), 3);
    assert!(names.contains(&"GE-Proton10-9"));
    assert!(names.contains(&"GE-Proton10-10"));
    assert!(names.contains(&"Proton-CachyOS"));
    assert!(!names.contains(&"Proton-GE Latest"));
    assert!(!names.contains(&"Proton-CachyOS Latest"));
    assert!(!names.contains(&"NotRuntime"));

    let i9 = names.iter().position(|n| *n == "GE-Proton10-9").unwrap();
    let i10 = names.iter().position(|n| *n == "GE-Proton10-10").unwrap();
    assert!(i10 < i9);

    let found = runtimes.iter().find(|r| r.name == "GE-Proton10-9").unwrap();
    assert_eq!(found.dir, ge9);
    assert_eq!(found.proton_script(), ge9.join("proton"));
    assert!(runtimes.iter().any(|r| r.dir == ge10));
}

#[test]
fn common_root_only_takes_proton_dirs() {
    let tmp = tempdir().unwrap();
    let common = tmp.path().join("steamapps/common");
    fs::create_dir_all(&common).unwrap();
    make_runtime(&common, "Proton 9.0");
    make_runtime(&common, "SomeGame");

    let runtimes = discover_runtimes_in(&[common]);
    let names: Vec<&str> = runtimes.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, vec!["Proton 9.0"]);
}

#[test]
fn finds_runtime_by_path() {
    let tmp = tempdir().unwrap();
    let dir = make_runtime(tmp.path(), "My-Proton");
    let path = dir.to_str().unwrap();
    let found = find_runtime(path).unwrap();
    assert_eq!(found.name, "My-Proton");
    assert_eq!(found.dir, dir);
    assert!(find_runtime(tmp.path().to_str().unwrap()).is_none());
}

#[test]
fn command_builds_program_args_env_and_cwd() {
    let tmp = tempdir().unwrap();
    let dir = make_runtime(tmp.path(), "GE-Proton10-10");
    fs::set_permissions(dir.join("proton"), fs::Permissions::from_mode(0o755)).unwrap();
    let exe = tmp.path().join("game/Wow.exe");
    let prefix = tmp.path().join("prefix");
    let mut spec = LaunchSpec::new(
        Runtime {
            name: "GE-Proton10-10".to_string(),
            dir: dir.clone(),
        },
        prefix.clone(),
        exe.clone(),
    );
    spec.args.push(OsString::from("-foo"));
    spec.args.push(OsString::from("bar"));
    spec.game_id = "1234".to_string();
    spec.steam_client_path = Some(PathBuf::from("/steam/client"));

    let cmd = spec.command();
    assert_eq!(cmd.get_program(), dir.join("proton").as_os_str());
    let args: Vec<&OsStr> = cmd.get_args().collect();
    assert_eq!(
        args,
        vec![
            OsStr::new("run"),
            exe.as_os_str(),
            OsStr::new("-foo"),
            OsStr::new("bar"),
        ]
    );
    assert_eq!(cmd.get_current_dir(), Some(exe.parent().unwrap()));

    let envs = env_map(&spec);
    assert_eq!(
        envs.get(OsStr::new("STEAM_COMPAT_DATA_PATH")),
        Some(&Some(prefix.as_os_str().to_os_string()))
    );
    assert_eq!(
        envs.get(OsStr::new("STEAM_COMPAT_CLIENT_INSTALL_PATH")),
        Some(&Some(OsString::from("/steam/client")))
    );
    for key in ["STEAM_COMPAT_APP_ID", "SteamAppId", "SteamGameId"] {
        assert_eq!(
            envs.get(OsStr::new(key)),
            Some(&Some(OsString::from("1234")))
        );
    }
    assert_eq!(envs.get(OsStr::new("WINEPREFIX")), Some(&None));
}

#[test]
fn env_overrides_and_unsets_are_applied_last() {
    let tmp = tempdir().unwrap();
    let dir = make_runtime(tmp.path(), "GE-Proton10-10");
    let exe = tmp.path().join("Wow.exe");
    let mut spec = LaunchSpec::new(
        Runtime {
            name: "GE-Proton10-10".to_string(),
            dir,
        },
        tmp.path().join("prefix"),
        exe,
    );
    spec.env
        .insert(OsString::from("STEAM_COMPAT_APP_ID"), OsString::from("999"));
    spec.env
        .insert(OsString::from("SteamAppId"), OsString::new());
    spec.env
        .insert(OsString::from("CUSTOM"), OsString::from("value"));
    spec.cwd = Some(tmp.path().join("custom_cwd"));

    let cmd = spec.command();
    assert_eq!(
        cmd.get_current_dir(),
        Some(tmp.path().join("custom_cwd").as_path())
    );
    let envs = env_map(&spec);
    assert_eq!(
        envs.get(OsStr::new("STEAM_COMPAT_APP_ID")),
        Some(&Some(OsString::from("999")))
    );
    assert_eq!(envs.get(OsStr::new("SteamAppId")), Some(&None));
    assert_eq!(
        envs.get(OsStr::new("CUSTOM")),
        Some(&Some(OsString::from("value")))
    );
}

#[test]
fn non_executable_proton_falls_back_to_python3() {
    let tmp = tempdir().unwrap();
    let dir = make_runtime(tmp.path(), "GE-Proton10-10");
    fs::set_permissions(dir.join("proton"), fs::Permissions::from_mode(0o644)).unwrap();
    let exe = tmp.path().join("Wow.exe");
    let spec = LaunchSpec::new(
        Runtime {
            name: "GE-Proton10-10".to_string(),
            dir: dir.clone(),
        },
        tmp.path().join("prefix"),
        exe.clone(),
    );
    let cmd = spec.command();
    assert_eq!(cmd.get_program(), "python3");
    let args: Vec<&OsStr> = cmd.get_args().collect();
    assert_eq!(
        args,
        vec![
            dir.join("proton").as_os_str(),
            OsStr::new("run"),
            exe.as_os_str(),
        ]
    );
}

#[test]
fn defaults_client_path_from_home() {
    let tmp = tempdir().unwrap();
    let dir = make_runtime(tmp.path(), "GE-Proton10-10");
    let exe = tmp.path().join("Wow.exe");
    let spec = LaunchSpec::new(
        Runtime {
            name: "GE-Proton10-10".to_string(),
            dir,
        },
        tmp.path().join("prefix"),
        exe,
    );
    assert_eq!(spec.game_id, "default");
    assert!(spec.args.is_empty());
    assert!(spec.cwd.is_none());
    assert!(spec.env.is_empty());
    assert!(spec.steam_client_path.is_none());
}

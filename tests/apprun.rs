//! The AppImage's launcher: which shipped libraries it puts in front.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

/// The shipped libraries the launcher picks on a system that has `system`.
fn picked(system: &[&str]) -> Vec<String> {
    let dir = tempfile::tempdir().unwrap();
    let shipped = [
        "libX11-xcb.so.1",
        "libX11.so.6",
        "libXcursor.so.1",
        "libxkbcommon-x11.so.0",
        "libxkbcommon.so.0",
    ];
    for name in shipped {
        fs::create_dir_all(dir.path().join("usr/lib").join(name)).unwrap();
    }
    // Stands in for the app and says what it was given.
    let app = dir.path().join("usr/bin/ransack");
    fs::create_dir_all(app.parent().unwrap()).unwrap();
    fs::write(&app, "#!/bin/sh\necho \"$LD_LIBRARY_PATH\"\n").unwrap();
    fs::set_permissions(&app, fs::Permissions::from_mode(0o755)).unwrap();

    // Makes the launcher see `system` instead of the libraries of this machine.
    let cache: String = system.iter().map(|name| format!("{name} ")).collect();
    let script: String = include_str!("../packaging/AppRun")
        .lines()
        .map(|line| match line {
            l if l.starts_with("cached=") => format!("cached='{cache}'\n"),
            l if l.trim().starts_with("for at in ") => "    for at in /nonexistent; do\n".into(),
            l => format!("{l}\n"),
        })
        .collect();
    let run = dir.path().join("AppRun");
    fs::write(&run, script).unwrap();
    let out = Command::new("sh")
        .arg(&run)
        .env_remove("LD_LIBRARY_PATH")
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let mut names: Vec<String> = String::from_utf8(out.stdout)
        .unwrap()
        .trim()
        .split(':')
        .filter_map(|path| path.rsplit('/').next())
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect();
    // The shell lists them in an order that depends on the locale.
    names.sort();
    names
}

const ALL: [&str; 5] = [
    "libX11-xcb.so.1",
    "libX11.so.6",
    "libXcursor.so.1",
    "libxkbcommon-x11.so.0",
    "libxkbcommon.so.0",
];

fn without(missing: &str) -> Vec<String> {
    let system: Vec<&str> = ALL.into_iter().filter(|name| *name != missing).collect();
    picked(&system)
}

#[test]
fn a_full_system_keeps_its_own_libraries() {
    assert!(picked(&ALL).is_empty());
}

#[test]
fn only_the_missing_library_is_added() {
    assert_eq!(without("libXcursor.so.1"), ["libXcursor.so.1"]);
}

#[test]
fn libraries_from_one_source_are_never_mixed() {
    let xkb = ["libxkbcommon-x11.so.0", "libxkbcommon.so.0"];
    assert_eq!(without("libxkbcommon-x11.so.0"), xkb);
    assert_eq!(without("libxkbcommon.so.0"), xkb);
    let x11 = ["libX11-xcb.so.1", "libX11.so.6"];
    assert_eq!(without("libX11-xcb.so.1"), x11);
    assert_eq!(without("libX11.so.6"), x11);
}

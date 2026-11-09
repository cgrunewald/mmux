//! The skins on/off store (`.state/skins.json`): merge-on-write under a lock, like `shared.json`'s SharedStore.

use std::path::Path;

use serde_json::{json, Value};
use tempfile::TempDir;

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

/// Two writers (the CLI and the app, or two `mmux herdr disable`) at once: each re-reads the file under a lock
/// and changes only its own skin, so no change is lost; other keys in the file survive.
#[test]
fn skins_store_merges_two_writers() {
    let d = TempDir::new().unwrap();
    let r = d.path().to_path_buf();
    write(
        &r,
        ".state/skins.json",
        &json!({"version": 1, "note": "kept", "disabled": {}}).to_string(),
    );
    let names: Vec<String> = (0..16).map(|i| format!("s{i}")).collect();
    let threads: Vec<_> = names
        .iter()
        .cloned()
        .map(|n| {
            let r = r.clone();
            std::thread::spawn(move || mmux_herdr::skins::set_enabled(&r, &n, false).unwrap())
        })
        .collect();
    for t in threads {
        assert!(t.join().unwrap());
    }
    let got = mmux_herdr::skins::disabled(&r).unwrap();
    assert_eq!(got.len(), 16, "{got:?}");
    // half on again, from two threads
    let a = {
        let r = r.clone();
        std::thread::spawn(move || {
            (0..8).for_each(|i| {
                assert!(mmux_herdr::skins::set_enabled(&r, &format!("s{i}"), true).unwrap())
            })
        })
    };
    let b = {
        let r = r.clone();
        std::thread::spawn(move || {
            assert!(!mmux_herdr::skins::set_enabled(&r, "s15", false).unwrap())
        })
    };
    a.join().unwrap();
    b.join().unwrap();
    let v: Value =
        serde_json::from_str(&std::fs::read_to_string(r.join(".state/skins.json")).unwrap())
            .unwrap();
    assert_eq!(v["note"], "kept");
    let left: Vec<&String> = v["disabled"].as_object().unwrap().keys().collect();
    assert_eq!(left.len(), 8, "{left:?}");
    assert!(
        !r.join(".state/skins.json.lock").exists(),
        "no lock left behind"
    );
    let tmp: Vec<_> = std::fs::read_dir(r.join(".state"))
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(tmp.is_empty());
}

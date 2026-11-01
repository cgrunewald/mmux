//! Shell integration end to end: real zsh / bash / fish in a daemon pane emit
//! OSC 7 / 133 / 1337;MmuxCmd → pane.cwd, pane.command_started/finished events.
//! Each test skips (passes with a note) if the shell isn't installed.

mod common;

use std::collections::BTreeMap;

use common::*;
use mmux_proto::{
    events::t,
    methods::{m, PaneSpawnParams},
    model::{PaneKind, Size},
};

fn which(shell: &str) -> Option<String> {
    for d in std::env::var("PATH").unwrap_or_default().split(':').chain(["/bin", "/usr/bin", "/opt/homebrew/bin"]) {
        let p = format!("{d}/{shell}");
        if std::path::Path::new(&p).is_file() {
            return Some(p);
        }
    }
    None
}

async fn run_shell(shell: &str) {
    let Some(path) = which(shell) else {
        eprintln!("SKIP: {shell} not installed");
        return;
    };
    let env = start().await;
    let home = env.dir.path().join("home");
    std::fs::create_dir_all(home.join(".config/fish")).unwrap();
    for f in [".zshrc", ".bashrc", ".config/fish/config.fish"] {
        std::fs::write(home.join(f), "").unwrap();
    }
    let work = env.dir.path().join("work dir"); // space: exercises OSC 7 URL encoding
    std::fs::create_dir_all(&work).unwrap();

    let mut c = env.client().await;
    subscribe(&mut c, &["pane.*"]).await;
    let s = session(&mut c, Some(home.to_str().unwrap())).await;
    let mut vars = BTreeMap::new();
    vars.insert("HOME".to_string(), home.to_string_lossy().into_owned());
    vars.insert("ZDOTDIR".to_string(), home.to_string_lossy().into_owned());
    vars.insert("XDG_CONFIG_HOME".to_string(), home.join(".config").to_string_lossy().into_owned());
    vars.insert("fish_greeting".to_string(), String::new());
    let r = c
        .ok::<m::PaneSpawn>(&PaneSpawnParams {
            session: s,
            kind: PaneKind::Shell,
            argv: Some(vec![path.clone()]),
            cwd: None,
            env: Some(vars),
            size: Size { cols: 100, rows: 30 },
            private: false,
        })
        .await;
    c.credit(r.channel, 4 << 20).await.unwrap();
    let id = r.pane.id;
    let home_s = home.to_string_lossy().into_owned();
    let ends = |cwd: &str, want: &str| cwd == want || cwd.ends_with(&format!("/private{want}")) || want.ends_with(cwd);
    assert!(
        c.wait_until(T, |c| has::<t::PaneCwd>(c, id, |d| ends(&d.cwd, &home_s))).await,
        "{shell}: no initial pane.cwd {home_s}; output: {:?} events: {:?}",
        c.text(r.channel),
        c.events
    );

    let work_s = work.to_string_lossy().into_owned();
    c.input(r.channel, format!("cd '{work_s}'\r").as_bytes()).await.unwrap();
    assert!(
        c.wait_until(T, |c| has::<t::PaneCwd>(c, id, |d| ends(&d.cwd, &work_s))).await,
        "{shell}: no pane.cwd after cd; events {:?}",
        c.events
    );

    c.input(r.channel, b"false\r").await.unwrap();
    assert!(
        c.wait_until(T, |c| has::<t::PaneCommandFinished>(c, id, |d| d.exit == Some(1) && d.command.as_deref() == Some("false"))).await,
        "{shell}: no command_finished(false, 1): {:?}",
        c.events
    );
    assert!(has::<t::PaneCommandStarted>(&c, id, |d| d.command.as_deref() == Some("false")));

    c.input(r.channel, b"echo hi-there\r").await.unwrap();
    assert!(c
        .wait_until(T, |c| has::<t::PaneCommandFinished>(c, id, |d| d.exit == Some(0) && d.command.as_deref() == Some("echo hi-there")))
        .await);

    // last command is kept on the pane for restore ("was running")
    let info = env.daemon.pane(id).unwrap().snapshot_info();
    assert_eq!(info.pane.last_command.as_deref(), Some("echo hi-there"));
    assert!(!info.pane.command_running);
    assert!(info.pane.osc7_cwd.as_deref().is_some_and(|c| ends(c, &work_s)));

    // a long-running command: running flag + pane.program
    c.input(r.channel, b"sleep 20\r").await.unwrap();
    assert!(c.wait_until(T, |c| has::<t::PaneProgram>(c, id, |d| d.program.as_deref() == Some("sleep"))).await);
    let info = env.daemon.pane(id).unwrap().snapshot_info();
    assert!(info.pane.command_running);
    assert_eq!(info.pane.last_command.as_deref(), Some("sleep 20"));
    c.input(r.channel, b"\x03").await.unwrap();
    assert!(c.wait_until(T, |c| has::<t::PaneProgram>(c, id, |d| d.program.is_none())).await);
    eprintln!("{shell}: ok ({path})");
}

#[tokio::test]
async fn zsh_integration() { run_shell("zsh").await }

#[tokio::test]
async fn bash_integration() { run_shell("bash").await }

#[tokio::test]
async fn fish_integration() { run_shell("fish").await }

//! Lifecycle hooks in a real core (docs/hooks.md): the hook sheet's lifecycle (output streams,
//! auto-dismiss, Retry, Skip, manual Done, Cancel), timeouts and quit killing the whole process
//! group, resume from the Mac's reports (one return fires once), `blocks = "connect"` holding the
//! launch connect, JS `mmux.sh.run` + `mmux.ui.sheet`, apps never reaching either, the old
//! `[hooks]` lists, and ctl `hooks list|log|run`.
//!
//! Every command is a fake (`/bin/sh` via MMUX_HOOK_SHELL, files in a temp dir); every wait is on
//! the condition with a deadline ([`LOAD`]) that only matters on a starved machine.

mod common;

use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

use common::*;
use mmux_ffi::CoreMode;
use serde_json::{json, Value};

const LOAD: Duration = Duration::from_secs(45);

/// A fixture core with `config` as config.toml (fake hosts; hooks run /bin/sh).
fn core_with(config: &str) -> H {
    std::env::set_var("MMUX_HOOK_SHELL", "/bin/sh");
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("cfg")).unwrap();
    std::fs::write(dir.path().join("cfg/config.toml"), config.replace("$T", &dir.path().display().to_string())).unwrap();
    let s = sock_path(&dir);
    start(CoreMode::fixture(fixture_path().display().to_string()).with_ctl(Some(s), true), dir)
}

fn sheet(h: &H) -> Value {
    view(h).get("hook").cloned().unwrap_or(Value::Null)
}

fn buttons(h: &H) -> Vec<String> {
    sheet(h)["buttons"].as_array().map(|b| b.iter().map(|x| x["id"].as_str().unwrap().trim_start_matches("sheet.hook.button:").to_string()).collect()).unwrap_or_default()
}

fn log(h: &H) -> Vec<Value> {
    let r = h.core.ctl(json!({"id": 1, "cmd": "hooks", "args": {"op": "log"}}));
    r["result"].as_array().cloned().unwrap_or_default()
}

fn runs(h: &H, name: &str) -> Vec<Value> {
    log(h).into_iter().filter(|r| r["hook"] == name).collect()
}

fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 = existence check
    unsafe { libc::kill(pid, 0) == 0 }
}

fn pid_in(p: &Path) -> i32 {
    until("pid file", LOAD, || std::fs::read_to_string(p).is_ok_and(|s| s.trim().parse::<i32>().is_ok()));
    std::fs::read_to_string(p).unwrap().trim().parse().unwrap()
}

#[test]
fn startup_sheet_streams_output_and_closes_on_success_and_old_hooks_still_fire() {
    let h = core_with(
        r#"
[hooks]
after-startup = ["say legacy hook ran"]

[[hook]]
name = "security-key"
on = "startup"
title = "Touch your security key"
message = "Tap the key when it blinks"
run = "echo 'Confirm user presence for key ED25519-SK'; while [ ! -f $T/touched ]; do sleep 0.02; done; echo 'Identity added'"
then = ["say key ready"]
"#,
    );
    // the old [hooks] list ran its command at startup, as before
    until("legacy after-startup", LOAD, || h.core.with_state(|s| s.say.as_deref() == Some("legacy hook ran")));
    // the sheet is up with the live output, Cancel only
    until("sheet with output", LOAD, || sheet(&h)["output"].as_array().is_some_and(|o| o.iter().any(|l| l == "Confirm user presence for key ED25519-SK")));
    let s = sheet(&h);
    assert_eq!((s["title"].as_str(), s["message"].as_str(), s["state"].as_str()), (Some("Touch your security key"), Some("Tap the key when it blinks"), Some("running")));
    assert!(s["status"].as_str().unwrap().starts_with("Running echo"), "{s}");
    assert_eq!(buttons(&h), vec!["cancel"]);
    let ids: Vec<String> = h.core.with_state(|s| s.element_tree(s.windows[0].id.0).flatten().iter().map(|e| e.id.clone()).collect());
    assert!(ids.iter().any(|i| i == "sheet.hook.button:cancel"), "{ids:?}");
    // touch → success: ✓ briefly, then gone; `then` ran
    std::fs::write(h.dir.path().join("touched"), "").unwrap();
    until("ok state", LOAD, || sheet(&h)["state"] == "ok" || sheet(&h).is_null());
    until("sheet closed", LOAD, || sheet(&h).is_null());
    until("then ran", LOAD, || h.core.with_state(|s| s.say.as_deref() == Some("key ready")));
    let r = runs(&h, "security-key");
    assert_eq!(r.len(), 1, "{r:?}");
    assert_eq!((r[0]["event"].as_str(), r[0]["result"].as_str(), r[0]["code"].as_i64()), (Some("startup"), Some("ok"), Some(0)));
    // the log never carries output
    assert!(!serde_json::to_string(&log(&h)).unwrap().contains("Identity added"));
}

#[test]
fn failure_offers_retry_which_reruns_and_skip_runs_on_fail() {
    let h = core_with(
        r#"
[[hook]]
name = "flaky"
on = "resume"
title = "Touch your security key"
run = "n=$(cat $T/n 2>/dev/null || echo 0); n=$((n+1)); echo $n > $T/n; echo attempt $n; [ $n -ge 2 ]"
then = ["say flaky ok"]

[[hook]]
name = "broken"
on = "resume"
run = "echo 'sign_and_send_pubkey: signing failed' >&2; exit 7"
on_fail = ["say key not unlocked"]
"#,
    );
    h.core.command("hooks run flaky");
    until("failed sheet", LOAD, || sheet(&h)["state"] == "failed");
    assert_eq!(sheet(&h)["status"], "Exited with status 1");
    assert_eq!(buttons(&h), vec!["skip", "retry"]);
    assert_eq!(sheet(&h)["buttons"][1]["primary"], true);
    // Retry (the primary: Return) runs it again in the same sheet: attempt 2 succeeds
    h.core.command("hooks press return");
    until("flaky ok", LOAD, || h.core.with_state(|s| s.say.as_deref() == Some("flaky ok")));
    until("sheet closed", LOAD, || sheet(&h).is_null());
    let r = runs(&h, "flaky");
    assert_eq!((r[0]["result"].as_str(), r[0]["attempts"].as_u64()), (Some("ok"), Some(2)));

    h.core.command("hooks run broken");
    until("broken failed", LOAD, || sheet(&h)["state"] == "failed" && sheet(&h)["hook"] == "broken");
    assert!(sheet(&h)["output"].as_array().unwrap().iter().any(|l| l == "sign_and_send_pubkey: signing failed"), "stderr shows");
    assert_eq!(sheet(&h)["status"], "Exited with status 7");
    // Esc = Skip: closed, on_fail ran, recorded as failed
    h.core.command("hooks press esc");
    until("on_fail ran", LOAD, || h.core.with_state(|s| s.say.as_deref() == Some("key not unlocked")));
    assert!(sheet(&h).is_null());
    let r = runs(&h, "broken");
    assert_eq!((r[0]["result"].as_str(), r[0]["code"].as_i64()), (Some("failed"), Some(7)));
}

#[test]
fn manual_dismiss_waits_for_done_and_toast_ui_posts_a_show_button() {
    let h = core_with(
        r#"
[[hook]]
name = "manual"
on = "wake"
run = "echo done here"
dismiss = "manual"

[[hook]]
name = "quiet"
on = "wake"
ui = "toast"
title = "Refreshing tickets"
run = "echo nope; exit 2"
"#,
    );
    h.core.command("hooks run manual");
    until("ok, waiting for Done", LOAD, || sheet(&h)["state"] == "ok");
    assert_eq!(buttons(&h), vec!["done"]);
    // still there: nothing closes it but Done (the run ends with it)
    assert!(log(&h).is_empty(), "{:?}", log(&h));
    h.core.command("hooks press done");
    until("closed", LOAD, || sheet(&h).is_null());
    until("recorded", LOAD, || runs(&h, "manual").len() == 1);

    h.core.command("hooks run quiet");
    until("error toast with Show", LOAD, || {
        h.core.with_state(|s| s.toasts.iter().any(|t| t.level == "error" && t.text.starts_with("Refreshing tickets: exited with status 2") && t.action.as_ref().is_some_and(|a| a.id == "toast.hook.show:quiet")))
    });
    assert!(sheet(&h).is_null(), "a toast hook draws no sheet");
    // Show: the last run's output in a sheet
    let cmds = h.core.with_state(|s| mmux_model::registry::route_click(s, "toast.hook.show:quiet", 1)).unwrap();
    assert_eq!(cmds[0].to_string(), "hooks show quiet");
    h.core.command("hooks show quiet");
    until("show sheet", LOAD, || sheet(&h)["hook"] == "quiet");
    assert_eq!(sheet(&h)["output"], json!(["nope"]));
    assert_eq!(sheet(&h)["status"], "Exited with status 2");
    h.core.command("hooks press esc");
    until("closed", LOAD, || sheet(&h).is_null());
}

#[test]
fn timeout_and_cancel_kill_the_whole_process_group() {
    let h = core_with(
        r#"
[[hook]]
name = "slow"
on = "startup"
run = "sleep 600 & echo $! > $T/slow.pid; wait"
timeout = "1s"

[[hook]]
name = "stuck"
on = "unlock"
run = "sleep 600 & echo $! > $T/stuck.pid; echo waiting for key; wait"
"#,
    );
    let pid = pid_in(&h.dir.path().join("slow.pid"));
    until("timed out", LOAD, || sheet(&h)["state"] == "failed");
    assert_eq!(sheet(&h)["status"], "Timed out after 1 s");
    until("background child killed", Duration::from_secs(20), || !alive(pid));
    h.core.command("hooks press skip");
    until("closed", LOAD, || sheet(&h).is_null());
    assert_eq!(runs(&h, "slow")[0]["result"], "timeout");

    h.core.command("hooks run stuck");
    let pid = pid_in(&h.dir.path().join("stuck.pid"));
    until("running", LOAD, || sheet(&h)["hook"] == "stuck" && sheet(&h)["output"] == json!(["waiting for key"]));
    h.core.command("hooks press esc"); // Esc on a running sheet = Cancel
    until("cancelled", LOAD, || runs(&h, "stuck").first().is_some_and(|r| r["result"] == "cancelled"));
    until("child killed", Duration::from_secs(20), || !alive(pid));
    assert!(sheet(&h).is_null());
    assert!(mmux_ffi::hooks::live_pgids(&h.core).is_empty());
}

#[test]
fn quit_kills_running_hook_processes() {
    let h = core_with(
        r#"
[[hook]]
name = "forever"
on = "startup"
run = "sleep 600 & echo $! > $T/f.pid; wait"
timeout = "0"
"#,
    );
    let pid = pid_in(&h.dir.path().join("f.pid"));
    assert!(alive(pid));
    h.core.shutdown();
    until("killed on quit", LOAD, || !alive(pid));
}

#[test]
fn resume_from_the_macs_reports_fires_once_per_return() {
    let h = core_with(
        r#"
[[hook]]
name = "key"
on = "resume"
idle_after = "2h"
ui = "none"
run = "echo touched >> $T/count"
"#,
    );
    let count = || std::fs::read_to_string(h.dir.path().join("count")).map(|s| s.lines().count()).unwrap_or(0);
    // away 30 min: below the threshold
    h.core.command("system active 1800");
    // locked for 3 h, slept: wake while locked fires nothing; the unlock is the return
    h.core.command("system lock");
    h.core.command("system wake 10500");
    h.core.command("system unlock 10800");
    until("resume ran", LOAD, || runs(&h, "key").len() == 1);
    // the first key press after unlock (HID idle covers the whole absence): same return
    h.core.command("system active 10810");
    let queued = h.core.recent_events().into_iter().filter(|e| e["type"] == "hooks" && e["hook"] == "key" && e["queued"] == true).count();
    assert_eq!(queued, 1, "one return, one run");
    assert_eq!(count(), 1);
    assert_eq!(runs(&h, "key")[0]["event"], "resume");
    let raised: Vec<Value> = h.core.recent_events().into_iter().filter(|e| e["type"] == "hooks" && e.get("raised").is_some()).collect();
    assert!(raised.iter().any(|e| e["raised"] == "unlock" && e["away_ms"] == 10_800_000), "{raised:?}");
}

#[test]
fn js_hook_runs_shell_streams_into_its_sheet_and_key_bindings_get_mmux_sh() {
    let h = core_with(
        r#"
[[hook]]
name = "ticket"
on = "startup"
ui = "sheet"
title = "Refreshing tickets"
js = """
const r = await mmux.sh.run("echo kinit: ok; exit 3", { onOutput: (t) => console.log("seen " + t.trim()) });
mmux.ui.sheet({ message: "exit " + r.code });
return r.code === 3 && r.stdout.trim() === "kinit: ok";
"""
then = ["say js hook ok"]
"#,
    );
    until("js hook ok", LOAD, || h.core.with_state(|s| s.say.as_deref() == Some("js hook ok")));
    let r = runs(&h, "ticket");
    assert_eq!(r[0]["result"], "ok", "{r:?}");
    // a key binding / `js` command: mmux.sh.run + its own sheet, closed when the run ends
    h.core.command(r#"js 'const s = mmux.ui.sheet({title: "Pick", buttons: ["Yes", {id: "no", label: "No", primary: true}]}); s.output((await mmux.sh.run("printf hello")).stdout + String.fromCharCode(10)); const b = await s.wait(); await mmux.commands.run("say picked " + b)'"#);
    until("js sheet", LOAD, || sheet(&h)["title"] == "Pick" && sheet(&h)["output"] == json!(["hello"]));
    assert_eq!(buttons(&h), vec!["yes", "no"]);
    let click = h.core.with_state(|s| mmux_model::registry::route_click(s, "sheet.hook.button:no", 1)).unwrap();
    h.core.dispatch(mmux_model::store::Intent::Commands { commands: click });
    until("picked", LOAD, || h.core.with_state(|s| s.say.as_deref() == Some("picked no")));
    until("its sheet closed with the run", LOAD, || sheet(&h).is_null());
}

#[test]
fn apps_can_never_run_mmux_sh_or_hooks() {
    let grants: BTreeSet<mmux_fleet::Grant> = [mmux_fleet::Grant::UiCommands].into_iter().collect();
    for c in [r#"js 'await mmux.sh.run("id")'"#, "js-file x.js", "hooks run security-key", "say hi; hooks run security-key"] {
        let r = mmux_ffi::app_commands::check("gh-prs", &grants, &[c.to_string()]);
        let e = r.expect_err(c);
        assert_eq!(e.reason, "denied", "{c}: {e:?}");
    }
    assert!(mmux_ffi::app_commands::check("gh-prs", &grants, &["say hi".into()]).is_ok());
}

#[test]
fn ctl_lists_runs_and_logs_hooks() {
    let h = core_with(
        r#"
[[hook]]
name = "k"
on = ["startup", "resume"]
idle_after = "30m"
ui = "none"
blocks = "connect"
run = "true"
"#,
    );
    until("startup run", LOAD, || runs(&h, "k").len() == 1);
    let l = h.core.ctl(json!({"id": 1, "cmd": "hooks", "args": {"op": "list"}}));
    let row = &l["result"][0];
    assert_eq!((row["name"].as_str(), row["blocks"].as_str(), row["action"].as_str(), row["idle_after"].as_u64()), (Some("k"), Some("connect"), Some("run"), Some(1800)));
    assert_eq!(row["last"]["result"], "ok");
    // run waits for the result
    let r = h.core.ctl(json!({"id": 2, "cmd": "hooks", "args": {"op": "run", "name": "k"}}));
    assert_eq!(r["result"]["result"], "ok", "{r}");
    assert_eq!(runs(&h, "k").len(), 2);
    let bad = h.core.ctl(json!({"id": 3, "cmd": "hooks", "args": {"op": "run", "name": "zzz"}}));
    assert!(bad["error"].as_str().unwrap().contains("no hook `zzz` (hooks: k)"), "{bad}");
}

#[test]
fn host_connect_hooks_fire_for_matching_hosts_with_their_name() {
    let h = core_with(
        r#"
[[hook]]
name = "hello"
on = "host-connect"
when = "host == 'atlas'"
ui = "none"
run = "echo $MMUX_HOOK_EVENT $MMUX_HOOK_HOST >> $T/hello"
"#,
    );
    let f = h.dir.path().join("hello");
    until("atlas connect hook", LOAD, || std::fs::read_to_string(&f).is_ok_and(|s| s.contains("host-connect atlas")));
    assert_eq!(std::fs::read_to_string(&f).unwrap().lines().count(), 1, "only atlas matches");
    let skipped = h.core.recent_events().into_iter().filter(|e| e["type"] == "hooks" && e["skip"] == "when").count();
    assert!(skipped >= 1, "the other hosts were skipped by `when`");
}

#[test]
fn host_disconnect_fires_once_as_soon_as_reconnect_starts() {
    use mmux_model::store::{ConnState, Intent};
    let h = core_with(r#"
[[hook]]
name = "drop"
on = "host-disconnect"
when = "host == 'atlas'"
ui = "none"
run = "true"
"#);
    let atlas = || h.core.with_state(|s| s.host_by_name("atlas").filter(|id| s.hosts[id].state == ConnState::Connected));
    until("atlas live", LOAD, || atlas().is_some());
    let host_id = atlas().unwrap();
    let set = |state| h.core.dispatch(Intent::HostUpdate { host_id, name: "atlas".into(), state, latency_ms: None, local: false });
    set(ConnState::Reconnecting);
    until("drop hook fired", LOAD, || runs(&h, "drop").len() == 1);
    set(ConnState::Reconnecting);
    set(ConnState::Failed);
    assert_eq!(h.core.recent_events().iter().filter(|e| e["hook"] == "drop" && e["queued"] == true).count(), 1);
}

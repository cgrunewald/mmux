//! Command connector (§7): wrappers like corp-ssh, `tailscale ssh`, `aws ssm`,
//! `kubectl exec`. Templates for stream / exec / optional upload (see
//! [`super::template`]), `before` steps (optionally interactive), `reauth_on`
//! rules and `session_ttl`, with prepare shared per connector name.

use std::{collections::BTreeMap, io::Write, time::Duration};

use async_trait::async_trait;
use bytes::Bytes;

use super::{
    classify::{self, ReauthRule},
    config::{BeforeStep, HostConfig},
    prepare::{Need, PrepareCache},
    process, template, Class, Connector, Failure, Output, PromptUi, StepState, Stream, REMOTE_MMUXD,
};

#[derive(Debug, Clone)]
pub struct CommandConnector {
    /// `[connectors.X]` key; the shared-prepare key.
    pub name: String,
    pub host: HostConfig,
    pub before: Vec<BeforeStep>,
    pub stream: String,
    pub exec: String,
    pub upload: Option<String>,
    pub rules: Vec<ReauthRule>,
    pub session_ttl: Option<Duration>,
}

impl CommandConnector {
    pub fn vars(&self) -> template::Vars {
        let user = self.host.user.clone().or_else(|| std::env::var("USER").ok()).unwrap_or_default();
        let mut v = template::Vars::default()
            .set("target", &self.host.target)
            .set("user", user)
            .set("remote_mmuxd", self.host.remote_mmuxd.as_deref().unwrap_or(REMOTE_MMUXD));
        v.host = self.host.template_fields();
        v
    }

    fn expand(&self, tpl: &str, v: &template::Vars, stage: &str) -> Result<String, Failure> {
        template::expand(tpl, v).map_err(|e| Failure::new(stage, format!("[connectors.{}]: {e}", self.name)))
    }

    /// The exact shell lines this connector would run (for `mmux host test`).
    pub fn stream_line(&self) -> Result<String, Failure> { self.expand(&self.stream, &self.vars(), "stream") }

    pub fn exec_line(&self, argv: &[&str]) -> Result<String, Failure> {
        let v = self.vars().set("cmd", template::remote_join(argv));
        self.expand(&self.exec, &v, "exec")
    }
}

/// Run `before` steps in order; the first failure stops.
pub async fn run_before(steps: &[BeforeStep], ui: &dyn PromptUi) -> Result<(), Failure> {
    for (i, s) in steps.iter().enumerate() {
        let label = s.name.clone().unwrap_or_else(|| s.run.clone());
        // the step's name only: `run` may carry secrets
        let step = s.name.clone().unwrap_or_else(|| format!("#{}", i + 1));
        tracing::debug!(step = %step, interactive = s.interactive, "before step: running");
        ui.step(&label, StepState::Running);
        let (code, stderr) = if s.interactive {
            match ui.run_interactive(&s.run, &BTreeMap::new()).await {
                Ok(c) => (c, String::new()),
                Err(e) => {
                    tracing::warn!(step = %step, err = %e, "before step: interactive run failed");
                    ui.step(&label, StepState::Failed);
                    return Err(Failure::io("prepare", &e));
                }
            }
        } else {
            let out = process::run(process::sh(&s.run), None, "prepare").await?;
            for l in out.stdout_str().lines().chain(out.stderr.lines()) {
                ui.log(l);
            }
            (out.status, out.stderr)
        };
        if code != 0 {
            tracing::warn!(step = %step, status = code, "before step failed");
            ui.step(&label, StepState::Failed);
            let mut f = Failure::exit("prepare", code, stderr);
            f.message = format!("before step `{}` exited {code}", s.run);
            return Err(f);
        }
        ui.step(&label, StepState::Ok);
    }
    Ok(())
}

#[async_trait]
impl Connector for CommandConnector {
    fn kind(&self) -> &'static str { "command" }

    async fn prepare(&self, ui: &super::Ui, need: Need) -> Result<(), Failure> {
        if self.before.is_empty() {
            return Ok(());
        }
        let ran = PrepareCache::global()
            .run(&format!("command:{}", self.name), self.session_ttl, need, || run_before(&self.before, &**ui))
            .await?;
        if !ran {
            ui.log(&format!("prepare for [connectors.{}] shared/cached", self.name));
        }
        Ok(())
    }

    async fn exec(&self, argv: &[&str], stdin: Option<Bytes>) -> Result<Output, Failure> {
        let line = self.exec_line(argv)?;
        process::run(process::sh(&line), stdin, "exec").await
    }

    async fn upload(&self, data: Bytes, dst: &str) -> Result<(), Failure> {
        let Some(tpl) = &self.upload else {
            let script = format!("cat > {}", super::remote_path_arg(dst));
            self.exec(&["sh", "-c", &script], Some(data)).await?.check("upload")?;
            return Ok(());
        };
        let mut tmp = tempfile_in_tmp().map_err(|e| Failure::io("upload", &e))?;
        tmp.1.write_all(&data).map_err(|e| Failure::io("upload", &e))?;
        tmp.1.flush().map_err(|e| Failure::io("upload", &e))?;
        // scp-style remote paths are relative to the remote home: drop `~/`.
        let rdst = dst.strip_prefix("~/").unwrap_or(dst);
        let v = self.vars().set("src", tmp.0.to_string_lossy()).set("dst", rdst);
        let line = self.expand(tpl, &v, "upload")?;
        let out = process::run(process::sh(&line), None, "upload").await;
        if let Err(e) = std::fs::remove_file(&tmp.0) {
            tracing::debug!(err = %e, "upload: temp file not removed");
        }
        out?.check("upload")?;
        Ok(())
    }

    async fn open_stream(&self, _ui: &super::Ui) -> Result<Stream, Failure> {
        let line = self.stream_line()?;
        process::spawn_stream(process::sh(&line), format!("[connectors.{}] {}", self.name, self.host.target), "stream")
    }

    fn session_ttl(&self) -> Option<Duration> { self.session_ttl }

    fn classify(&self, f: &Failure) -> Class { classify::classify_command(&self.rules, f) }

    fn has_prepare(&self) -> bool { !self.before.is_empty() }
}

/// A private (0600) temp file.
fn tempfile_in_tmp() -> std::io::Result<(std::path::PathBuf, std::fs::File)> {
    use std::os::unix::fs::OpenOptionsExt;
    let dir = std::env::temp_dir();
    for i in 0..100u32 {
        let p = dir.join(format!("mmux-upload-{}-{}-{i}", std::process::id(), nanos()));
        match std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&p) {
            Ok(f) => return Ok((p, f)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other("no temp file"))
}

fn nanos() -> u128 { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0) }

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connector::{config::Config, ui::ScriptedUi};

    fn conn(cfg: &str, host: &str) -> CommandConnector {
        let c = Config::parse(cfg).unwrap();
        let h = c.host(host);
        match c.connector(&h.connect).unwrap() {
            crate::connector::ConnectorConfig::Command { before, stream, exec, upload, reauth_on, session_ttl } => {
                CommandConnector {
                    name: h.connect.clone(),
                    host: h,
                    before,
                    stream,
                    exec,
                    upload,
                    rules: classify::parse_rules(&reauth_on).unwrap(),
                    session_ttl,
                }
            }
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn exec_upload_stream_via_local_wrapper() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().display();
        // "wrapper" = run the remote command line with sh in a fake home
        let cfg = format!(
            r#"
[hosts.box]
connect = "wrap"
target = "box-1"
zone = "z9"
[connectors.wrap]
kind = "command"
before = ["echo prepared >> {d}/log", {{ run = "echo two >> {d}/log", name = "second step" }}]
stream = "cd {d} && HOME={d} sh -c 'echo {{target}}:{{host.zone}}; exec cat'"
exec   = "cd {d} && HOME={d} sh -c {{cmd}}"
upload = "cp {{src}} {d}/{{dst}}"
reauth_on = ["exit:3 && stderr~=expired"]
session_ttl = "1h"
"#
        );
        let c = conn(&cfg, "box");
        let sui = std::sync::Arc::new(ScriptedUi::default());
        let ui: crate::connector::Ui = sui.clone();
        c.prepare(&ui, Need::Cached).await.unwrap();
        c.prepare(&ui, Need::Cached).await.unwrap(); // cached: no second run
        assert_eq!(std::fs::read_to_string(dir.path().join("log")).unwrap(), "prepared\ntwo\n");
        assert!(sui.events().iter().any(|e| e == "step second step Ok"), "{:?}", sui.events());

        let out = c.exec(&["sh", "-c", "printf '%s,' \"$0\" ~", "a 'q' b"], None).await.unwrap();
        assert_eq!(out.stdout_str(), format!("a 'q' b,{d},"));
        c.upload(Bytes::from_static(b"payload"), "~/up.bin").await.unwrap();
        assert_eq!(std::fs::read(dir.path().join("up.bin")).unwrap(), b"payload");

        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let st = c.open_stream(&ui).await.unwrap();
        let (r, mut w) = tokio::io::split(st.io);
        let mut lines = BufReader::new(r).lines();
        assert_eq!(lines.next_line().await.unwrap().unwrap(), "box-1:z9");
        w.write_all(b"echo\n").await.unwrap();
        assert_eq!(lines.next_line().await.unwrap().unwrap(), "echo");

        let f = Failure::exit("stream", 3, "token expired");
        assert_eq!(c.classify(&f), Class::Reauth);
        assert_eq!(c.classify(&Failure::exit("stream", 255, "timeout")), Class::Retry);
    }

    #[tokio::test]
    async fn before_failure_stops() {
        let cfg = r#"
[hosts.b]
connect = "w2"
[connectors.w2]
before = ["exit 0", "echo nope >&2; exit 4", "touch /should-not-run"]
stream = "cat"
exec = "sh -c {cmd}"
"#;
        let c = conn(cfg, "b");
        let sui = std::sync::Arc::new(ScriptedUi::default());
        let ui: crate::connector::Ui = sui.clone();
        let e = c.prepare(&ui, Need::Cached).await.unwrap_err();
        assert_eq!((e.exit, e.stderr.as_str()), (Some(4), "nope\n"));
        assert!(e.to_string().contains("exited 4"), "{e}");
        assert!(!sui.events().iter().any(|e| e.contains("should-not-run")));
    }

    /// F14: the spec's AWS SSM templates verbatim (`command='{cmd}'`,
    /// `command='{remote_mmuxd} bridge'`) work through a fake `aws` that, like
    /// SSM, hands the `command=` parameter to a shell on the "instance".
    #[tokio::test]
    async fn spec_ssm_templates_with_fake_aws() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().display();
        std::fs::create_dir_all(dir.path().join("home/.local/bin")).unwrap();
        std::fs::write(dir.path().join("home/.local/bin/mmuxd"), "#!/bin/sh\necho \"bridge-ran:$*\"\n").unwrap();
        std::fs::write(
            dir.path().join("aws"),
            format!(
                "#!/bin/sh\n[ \"$1 $2\" = \"ssm start-session\" ] || exit 9\nwhile [ $# -gt 0 ]; do case $1 in --target) t=$2; shift;; --parameters) p=$2; shift;; esac; shift; done\n[ \"$t\" = i-0abc ] || exit 8\nexec env HOME={d}/home sh -c \"${{p#command=}}\"\n"
            ),
        )
        .unwrap();
        std::process::Command::new("chmod").arg("755").arg(dir.path().join("aws")).arg(dir.path().join("home/.local/bin/mmuxd")).status().unwrap();
        let cfg = format!(
            r#"
[hosts.ec2]
connect = "aws-ssm"
target = "i-0abc"
[connectors.aws-ssm]
kind = "command"
stream = "PATH={d}:$PATH; aws ssm start-session --target {{target}} --document-name AWS-StartInteractiveCommand --parameters command='{{remote_mmuxd}} bridge'"
exec   = "PATH={d}:$PATH; aws ssm start-session --target {{target}} --document-name AWS-StartInteractiveCommand --parameters command='{{cmd}}'"
"#
        );
        let c = conn(&cfg, "ec2");
        // the real probe script (single quotes, $(), pipes) round-trips
        let out = c.exec(&["sh", "-c", crate::bootstrap::PROBE_SCRIPT], None).await.unwrap();
        assert!(out.success(), "{}", out.stderr);
        let p = crate::bootstrap::parse_probe(&out.stdout_str());
        assert!(!p.uname.is_empty(), "{}", out.stdout_str());
        assert_eq!(p.version.as_deref(), Some("bridge-ran:--version"));
        // nasty argv
        let out = c.exec(&["printf", "%s|", "it's", "a \"b\" $HOME `x`"], None).await.unwrap();
        assert_eq!(out.stdout_str(), "it's|a \"b\" $HOME `x`|");
        // default upload (exec + cat > dst) into the "instance" home
        c.upload(Bytes::from_static(b"bin"), "~/.local/bin/mmuxd.new").await.unwrap();
        assert_eq!(std::fs::read(dir.path().join("home/.local/bin/mmuxd.new")).unwrap(), b"bin");
        // stream: ~ expands on the instance
        use tokio::io::{AsyncBufReadExt, BufReader};
        let ui: crate::connector::Ui = std::sync::Arc::new(ScriptedUi::default());
        let st = c.open_stream(&ui).await.unwrap();
        let mut lines = BufReader::new(st.io).lines();
        assert_eq!(lines.next_line().await.unwrap().unwrap(), "bridge-ran:bridge");
    }
}

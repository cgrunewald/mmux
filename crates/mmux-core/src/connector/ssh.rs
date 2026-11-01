//! Built-in ssh connector (§7): the system `/usr/bin/ssh -T` with keepalives,
//! so `~/.ssh/config`, agents, ProxyJump and ControlMaster all just work.
//!
//! stream: `ssh -T -o ServerAliveInterval=15 -o ServerAliveCountMax=3 [args] target -- '~/.local/bin/mmuxd' bridge`
//! exec:   `ssh -T [same opts] target -- <remote-quoted argv>`

use async_trait::async_trait;
use bytes::Bytes;

use super::{classify, process, template, Class, Connector, Failure, Output, Stream, REMOTE_MMUXD};

#[derive(Debug, Clone)]
pub struct SshConnector {
    /// ssh binary (default `/usr/bin/ssh`, `$MMUX_SSH` overrides).
    pub ssh: String,
    pub target: String,
    /// Extra ssh options (connector `args` then host `ssh_args`).
    pub args: Vec<String>,
    pub remote_mmuxd: String,
    pub keepalive_secs: u32,
}

impl SshConnector {
    pub fn new(target: impl Into<String>, args: Vec<String>) -> Self {
        Self {
            ssh: std::env::var("MMUX_SSH").unwrap_or_else(|_| "/usr/bin/ssh".into()),
            target: target.into(),
            args,
            remote_mmuxd: REMOTE_MMUXD.into(),
            keepalive_secs: 15,
        }
    }

    /// Full argv for a remote command line.
    pub fn argv(&self, remote_cmdline: &str) -> Vec<String> {
        // ssh keeps the FIRST value of an option, so defaults only go in
        // when the user's args don't set them.
        let has = |k: &str| self.args.iter().any(|a| a.to_ascii_lowercase().contains(&k.to_ascii_lowercase()));
        let mut v = vec![self.ssh.clone(), "-T".into()];
        if !has("ServerAliveInterval") {
            v.extend(["-o".into(), format!("ServerAliveInterval={}", self.keepalive_secs)]);
        }
        if !has("ServerAliveCountMax") {
            v.extend(["-o".into(), "ServerAliveCountMax=3".into()]);
        }
        v.extend(self.args.iter().cloned());
        v.push(self.target.clone());
        v.push("--".into());
        v.push(remote_cmdline.into());
        v
    }

    fn command(&self, remote_cmdline: &str) -> tokio::process::Command {
        let argv = self.argv(remote_cmdline);
        let mut c = tokio::process::Command::new(process::program(&argv[0]));
        c.args(&argv[1..]);
        process::prepare_cmd(&mut c);
        c
    }
}

#[async_trait]
impl Connector for SshConnector {
    fn kind(&self) -> &'static str { "ssh" }

    async fn prepare(&self, _ui: &super::Ui, _need: super::Need) -> Result<(), Failure> { Ok(()) }

    async fn exec(&self, argv: &[&str], stdin: Option<Bytes>) -> Result<Output, Failure> {
        process::run(self.command(&template::remote_join(argv)), stdin, "exec").await
    }

    async fn open_stream(&self, _ui: &super::Ui) -> Result<Stream, Failure> {
        let line = template::remote_join(&[self.remote_mmuxd.as_str(), "bridge"]);
        process::spawn_stream(self.command(&line), format!("ssh {}", self.target), "stream")
    }

    fn classify(&self, f: &Failure) -> Class { classify::classify_ssh(f) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argv_shape() {
        let s = SshConnector { ssh: "/usr/bin/ssh".into(), ..SshConnector::new("atlas", vec!["-F".into(), "/x/ssh_config".into()]) };
        assert_eq!(
            s.argv(&template::remote_join(&[REMOTE_MMUXD, "bridge"])),
            [
                "/usr/bin/ssh",
                "-T",
                "-o",
                "ServerAliveInterval=15",
                "-o",
                "ServerAliveCountMax=3",
                "-F",
                "/x/ssh_config",
                "atlas",
                "--",
                "~/.local/bin/mmuxd bridge"
            ]
        );
        let s = SshConnector { ssh: "ssh".into(), ..SshConnector::new("atlas", vec!["-o".into(), "ServerAliveInterval=1".into()]) };
        assert_eq!(s.argv("x"), ["ssh", "-T", "-o", "ServerAliveCountMax=3", "-o", "ServerAliveInterval=1", "atlas", "--", "x"]);
    }

    /// A fake `ssh` that runs the remote command line locally proves the
    /// quoting: what the remote shell sees is exactly our argv.
    #[tokio::test]
    async fn exec_through_fake_ssh() {
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("ssh");
        // last arg is the remote command line; run it with sh like sshd would
        std::fs::write(&fake, "#!/bin/sh\nfor a; do last=$a; done\nexec /bin/sh -c \"$last\"\n").unwrap();
        std::fs::set_permissions(&fake, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let s = SshConnector { ssh: fake.to_string_lossy().into(), ..SshConnector::new("h", vec![]) };
        let out = s.exec(&["sh", "-c", "printf '%s|' \"$0\" \"$1\"", "it's", "a b"], None).await.unwrap();
        assert_eq!(out.stdout_str(), "it's|a b|");
        let out = s.exec(&["cat"], Some(Bytes::from_static(b"stdin ok"))).await.unwrap();
        assert_eq!(out.stdout_str(), "stdin ok");
        let out = s.exec(&["sh", "-c", "echo oops >&2; exit 7"], None).await.unwrap();
        assert_eq!((out.status, out.stderr.as_str()), (7, "oops\n"));
        // upload via default `cat > dst`
        let dst = dir.path().join("up load.bin");
        s.upload(Bytes::from_static(b"\x00\x01binary"), dst.to_str().unwrap()).await.unwrap();
        assert_eq!(std::fs::read(&dst).unwrap(), b"\x00\x01binary");
    }
}

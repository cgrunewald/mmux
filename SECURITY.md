# Security policy

## Reporting a vulnerability

Report vulnerabilities privately through GitHub:
**[Security → Report a vulnerability](https://github.com/cgrunewald/mmux/security/advisories/new)**.

Do not open a public issue, pull request or discussion for a security problem.

Include the affected version (`mmux --version`, or the app's About window), the platform, steps to reproduce,
and what an attacker gains. You will get an acknowledgement within a few days. Once a fix ships, the advisory
is published with credit to you unless you prefer otherwise.

## Supported versions

Only the latest release receives security fixes. mmux is pre-1.0, so update to the newest release
before reporting.

## Scope

In scope: the mmux app, the `mmux` CLI and daemon (`mmuxd`), the remote daemon bootstrap and its hash checks,
the QUIC/ssh transports, the relay, the plugin and fleet-app sandboxes and grants, and `mmux ctl`
approvals.

Out of scope: vulnerabilities in third-party components that are already fixed upstream (see THIRD_PARTY.md),
issues that need an already-compromised machine or account, and denial of service against your own local
daemon.

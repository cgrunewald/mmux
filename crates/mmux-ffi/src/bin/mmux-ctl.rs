//! `mmux-ctl`: drive the running app over its socket ([`mmux_ffi::ctl_cli`]; also `mmux ctl`).

fn main() {
    mmux_ffi::ctl_cli::run(std::env::args().skip(1).collect())
}

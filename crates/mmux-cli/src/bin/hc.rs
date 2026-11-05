//! `hc`: herdr-core's CLI subset over mmuxd (docs/hc.md). Installed beside `mmux`.

#[path = "../hc/mod.rs"]
mod hc;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(hc::main(args));
}

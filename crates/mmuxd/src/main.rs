//! `mmuxd`: the per-machine daemon's entry point; everything lives in [`mmuxd::cli`].
//! The single `mmux` binary (R-SINGLE) runs the same code as `mmux daemon …` or when
//! invoked through the `mmuxd` link.

fn main() {
    let args: Vec<String> = std::env::args().collect();
    // a `mmux` link to this stand-alone binary still serves `mmux open` (dev/test setups)
    let as_mmux = args.first().and_then(|a| std::path::Path::new(a).file_name()).is_some_and(|n| n == "mmux");
    if as_mmux && args.get(1).map(String::as_str) == Some("open") {
        std::process::exit(mmuxd::open::cli(&args[2..]));
    }
    let code = mmuxd::cli::run(args);
    // stdin reads on a blocking thread would keep the runtime alive.
    std::process::exit(code);
}

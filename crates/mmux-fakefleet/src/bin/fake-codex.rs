//! `fake-codex` (bead f50): the Codex stand-in; the code is shared with `fake-claude`
//! (see that file for flags, env and keys).

#[path = "fake-claude.rs"]
mod fake;

fn main() { fake::run(fake::Kind::Codex) }

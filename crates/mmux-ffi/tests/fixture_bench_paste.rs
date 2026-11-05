//! The fixture's bench pane and the first paste into it (os-e2e / the paste UX sweep saw the start of the
//! pasted path go missing). Not paste or bracketing: no fixture string has an unterminated escape, and the
//! bytes typed arrive whole. The fixture's scripted "done" line (DECSC, row 999, concealed text, DECRC) was
//! longer than a narrow pane: it wrapped on the last row and scrolled the screen, so DECRC put the cursor a
//! row below the prompt, in the middle of the concealed "…done" remnant. The prompt scrolled away and the
//! path's echo landed after concealed cells, glued to them ("on/var/…" in read-pane, a blank gap on screen).
//! With the prompt on the last row (a short pane) it also overwrote the prompt itself. The script now prints
//! its (still concealed) line over the prompt row and the prompt again below it, like the program would: no
//! cursor save / restore.
use mmux_vt::{Terminal, TextRange};

fn bench() -> (String, Vec<String>) {
    let p = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/three-hosts.json");
    let fx: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap();
    let b = &fx["panes"]["bench"];
    let script = b["script"].as_array().unwrap().iter().map(|s| s["text"].as_str().unwrap().to_string()).collect();
    (b["output"].as_str().unwrap().to_string(), script)
}

#[test]
fn first_paste_into_the_bench_pane_follows_its_prompt() {
    let (out, script) = bench();
    // os-e2e's 900×620 window gives bench 21 columns; check a range of narrow and normal widths
    for cols in [12u16, 21, 23, 24, 30, 60] {
        let mut t = Terminal::new(cols, 11, 1000).unwrap();
        // exactly what the fixture feeds (crates/mmux-ffi/src/fixture.rs: clear, output, then the script)
        t.feed(b"\x1b[H\x1b[2J");
        t.feed(mmux_ffi::fixture::crlf(&out).as_bytes());
        for s in &script {
            t.feed(mmux_ffi::fixture::crlf(s).as_bytes());
        }
        // the fake shell echoes each typed byte; a bracketed paste's markers are echoed too
        let path = "/var/folders/d2/T/mmux-fake-paste-1/pasted.png ";
        t.feed(format!("\x1b[200~{path}\x1b[201~").as_bytes());
        let text = t.text(TextRange::Viewport);
        let flat: String = text.split('\n').collect();
        assert!(flat.contains(path.trim()), "{cols} cols: the path arrives whole: {text:?}");
        let i = flat.find("/var/").unwrap();
        let before = flat[..i].trim_end_matches(' ');
        assert!(before.ends_with('❯'), "{cols} cols: the path follows the prompt, got {:?}", &flat[i.saturating_sub(12)..i + 5]);
    }
}

//! PaneFrame building + dirty-row coalescing (D16, Q1 I/O).
mod common;
use common::*;
use std::time::{Duration, Instant};

use mmux_ffi::panes::PaneTerm;

#[test]
fn first_frame_is_full_then_only_dirty_rows() {
    let mut t = PaneTerm::new(20, 5);
    t.feed(b"hello\r\nworld");
    let f = t.frame("H/P").unwrap();
    assert!(f.full);
    assert_eq!(f.lines.len(), 5);
    assert_eq!(f.lines[0].runs[0].t.trim_end(), "hello");
    assert!(t.frame("H/P").is_none(), "nothing changed → no frame");
    t.feed(b"\x1b[3;1Hthird");
    let f = t.frame("H/P").unwrap();
    assert!(!f.full);
    let ys: Vec<u16> = f.lines.iter().map(|l| l.y).collect();
    assert!(ys.contains(&2), "{ys:?}");
    assert!(!ys.contains(&0) && !ys.contains(&4), "{ys:?}");
    assert_eq!(f.seq, 2);
}

#[test]
fn coalesces_rows_between_frames() {
    let mut t = PaneTerm::new(20, 6);
    let _ = t.frame("x");
    // many writes to rows 1 and 4 between two frames → one frame with both rows
    for i in 0..100 {
        t.feed(format!("\x1b[2;1Ha{i}\x1b[5;1Hb{i}").as_bytes());
    }
    let f = t.frame("x").unwrap();
    let ys: Vec<u16> = f.lines.iter().map(|l| l.y).collect();
    assert!(ys.contains(&1) && ys.contains(&4), "{ys:?}");
    let row1 = f.lines.iter().find(|l| l.y == 1).unwrap();
    assert!(row1.runs[0].t.starts_with("a99"));
}

#[test]
fn styles_runs_and_wide_chars() {
    let mut t = PaneTerm::new(20, 2);
    t.feed("\x1b[1;31mred\x1b[0m ok 你好".as_bytes());
    let f = t.frame("x").unwrap();
    let row = &f.lines[0];
    let red = row.runs.iter().find(|r| r.t == "red").unwrap();
    let st = &f.styles[red.s as usize];
    assert!(st.fg.is_some() && st.flags & mmux_ffi::style_flags::BOLD != 0);
    let wide = row.runs.iter().find(|r| r.wide).unwrap();
    assert_eq!(wide.t, "你好");
    assert_eq!(wide.w, 4);
    assert_eq!(wide.x, 7);
    // runs tile the row
    let mut x = 0;
    for r in &row.runs {
        assert_eq!(r.x, x);
        x += r.w;
    }
    assert_eq!(x, 20);
    assert_eq!(f.cursor.style, "block");
}

#[test]
fn frame_rate_is_bounded_under_flood() {
    let h = fixture();
    let c = &h.core;
    let st: serde_json::Value =
        serde_json::from_str(&c.state_json(Some("focused_pane")).unwrap()).unwrap();
    let pane = st.as_str().unwrap().to_string();
    until("initial frames", Duration::from_secs(5), || {
        !h.obs.rec.lock().unwrap().frames.is_empty()
    });
    std::thread::sleep(Duration::from_millis(100));
    let before = h.obs.rec.lock().unwrap().frames.len();
    // flood the pane: 300 writes in a tight loop through the fake shell's echo
    let t0 = Instant::now();
    for i in 0..300 {
        c.paste(Some(&pane), &format!("line {i}\r")).unwrap();
    }
    c.wait_for(
        &format!("pane('{pane}').text =~ /line 299/"),
        Duration::from_secs(10),
    )
    .unwrap();
    std::thread::sleep(Duration::from_millis(50));
    let el = t0.elapsed().as_secs_f64();
    let n = h.obs.rec.lock().unwrap().frames.len() - before;
    let max = (el * 120.0).ceil() as usize + 4; // ≤120 Hz per pane (+ the other panes' idle)
    assert!(n <= max, "{n} frames in {el:.3}s (max {max})");
    assert!(n >= 1);
    // last frame of the pane shows the last line
    let key = h
        .obs
        .rec
        .lock()
        .unwrap()
        .frames
        .iter()
        .rev()
        .find(|f| {
            f.lines
                .iter()
                .any(|l| l.runs.iter().any(|r| r.t.contains("line 299")))
        })
        .is_some();
    assert!(key, "coalesced frames still deliver the final content");
}

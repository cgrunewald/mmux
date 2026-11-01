use mmux_vt::*;

fn term(cols: u16, rows: u16) -> Terminal {
    Terminal::new(cols, rows, 1000).unwrap()
}

/// Everything the snapshot invariant must preserve.
#[derive(Debug, PartialEq)]
struct Observed {
    viewport: String,
    history: String,
    scrollback_rows: usize,
    cells: Vec<Vec<Cell>>,
    cursor: Cursor,
    modes: Modes,
    title: Option<String>,
    pwd: Option<String>,
    images: Vec<ImagePlacement>,
}

/// A never-written cell ("") and a written space (" ") look identical; the
/// formatter writes spaces for interior blanks, so compare them as equal.
fn norm(mut c: Cell) -> Cell {
    if c.text == " " {
        c.text.clear();
    }
    c
}

fn observe(t: &mut Terminal) -> Observed {
    let f = t.render_full();
    Observed {
        viewport: t.text(TextRange::Viewport),
        history: t.text(TextRange::Scrollback { last_n: usize::MAX }),
        scrollback_rows: t.scrollback_rows(),
        cells: f.rows_data.into_iter().map(|r| r.cells.into_iter().map(norm).collect()).collect(),
        cursor: t.cursor(),
        modes: t.modes(),
        title: t.title(),
        pwd: t.pwd(),
        images: t.images(),
    }
}

fn roundtrip(cols: u16, rows: u16, input: &[u8]) -> (Terminal, Terminal) {
    let mut a = term(cols, rows);
    a.feed(input);
    let snap = a.snapshot_vt(true);
    let mut b = term(cols, rows);
    b.feed(&snap);
    let (oa, ob) = (observe(&mut a), observe(&mut b));
    assert_same(oa, ob, &snap);
    // Continuing to print after attach behaves the same.
    let tail = b"\x1b[0mTAIL\r\nmore text that is long enough to wrap around the edge\r\n";
    a.feed(tail);
    b.feed(tail);
    assert_eq!(observe(&mut a), observe(&mut b), "state diverged after continuing output");
    (a, b)
}

fn assert_same(oa: Observed, ob: Observed, snap: &[u8]) {
    if oa != ob {
        // Narrow the diff for readable failures.
        assert_eq!(oa.viewport, ob.viewport, "viewport text; snapshot={:?}", String::from_utf8_lossy(snap));
        assert_eq!(oa.history, ob.history, "history text");
        assert_eq!(oa.scrollback_rows, ob.scrollback_rows, "scrollback rows");
        assert_eq!(oa.cursor, ob.cursor, "cursor; snapshot={:?}", String::from_utf8_lossy(snap));
        assert_eq!(oa.modes, ob.modes, "modes");
        assert_eq!(oa.title, ob.title, "title");
        assert_eq!(oa.pwd, ob.pwd, "pwd");
        assert_eq!(oa.images, ob.images, "images");
        for (y, (ra, rb)) in oa.cells.iter().zip(&ob.cells).enumerate() {
            for (x, (ca, cb)) in ra.iter().zip(rb).enumerate() {
                assert_eq!(ca, cb, "cell ({x},{y}); snapshot={:?}", String::from_utf8_lossy(snap));
            }
        }
        panic!("observed state differs");
    }
}

// ---------------------------------------------------------------------------
// Basic feed / text / render
// ---------------------------------------------------------------------------

#[test]
fn feed_text_sgr_cursor_moves() {
    let mut t = term(20, 5);
    t.feed(b"hello \x1b[1;31mred\x1b[0m\r\nline2\x1b[4;3HX\x1b[2;10H\x1b[38;2;10;20;30;48;5;4mrgb");
    assert_eq!(t.text(TextRange::Viewport), "hello red\nline2    rgb\n\n  X");
    let c = t.cursor();
    assert_eq!((c.x, c.y), (12, 1));
    assert!(c.visible);

    let f = t.render();
    assert!(f.full);
    assert_eq!((f.cols, f.rows), (20, 5));
    assert_eq!(f.rows_data.len(), 5);
    let r0 = &f.rows_data[0].cells;
    assert_eq!(r0[0].text, "h");
    assert!(!r0[0].bold && r0[0].fg_default);
    assert_eq!(r0[6].text, "r");
    assert!(r0[6].bold);
    assert!(!r0[6].fg_default);
    let r1 = &f.rows_data[1].cells;
    assert_eq!(r1[9].text, "r");
    assert_eq!(r1[9].fg, Rgb { r: 10, g: 20, b: 30 });
    assert!(!r1[9].bg_default);
    assert_eq!(f.rows_data[3].cells[2].text, "X");
    assert_eq!((f.cursor.x, f.cursor.y), (12, 1));

    // Incremental: only the touched row is dirty.
    let f2 = t.render();
    assert!(f2.rows_data.is_empty() && !f2.full, "clean frame expected: {:?}", f2.dirty_rows);
    t.feed(b"\x1b[5;1Hbottom");
    let f3 = t.render();
    assert!(!f3.full);
    assert!(f3.dirty_rows.contains(&4));
    assert!(!f3.dirty_rows.contains(&0));
    let _json = serde_json::to_string(&f3).unwrap();
}

#[test]
fn styles_and_wide_cells_render() {
    let mut t = term(20, 3);
    t.feed("\x1b[3;9;7m界\x1b[0m\x1b[4:3mx\x1b[0m😀".as_bytes());
    let f = t.render_full();
    let r = &f.rows_data[0].cells;
    assert_eq!(r[0].text, "界");
    assert_eq!(r[0].wide, Wide::Wide);
    assert!(r[0].italic && r[0].strikethrough && r[0].inverse);
    assert_eq!(r[1].wide, Wide::SpacerTail);
    assert_eq!(r[2].underline, UnderlineKind::Curly);
    assert_eq!(r[3].text, "😀");
    assert_eq!(r[3].wide, Wide::Wide);
}

#[test]
fn title_pwd_and_flags() {
    let mut t = term(20, 3);
    t.feed(b"\x1b]2;my title\x07\x1b]7;file://host/tmp/x\x1b\\\x07");
    assert_eq!(t.title().as_deref(), Some("my title"));
    assert_eq!(t.pwd().as_deref(), Some("file://host/tmp/x"));
    assert!(t.take_title_changed());
    assert!(!t.take_title_changed());
    assert!(t.take_pwd_changed());
    assert_eq!(t.take_bells(), 1);
}

#[test]
fn scrollback_text_last_n() {
    let mut t = Terminal::new(10, 3, 100).unwrap();
    for i in 0..10 {
        t.feed(format!("l{i}\r\n").as_bytes());
    }
    assert_eq!(t.text(TextRange::Viewport), "l8\nl9");
    assert_eq!(t.scrollback_rows(), 8);
    assert_eq!(t.text(TextRange::Scrollback { last_n: 2 }), "l6\nl7\nl8\nl9");
}

#[test]
fn resize_reflows_and_sets_pixels() {
    let mut t = term(10, 3);
    t.feed(b"abcdefghijKLM");
    t.resize_px(20, 4, 9, 18).unwrap();
    assert_eq!((t.cols(), t.rows()), (20, 4));
    assert_eq!(t.cell_size_px(), (9, 18));
    assert_eq!(t.text(TextRange::Viewport), "abcdefghijKLM");
    t.feed(b"\x1b[14t");
    assert_eq!(t.take_replies(), b"\x1b[4;72;180t");
}

// ---------------------------------------------------------------------------
// Replies
// ---------------------------------------------------------------------------

#[test]
fn replies_cpr_da_decrqm() {
    let mut t = term(80, 24);
    t.feed(b"\x1b[5;7H\x1b[6n");
    assert_eq!(t.take_replies(), b"\x1b[5;7R");
    assert!(t.take_replies().is_empty());
    t.feed(b"\x1b[c");
    assert_eq!(t.take_replies(), b"\x1b[?62;22c");
    t.feed(b"\x1b[?2004h\x1b[?2004$p");
    assert_eq!(t.take_replies(), b"\x1b[?2004;1$y");
    t.feed(b"\x1b[>q");
    let r = t.take_replies();
    assert!(String::from_utf8_lossy(&r).contains("mmux"), "{r:?}");
}

// ---------------------------------------------------------------------------
// Encoders
// ---------------------------------------------------------------------------

#[test]
fn key_encoding_legacy_and_modes() {
    let mut t = term(80, 24);
    assert_eq!(t.encode_key(&KeyEvent::press(Key::Enter)), b"\r");
    assert_eq!(t.encode_key(&KeyEvent::press(Key::C).mods(Mods::CTRL).unshifted('c')), b"\x03");
    assert_eq!(t.encode_key(&KeyEvent::press(Key::A).text("a")), b"a");
    assert_eq!(t.encode_key(&KeyEvent::press(Key::ArrowUp)), b"\x1b[A");
    assert_eq!(t.encode_key(&KeyEvent::press(Key::ArrowLeft)), b"\x1b[D");
    // Application cursor keys (DECCKM), e.g. vim/less.
    t.feed(b"\x1b[?1h");
    assert!(t.modes().cursor_keys_application);
    assert_eq!(t.encode_key(&KeyEvent::press(Key::ArrowUp)), b"\x1bOA");
    assert_eq!(t.encode_key(&KeyEvent::press(Key::ArrowLeft)), b"\x1bOD");
    // Release events produce nothing in legacy mode.
    assert!(t.encode_key(&KeyEvent::press(Key::A).text("a").action(KeyAction::Release)).is_empty());
}

#[test]
fn key_encoding_kitty() {
    let mut t = term(80, 24);
    t.feed(b"\x1b[>1u");
    assert_eq!(t.modes().kitty_keyboard_flags, 1);
    // Disambiguate: Escape and Ctrl-C become CSI u sequences.
    assert_eq!(t.encode_key(&KeyEvent::press(Key::Escape)), b"\x1b[27u");
    assert_eq!(t.encode_key(&KeyEvent::press(Key::C).mods(Mods::CTRL).unshifted('c')), b"\x1b[99;5u");
    // Plain text and Enter stay legacy under flag 1.
    assert_eq!(t.encode_key(&KeyEvent::press(Key::A).text("a")), b"a");
    assert_eq!(t.encode_key(&KeyEvent::press(Key::Enter)), b"\r");
    // Report-all + events (flags 1|2|8): Enter becomes CSI u, releases reported.
    t.feed(b"\x1b[=11;1u");
    assert_eq!(t.encode_key(&KeyEvent::press(Key::Enter)), b"\x1b[13u");
    assert_eq!(
        t.encode_key(&KeyEvent::press(Key::Enter).action(KeyAction::Release)),
        b"\x1b[13;1:3u"
    );
    // Pop restores legacy.
    t.feed(b"\x1b[<u");
    assert_eq!(t.modes().kitty_keyboard_flags, 0);
    assert_eq!(t.encode_key(&KeyEvent::press(Key::Escape)), b"\x1b");
}

#[test]
fn mouse_paste_focus_encoding() {
    let mut t = term(80, 24);
    let (x, y) = t.cell_center_px(4, 2);
    let press = MouseEvent { action: MouseAction::Press, button: Some(MouseButton::Left), mods: Mods::NONE, x, y };
    assert!(t.encode_mouse(&press).is_empty(), "no tracking -> nothing");
    t.feed(b"\x1b[?1000h\x1b[?1006h");
    let m = t.modes();
    assert_eq!((m.mouse_tracking, m.mouse_format), (MouseTracking::Normal, MouseFormat::Sgr));
    assert_eq!(t.encode_mouse(&press), b"\x1b[<0;5;3M");
    let rel = MouseEvent { action: MouseAction::Release, ..press };
    assert_eq!(t.encode_mouse(&rel), b"\x1b[<0;5;3m");

    assert_eq!(t.encode_paste("a\nb"), b"a\rb");
    t.feed(b"\x1b[?2004h");
    assert_eq!(t.encode_paste("a\nb"), b"\x1b[200~a\nb\x1b[201~");
    assert_eq!(t.encode_paste("x\x1by"), b"\x1b[200~x y\x1b[201~");

    assert!(t.encode_focus(true).is_empty());
    t.feed(b"\x1b[?1004h");
    assert_eq!(t.encode_focus(true), b"\x1b[I");
    assert_eq!(t.encode_focus(false), b"\x1b[O");
}

// ---------------------------------------------------------------------------
// Snapshot invariant: corpus
// ---------------------------------------------------------------------------

#[test]
fn snap_plain_lines() {
    roundtrip(40, 10, b"$ ls\r\nfoo  bar  baz\r\n$ echo hi\r\nhi\r\n$ ");
}

#[test]
fn snap_empty() {
    roundtrip(40, 10, b"");
}

#[test]
fn snap_sgr_colors() {
    roundtrip(
        60,
        8,
        b"\x1b[1mbold\x1b[22m \x1b[2mfaint\x1b[0m \x1b[3mit\x1b[23m \x1b[4mul\x1b[24m \x1b[4:3mcurly\x1b[0m\r\n\
\x1b[31mred\x1b[32mgreen\x1b[91mbright\x1b[0m \x1b[38;5;200m256\x1b[48;5;17mbg256\x1b[0m\r\n\
\x1b[38;2;255;128;0mtrue\x1b[48;2;1;2;3mcolor\x1b[0m \x1b[7minv\x1b[27m \x1b[9mstrike\x1b[0m \x1b[53mover\x1b[0m\r\n\
\x1b[58;2;9;8;7m\x1b[4munderline-colored\x1b[0m\x1b[44m  \x1b[K\x1b[0m\r\n\
pending style \x1b[1;35;48;5;220m",
    );
}

#[test]
fn snap_cursor_position_and_shape() {
    roundtrip(30, 10, b"abc\x1b[7;12Hxyz\x1b[3;4H\x1b[5 q\x1b[?25l");
    roundtrip(30, 10, b"abc\x1b[2 q\x1b[?12h");
}

#[test]
fn snap_title_pwd_palette() {
    roundtrip(
        30,
        5,
        b"\x1b]2;vim: main.rs\x07\x1b]7;file://h/home/u\x07\x1b]4;1;rgb:12/34/56\x07\x1b]11;rgb:10/10/10\x07\x1b[31mred",
    );
}

#[test]
fn snap_modes() {
    roundtrip(
        40,
        10,
        b"\x1b[?2004h\x1b[?1h\x1b=\x1b[?1002h\x1b[?1006h\x1b[?1004h\x1b[?2048h\x1b[?7l\x1b[4h\x1b[?1007h\x1b[>5u hi",
    );
}

#[test]
fn snap_bracketed_paste_on() {
    let (a, b) = roundtrip(20, 4, b"\x1b[?2004h$ ");
    assert!(a.modes().bracketed_paste && b.modes().bracketed_paste);
}

#[test]
fn snap_scroll_region_and_origin() {
    roundtrip(20, 10, b"top\r\n\x1b[3;8r\x1b[?6h\x1b[2;5Hin region\x1b[8;1H\nscrolled");
    roundtrip(20, 10, b"a\x1b[2;6rb\x1b[5;3Hc");
}

#[test]
fn snap_alternate_screen_vim_like() {
    // What vim roughly sends on start: save cursor + alt screen, app keys,
    // bracketed paste, clear, draw, place cursor.
    let mut input = Vec::new();
    for i in 0..30 {
        input.extend_from_slice(format!("shell line {i}\r\n").as_bytes());
    }
    input.extend_from_slice(b"$ vim main.rs\r\n\x1b[1;31mprompt-style");
    input.extend_from_slice(
        b"\x1b[?1049h\x1b[22;0;0t\x1b[?1h\x1b=\x1b[?2004h\x1b[1;24r\x1b[?12h\x1b[?12l\x1b[27m\x1b[23m\x1b[29m\x1b[m\x1b[H\x1b[2J",
    );
    input.extend_from_slice(b"\x1b[1;1Hfn main() {\x1b[2;1H    println!(\"hi\");\x1b[3;1H}");
    for r in 4..23 {
        input.extend_from_slice(format!("\x1b[{r};1H\x1b[94m~\x1b[m").as_bytes());
    }
    input.extend_from_slice(b"\x1b[24;1H\x1b[7m main.rs \x1b[m\x1b[2 q\x1b[2;5H");
    input.extend_from_slice(b"\x1b]2;main.rs - VIM\x07");
    let (mut a, mut b) = roundtrip(80, 24, &input);
    assert!(b.modes().alt_screen);
    // Leaving the alt screen restores the same primary screen + cursor.
    a.feed(b"\x1b[?1049l");
    b.feed(b"\x1b[?1049l");
    assert_eq!(observe(&mut a), observe(&mut b));
    assert!(a.text(TextRange::Viewport).contains("$ vim main.rs"));
}

#[test]
fn snap_scrollback_200_lines() {
    let mut input = Vec::new();
    for i in 0..200 {
        input.extend_from_slice(format!("\x1b[3{}mline {i:03}\x1b[0m\r\n", i % 8).as_bytes());
    }
    input.extend_from_slice(b"$ ");
    let (a, b) = roundtrip(40, 10, &input);
    assert!(a.scrollback_rows() >= 190);
    assert_eq!(a.scrollback_rows(), b.scrollback_rows());
}

#[test]
fn snap_scrollback_with_blank_tail() {
    // History plus a cleared screen with the cursor at the top: trailing
    // blank rows must still line up.
    let mut input = Vec::new();
    for i in 0..50 {
        input.extend_from_slice(format!("row {i}\r\n").as_bytes());
    }
    input.extend_from_slice(b"\x1b[H\x1b[Jtop only");
    roundtrip(30, 8, &input);
}

#[test]
fn snap_scrollback_cap() {
    let mut a = term(20, 4);
    for i in 0..100 {
        a.feed(format!("r{i}\r\n").as_bytes());
    }
    let s = a.snapshot_vt_capped(10);
    let mut b = term(20, 4);
    b.feed(&s);
    assert_eq!(b.scrollback_rows(), 10);
    assert_eq!(a.text(TextRange::Viewport), b.text(TextRange::Viewport));
    assert_eq!(
        a.text(TextRange::Scrollback { last_n: 10 }),
        b.text(TextRange::Scrollback { last_n: 10 })
    );
    let no_sb = a.snapshot_vt(false);
    let mut c = term(20, 4);
    c.feed(&no_sb);
    assert_eq!(c.scrollback_rows(), 0);
    assert_eq!(a.text(TextRange::Viewport), c.text(TextRange::Viewport));
}

#[test]
fn snap_wide_chars_and_emoji() {
    roundtrip(12, 5, "日本語テキスト😀👍🏽 x\r\nab界\u{301}é e\u{301} 👨‍👩‍👧 end".as_bytes());
    // Wide char that doesn't fit at the end of a row -> spacer head + wrap.
    roundtrip(5, 4, "abcd界ef".as_bytes());
}

#[test]
fn snap_line_wrapping() {
    let (mut a, mut b) = roundtrip(10, 6, b"0123456789abcdefghijKLMNOPQRSTUVWXYZ\r\nshort\r\n0123456789");
    // Wrap flags survive: reflow on resize matches.
    a.resize(15, 6).unwrap();
    b.resize(15, 6).unwrap();
    assert_eq!(observe(&mut a), observe(&mut b));
}

#[test]
fn snap_pending_wrap() {
    roundtrip(10, 4, b"0123456789");
    roundtrip(10, 4, b"\x1b[32m012345678\x1b[1m9\x1b[0;4m");
}

#[test]
fn snap_kitty_keyboard_and_charsets() {
    roundtrip(20, 4, b"\x1b[>1u\x1b[>3uabc");
    roundtrip(20, 4, b"\x1b(0lqqk\x1b(B text \x1b(0");
}

#[test]
fn snap_hyperlink() {
    roundtrip(30, 4, b"\x1b]8;;https://example.com\x1b\\link\x1b]8;;\x1b\\ plain \x1b]8;id=1;https://x.y\x1b\\open");
}

// ---------------------------------------------------------------------------
// Snapshot invariant: property test
// ---------------------------------------------------------------------------

mod proptests {
    use super::*;
    use proptest::prelude::*;

    fn chunk() -> impl Strategy<Value = Vec<u8>> {
        prop_oneof![
            4 => "[ -~]{1,30}".prop_map(|s| s.into_bytes()),
            1 => Just(b"\r\n".to_vec()),
            1 => Just("界😀é".as_bytes().to_vec()),
            2 => (0u8..10).prop_map(|n| format!("\x1b[{}m", [0, 1, 2, 3, 4, 7, 9, 22, 24, 27][n as usize]).into_bytes()),
            2 => (30u8..38).prop_map(|n| format!("\x1b[{n}m").into_bytes()),
            1 => (0u8..=255).prop_map(|n| format!("\x1b[48;5;{n}m").into_bytes()),
            1 => (0u8..=255, 0u8..=255, 0u8..=255).prop_map(|(r, g, b)| format!("\x1b[38;2;{r};{g};{b}m").into_bytes()),
            1 => (1u8..12, 1u8..30).prop_map(|(r, c)| format!("\x1b[{r};{c}H").into_bytes()),
            1 => Just(b"\x1b[K".to_vec()),
            1 => (0u8..3).prop_map(|n| format!("\x1b[{n}J").into_bytes()),
            1 => (1u8..6).prop_map(|n| format!("\x1b[{n}X").into_bytes()),
            1 => (1u8..3).prop_map(|n| format!("\x1b[{n}L").into_bytes()),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 256, ..ProptestConfig::default() })]
        #[test]
        fn snapshot_roundtrip_random(chunks in proptest::collection::vec(chunk(), 0..60)) {
            let input: Vec<u8> = chunks.concat();
            roundtrip(24, 8, &input);
        }
    }
}

// ---------------------------------------------------------------------------
// Binary snapshot + kitty graphics
// ---------------------------------------------------------------------------

fn kitty_image_seq() -> Vec<u8> {
    // 2x2 RGB image, transmitted + placed (a=T) with id 7.
    let px: Vec<u8> = vec![255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255];
    let b64 = base64(&px);
    format!("\x1b_Ga=T,f=24,s=2,v=2,i=7,c=3,r=2;{b64}\x1b\\").into_bytes()
}

fn base64(d: &[u8]) -> String {
    const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for c in d.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                s.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                s.push('=');
            }
        }
    }
    s
}

#[test]
fn kitty_images_listed() {
    let mut t = term(40, 10);
    t.feed(b"hi\r\n");
    t.feed(&kitty_image_seq());
    let imgs = t.images();
    assert_eq!(imgs.len(), 1, "{imgs:?}");
    let p = imgs[0];
    assert_eq!(p.image_id, 7);
    assert_eq!((p.image_width, p.image_height), (2, 2));
    assert_eq!((p.col, p.row), (0, 1));
    assert_eq!((p.grid_cols, p.grid_rows), (3, 2));
}

#[test]
fn snap_kitty_image_survives_vt_snapshot() {
    let mut input = b"line\r\n".to_vec();
    input.extend_from_slice(&kitty_image_seq());
    input.extend_from_slice(b"after");
    let (a, b) = roundtrip(40, 10, &input);
    assert_eq!(a.images().len(), 1);
    assert_eq!(a.images(), b.images());
}

#[test]
fn binary_snapshot_roundtrip() {
    let mut a = Terminal::new(40, 10, 500).unwrap();
    for i in 0..60 {
        a.feed(format!("\x1b[3{}mhist {i}\x1b[0m\r\n", i % 8).as_bytes());
    }
    a.feed(b"\x1b]2;bin title\x07\x1b[?2004h\x1b[>1u");
    a.feed(&kitty_image_seq());
    a.feed(b"\x1b[?1049h\x1b[Halt content\x1b[5;5H");
    a.feed(b"\x1b[31"); // unfinished CSI survives too
    let bytes = a.snapshot_encode().unwrap();
    let mut b = Terminal::snapshot_decode(&bytes).unwrap();
    assert_eq!(b.scrollback_limit(), 500);
    a.feed(b"mX");
    b.feed(b"mX");
    assert_same(observe(&mut a), observe(&mut b), b"");
    assert!(b.modes().alt_screen);
    a.feed(b"\x1b[?1049l");
    b.feed(b"\x1b[?1049l");
    assert_eq!(observe(&mut a), observe(&mut b));
    assert_eq!(a.images(), b.images());
    assert_eq!(b.images().len(), 1);
    // Effects are re-installed on the decoded terminal.
    b.feed(b"\x1b[6n");
    assert!(!b.take_replies().is_empty());
    assert!(Terminal::snapshot_decode(b"garbage").is_err());
}

#[test]
fn terminal_is_send() {
    fn assert_send<T: Send>() {}
    assert_send::<Terminal>();
    let mut t = term(10, 2);
    t.feed(b"x");
    let h = std::thread::spawn(move || t.text(TextRange::Viewport));
    assert_eq!(h.join().unwrap(), "x");
}

/// A forced full render satisfies the pending "full" flag set by new()/resize():
/// the next render() is incremental, not full again.
#[test]
fn render_full_clears_pending_full() {
    let mut t = term(20, 4);
    t.feed(b"abc");
    let f = t.render_full();
    assert!(f.full);
    let f2 = t.render();
    assert!(!f2.full && f2.rows_data.is_empty(), "stale full after render_full: {:?}", f2.dirty_rows);
    t.resize(30, 5).unwrap();
    let f3 = t.render_full();
    assert!(f3.full);
    let f4 = t.render();
    assert!(!f4.full, "stale full after resize + render_full");
}

/// R-OPEN ⌘-click: OSC 8 hyperlink URI under a cell.
#[test]
fn hyperlink_at_cell() {
    let mut t = Terminal::new(40, 5, 0).unwrap();
    t.feed(b"see \x1b]8;;file:///home/dev/out/report.html\x1b\\report\x1b]8;;\x1b\\ now\r\nplain");
    assert_eq!(t.hyperlink_at(4, 0).as_deref(), Some("file:///home/dev/out/report.html"));
    assert_eq!(t.hyperlink_at(9, 0).as_deref(), Some("file:///home/dev/out/report.html"));
    assert_eq!(t.hyperlink_at(10, 0), None, "after the link");
    assert_eq!(t.hyperlink_at(0, 0), None);
    assert_eq!(t.hyperlink_at(1, 1), None);
    assert_eq!(t.hyperlink_at(99, 0), None, "out of range");
}

use mmux_model::keys::*;

fn c(m: Mods, ch: char) -> Chord {
    Chord::new(m, Key::Char(ch))
}
fn seq(s: &str) -> Vec<SeqItem> {
    parse_key_spec(s, Notation::Both).unwrap().seq
}

#[test]
fn herdr_and_aerospace_notation_are_equal() {
    assert_eq!(seq("ctrl+alt+h"), seq("ctrl-alt-h"));
    assert_eq!(seq("ctrl+alt+h"), vec![SeqItem::Chord(c(Mods::CTRL | Mods::ALT, 'h'))]);
    assert_eq!(seq("alt-shift-semicolon"), vec![SeqItem::Chord(c(Mods::ALT | Mods::SHIFT, ';'))]);
    assert_eq!(seq("cmd+k"), vec![SeqItem::Chord(c(Mods::CMD, 'k'))]);
    assert_eq!(seq("opt+command+x"), vec![SeqItem::Chord(c(Mods::ALT | Mods::CMD, 'x'))]);
}

#[test]
fn prefix_and_sequences() {
    assert_eq!(seq("prefix+h"), vec![SeqItem::Prefix, SeqItem::Chord(c(Mods::NONE, 'h'))]);
    assert_eq!(seq("prefix-r"), vec![SeqItem::Prefix, SeqItem::Chord(c(Mods::NONE, 'r'))]);
    assert_eq!(seq("prefix+w n"), vec![SeqItem::Prefix, SeqItem::Chord(c(Mods::NONE, 'w')), SeqItem::Chord(c(Mods::NONE, 'n'))]);
    assert_eq!(seq("g g"), vec![SeqItem::Chord(c(Mods::NONE, 'g')); 2]);
}

#[test]
fn named_keys_and_punctuation() {
    assert_eq!(seq("prefix+backslash")[1], SeqItem::Chord(c(Mods::NONE, '\\')));
    assert_eq!(seq("prefix+minus")[1], SeqItem::Chord(c(Mods::NONE, '-')));
    assert_eq!(seq("ctrl+alt+,"), vec![SeqItem::Chord(c(Mods::CTRL | Mods::ALT, ','))]);
    assert_eq!(seq("ctrl+alt+comma"), seq("ctrl+alt+,"));
    assert_eq!(seq("esc"), vec![SeqItem::Chord(Chord::plain(Key::Esc))]);
    assert_eq!(seq("enter"), seq("return"));
    assert_eq!(seq("f5"), vec![SeqItem::Chord(Chord::plain(Key::F(5)))]);
    assert_eq!(seq("ctrl++"), vec![SeqItem::Chord(Chord::new(Mods::CTRL | Mods::SHIFT, Key::Char('=')))]);
    assert_eq!(seq("ctrl+plus"), seq("ctrl++"));
    assert_eq!(seq("-"), vec![SeqItem::Chord(c(Mods::NONE, '-'))]);
    // uppercase letter implies shift
    assert_eq!(seq("S"), seq("shift+s"));
}

#[test]
fn ranges_expand() {
    let s = parse_key_spec("ctrl+alt+1..9", Notation::Both).unwrap();
    let e = s.expand();
    assert_eq!(e.len(), 9);
    assert_eq!(e[0].0, vec![SeqItem::Chord(c(Mods::CTRL | Mods::ALT, '1'))]);
    assert_eq!(e[8].1.as_deref(), Some("9"));
    let s = parse_key_spec("prefix+a..c", Notation::Both).unwrap();
    let e = s.expand();
    assert_eq!(e.len(), 3);
    assert_eq!(e[2].0, vec![SeqItem::Prefix, SeqItem::Chord(c(Mods::NONE, 'c'))]);
    assert!(parse_key_spec("ctrl+9..1", Notation::Both).is_err());
    assert!(parse_key_spec("ctrl+1..z", Notation::Both).is_err());
    assert!(parse_key_spec("ctrl+1..9 x", Notation::Both).is_err());
}

#[test]
fn bad_specs_have_offsets() {
    let e = parse_key_spec("ctrl+alt+hh", Notation::Both).unwrap_err();
    assert!(e.message.contains("unknown key"), "{e}");
    let e = parse_key_spec("x ctrl+bogus+h", Notation::Both).unwrap_err();
    assert_eq!(e.offset, 2);
    assert!(e.message.contains("unknown modifier"));
    assert!(parse_key_spec("", Notation::Both).is_err());
    assert!(parse_key_spec("prefix", Notation::Both).is_err());
    assert!(parse_key_spec("ctrl+ctrl+a", Notation::Both).is_err());
    assert!(parse_key_spec("h+prefix", Notation::Both).is_err());
}

#[test]
fn strict_notations() {
    assert!(parse_key_spec("ctrl-alt-h", Notation::Herdr).is_err());
    assert!(parse_key_spec("ctrl+alt+h", Notation::Aerospace).is_err());
    assert!(parse_key_spec("ctrl-alt-h", Notation::Aerospace).is_ok());
}

#[test]
fn ctl_vim_notation() {
    let v = parse_ctl_keys("<C-s>h").unwrap();
    assert_eq!(v, vec![c(Mods::CTRL, 's'), c(Mods::NONE, 'h')]);
    let v = parse_ctl_keys("<D-k>spl<CR>").unwrap();
    assert_eq!(v.len(), 5);
    assert_eq!(v[0], c(Mods::CMD, 'k'));
    assert_eq!(v[4], Chord::plain(Key::Enter));
    let v = parse_ctl_keys("<lt>A").unwrap();
    assert_eq!(v[0], Chord::new(Mods::SHIFT, Key::Char(',')));
    assert_eq!(v[1], c(Mods::SHIFT, 'a'));
    assert_eq!(parse_ctl_keys("<C-A-x>").unwrap()[0], c(Mods::CTRL | Mods::ALT, 'x'));
    assert!(parse_ctl_keys("<Q-x>").is_err());
}

#[test]
fn key_events_map_by_keycode_and_char() {
    // kVK_ANSI_H = 4
    let ev = KeyEvent { keycode: 4, chars: "˙".into(), mods: Mods::ALT | Mods::CTRL, repeat: false };
    assert_eq!(ev.to_chord(KeyLayout::Keycode), Some(c(Mods::CTRL | Mods::ALT, 'h')));
    // char layout uses chars (e.g. dvorak user)
    let ev = KeyEvent { keycode: 4, chars: "d".into(), mods: Mods::NONE, repeat: false };
    assert_eq!(ev.to_chord(KeyLayout::Char), Some(c(Mods::NONE, 'd')));
    assert_eq!(ev.to_chord(KeyLayout::Keycode), Some(c(Mods::NONE, 'h')));
    // unknown keycode falls back to chars
    let ev = KeyEvent { keycode: 999, chars: "Q".into(), mods: Mods::NONE, repeat: false };
    assert_eq!(ev.to_chord(KeyLayout::Keycode), Some(c(Mods::SHIFT, 'q')));
    // arrows, esc
    assert_eq!(KeyEvent { keycode: 123, chars: String::new(), mods: Mods::NONE, repeat: false }.to_chord(KeyLayout::Keycode), Some(Chord::plain(Key::Left)));
    assert_eq!(KeyEvent { keycode: 53, chars: String::new(), mods: Mods::NONE, repeat: false }.to_chord(KeyLayout::Keycode), Some(Chord::plain(Key::Esc)));
}

#[test]
fn from_chord_roundtrips() {
    for s in ["ctrl+s", "ctrl+alt+1", "cmd+k", "shift+tab", "alt+left", "f12", "prefix+x"] {
        let sp = parse_key_spec(s, Notation::Both).unwrap();
        for it in sp.seq {
            if let SeqItem::Chord(ch) = it {
                let ev = KeyEvent::from_chord(ch);
                assert_eq!(ev.to_chord(KeyLayout::Keycode), Some(ch), "{s}");
                assert_eq!(ev.to_chord(KeyLayout::Char).map(|c| c.key), Some(ch.key), "{s}");
            }
        }
    }
}

#[test]
fn glyphs_and_notation() {
    assert_eq!(c(Mods::CTRL, 's').glyph(), "⌃S");
    assert_eq!(c(Mods::CTRL | Mods::ALT, 'h').glyph(), "⌃⌥H");
    assert_eq!(c(Mods::CMD, 'k').glyph(), "⌘K");
    assert_eq!(c(Mods::NONE, 'h').glyph(), "h");
    assert_eq!(seq_glyph(&[c(Mods::CTRL, 's'), c(Mods::NONE, 'h')]), "⌃S h");
    assert_eq!(c(Mods::CTRL | Mods::ALT, '\\').notation(), "ctrl+alt+backslash");
    // notation parses back
    let ch = c(Mods::ALT | Mods::SHIFT, ';');
    assert_eq!(seq(&ch.notation()), vec![SeqItem::Chord(ch)]);
}

#[test]
fn legacy_bytes() {
    assert_eq!(c(Mods::CTRL, 's').legacy_bytes(), vec![0x13]);
    assert_eq!(c(Mods::CTRL, 'c').legacy_bytes(), vec![0x03]);
    assert_eq!(c(Mods::ALT, 'x').legacy_bytes(), vec![0x1b, b'x']);
    assert_eq!(Chord::plain(Key::Enter).legacy_bytes(), b"\r");
    assert_eq!(Chord::plain(Key::Up).legacy_bytes(), b"\x1b[A");
    assert_eq!(c(Mods::SHIFT, 'a').legacy_bytes(), b"A");
}

#[test]
fn lookup_queries() {
    let p = c(Mods::CTRL, 's');
    let h = c(Mods::NONE, 'h');
    assert_eq!(parse_lookup_query("⌃S h", p), Some(vec![p, h]));
    assert_eq!(parse_lookup_query("ctrl+s h", p), Some(vec![p, h]));
    assert_eq!(parse_lookup_query("prefix h", p), Some(vec![p, h]));
    assert_eq!(parse_lookup_query("<C-s>h", p), Some(vec![p, h]));
    assert_eq!(parse_lookup_query("split", p), None);
}

/// Fuzz finding (fuzz/regressions/config_keys/multibyte-key): a one-char multi-byte key (`ō`, `ctrl+é`)
/// sliced mid-char and panicked while loading config.toml.
#[test]
fn multibyte_keys_do_not_panic() {
    for n in [Notation::Both, Notation::Herdr, Notation::Aerospace] {
        for s in ["ō", "ōō", "ctrl+é", "alt-ü", "é+", "+ō", "ctrl+ō+", "日本"] {
            let _ = parse_key_spec(s, n);
        }
    }
    assert_eq!(seq("ctrl+é"), seq("ctrl-é"));
}

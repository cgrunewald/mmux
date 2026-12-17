use mmux_model::palette::*;

fn cand(title: &str, sub: &str, key: Option<&str>) -> Candidate {
    Candidate { kind: ItemKind::Command, title: title.into(), subtitle: sub.into(), binding: None, host: None, action: PaletteAction::Run { commands: vec![sub.into()] }, history_key: key.map(String::from), icon: String::new(), search: String::new(), ..Default::default() }
}

#[test]
fn fuzzy_basics() {
    assert!(fuzzy_score("spr", "split right").is_some());
    assert!(fuzzy_score("xyz", "split right").is_none());
    assert_eq!(fuzzy_score("", "anything"), Some(0));
    // prefix + contiguous beats scattered
    assert!(fuzzy_score("split", "split right").unwrap() > fuzzy_score("split", "s p l i t x").unwrap());
    // word starts beat mid-word
    assert!(fuzzy_score("sr", "split right").unwrap() > fuzzy_score("sr", "usurp").unwrap());
    // case-insensitive
    assert!(fuzzy_score("FOCUS", "focus left").is_some());
}

#[test]
fn ranking_with_history() {
    let c = vec![cand("Split right", "split right", Some("split right")), cand("Split down", "split down", Some("split down"))];
    let r = rank("split", c.clone(), &History::default(), 10);
    assert_eq!(r[0].c.subtitle, "split right"); // input order on ties
    let mut h = History::default();
    h.record("split down");
    let r = rank("split", c.clone(), &h, 10);
    assert_eq!(r[0].c.subtitle, "split down");
    // frequency beats one recent use
    let mut h = History::default();
    for _ in 0..5 {
        h.record("split right");
    }
    h.record("split down");
    let r = rank("", c, &h, 10);
    assert_eq!(r[0].c.subtitle, "split right");
}

#[test]
fn key_lookup_items_pin_to_top_and_limit() {
    let mut c: Vec<Candidate> = (0..100).map(|i| cand(&format!("cmd {i}"), &format!("notify {i}"), None)).collect();
    let mut k = cand("⌃S h → Focus left", "focus left", None);
    k.kind = ItemKind::KeyLookup;
    c.push(k);
    let r = rank("zzz", c, &History::default(), 20);
    assert_eq!(r.len(), 1);
    assert_eq!(r[0].c.kind, ItemKind::KeyLookup);
}

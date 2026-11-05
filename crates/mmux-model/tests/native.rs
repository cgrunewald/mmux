//! `Intent::NativeStatus`: the app reports what macOS does with its notifications and Dock badge; an agent
//! alert macOS didn't show (notifications off) toasts how to turn them on, once per launch.
use mmux_model::store::*;

fn status(n: Option<&str>, badge: Option<&str>, drawn: bool, dropped: bool) -> Intent {
    Intent::NativeStatus {
        notifications: n.map(Into::into),
        dock_badge: badge.map(Into::into),
        dock_badge_drawn: drawn,
        alert_dropped: dropped,
    }
}

#[test]
fn native_status_is_kept_and_the_denied_toast_shows_once() {
    let mut s = AppState::new();
    assert_eq!(s.native, NativeStatus::default());
    reduce(&mut s, status(Some("authorized"), Some("2"), false, false));
    assert_eq!(s.native.notifications, "authorized");
    assert_eq!(s.native.dock_badge.as_deref(), Some("2"));
    assert!(s.toasts.is_empty(), "authorized: no toast");

    // denied: the badge report alone doesn't toast; the first dropped alert does, once
    reduce(&mut s, status(Some("denied"), Some("1"), true, false));
    assert!(s.toasts.is_empty());
    assert!(s.native.dock_badge_drawn);
    reduce(&mut s, status(None, Some("1"), true, true));
    assert_eq!(s.native.notifications, "denied", "None keeps the last permission");
    let off: Vec<Toast> = s.toasts.iter().filter(|t| t.text == NOTIFICATIONS_OFF).cloned().collect();
    assert_eq!(off.len(), 1);
    assert_eq!(off[0].level, "warn");
    reduce(&mut s, Intent::ToastDismiss { id: off[0].id });
    reduce(&mut s, status(None, Some("1"), true, true));
    assert!(s.toasts.iter().all(|t| t.text != NOTIFICATIONS_OFF), "second dropped alert: no second toast");

    // cleared badge
    reduce(&mut s, status(None, None, false, false));
    assert_eq!(s.native.dock_badge, None);
}

#[test]
fn native_status_intent_parses_from_the_app_json() {
    let i: Intent = serde_json::from_str(r#"{"intent":"native_status","notifications":"denied","dock_badge":"3","alert_dropped":true}"#).unwrap();
    assert_eq!(i, status(Some("denied"), Some("3"), false, true));
    let i: Intent = serde_json::from_str(r#"{"intent":"native_status"}"#).unwrap();
    assert_eq!(i, status(None, None, false, false));
}

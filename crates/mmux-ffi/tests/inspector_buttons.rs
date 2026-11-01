//! The inspector's own buttons do what the plan says: "+" opens the resource picker
//! (design.html §12), › collapses it to a rail and ‹ expands it.

mod common;

use common::*;

#[test]
fn plus_opens_the_picker_and_collapse_expand_toggle_the_rail() {
    let h = fixture();
    assert!(h.core.with_state(|s| s.view().inspector.visible), "fixture opens inspector tabs");
    h.core.click("insp.add", 1);
    assert!(h.core.with_state(|s| s.picker.is_some()), "+ opens the resource picker");
    h.core.command("picker close");
    h.core.click("insp.collapse", 1);
    assert!(h.core.with_state(|s| s.view().inspector.collapsed));
    let w = h.core.with_state(|s| s.view().windows[0].inspector_rect.unwrap().w);
    assert_eq!(w, mmux_model::view::metrics::INSPECTOR_RAIL_W);
    h.core.click("insp.expand", 1);
    assert!(h.core.with_state(|s| !s.view().inspector.collapsed));
}

//! Element tree (§14, Z2): semantic ids/roles/labels from the view model; Swift reports
//! frames after layout; hit-testing, `find`, and `--marks` labels are computed here.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::layout::RectF;
use crate::view::ViewModel;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Element {
    pub id: String,
    pub role: String,
    pub label: String,
    pub rect: Option<RectF>,
    /// e.g. focused, active, selected, pinned, dimmed, running
    pub state: Vec<String>,
    pub children: Vec<Element>,
}

impl Element {
    fn new(id: impl Into<String>, role: &str, label: impl Into<String>) -> Self {
        Element { id: id.into(), role: role.into(), label: label.into(), rect: None, state: vec![], children: vec![] }
    }
    fn at(mut self, r: Option<RectF>) -> Self {
        self.rect = r;
        self
    }
    fn st(mut self, cond: bool, s: &str) -> Self {
        if cond {
            self.state.push(s.into());
        }
        self
    }
    fn kids(mut self, c: Vec<Element>) -> Self {
        self.children = c;
        self
    }

    /// Depth-first iteration.
    pub fn walk<'a>(&'a self, out: &mut Vec<&'a Element>) {
        out.push(self);
        for c in &self.children {
            c.walk(out);
        }
    }

    pub fn flatten(&self) -> Vec<&Element> {
        let mut v = Vec::new();
        self.walk(&mut v);
        v
    }

    pub fn get(&self, id: &str) -> Option<&Element> {
        self.flatten().into_iter().find(|e| e.id == id)
    }
}

/// An agent badge (sidebar session / pane header): label = its text; state
/// `agents-blocked` / `agents-working` / `agents-done` from the top state.
fn agent_badge(id: &str, b: &crate::agents::AgentBadge, f: &dyn Fn(&str, Option<RectF>) -> Option<RectF>) -> Element {
    use mmux_proto::agents::AgentState;
    let st = match b.top {
        AgentState::Blocked => "agents-blocked",
        AgentState::Working => "agents-working",
        AgentState::Done => "agents-done",
        AgentState::Idle => "agents-idle",
    };
    Element::new(id, "badge", b.text.clone()).at(f(id, None)).st(true, st)
}

/// f52: an Agents row's session elements: controller badge, human indicator + Release, tag chips // f52
/// (each with its ×), the "+ tag" button (ids in `crate::agent_sessions`). // f52
fn session_elements(s: &crate::agent_sessions::SessionRowView, f: &dyn Fn(&str, Option<RectF>) -> Option<RectF>) -> Vec<Element> { // f52
    let mut v = Vec::new(); // f52
    if let Some(c) = &s.controller { // f52
        v.push(Element::new(&c.id, "badge", c.label.clone()).at(f(&c.id, None))); // f52
    } // f52
    if let Some(h) = &s.human { // f52
        v.push(Element::new(&h.id, "badge", h.label.clone()).at(f(&h.id, None)).st(true, "human")); // f52
        v.push(Element::new(&h.release_id, "button", h.release_label.clone()).at(f(&h.release_id, None))); // f52
    } // f52
    for t in &s.tags { // f52
        v.push(Element::new(&t.id, "chip", t.label.clone()).at(f(&t.id, None)).st(t.active, "active")); // f52
        v.push(Element::new(&t.rm_id, "button", format!("Remove tag {}", t.key)).at(f(&t.rm_id, None))); // f52
    } // f52
    v.push(Element::new(&s.tag_add_id, "button", "Add tag").at(f(&s.tag_add_id, None))); // f52
    v // f52
} // f52

/// Build the tree for one window. `frames` (from `core.frames`) supply rects for chrome
/// Swift lays out; core-computed rects (panes, handles, chrome regions) are used otherwise.
pub fn build(vm: &ViewModel, window: u64, frames: &BTreeMap<String, RectF>) -> Element {
    let f = |id: &str, core: Option<RectF>| frames.get(id).copied().or(core);
    let Some(w) = vm.windows.iter().find(|w| w.id == window) else {
        return Element::new(format!("window:{window}"), "window", "window");
    };
    let mut root = Element::new(format!("window:{window}"), "window", format!("workspace {}", w.workspace));
    let mut kids = Vec::new();

    // sidebar
    if vm.sidebar.visible {
        let mut s = Vec::new();
        for r in &vm.sidebar.workspaces {
            s.push(Element::new(&r.id, "workspace", format!("{} {}", r.index, r.name)).at(f(&r.id, None)).st(r.active, "active"));
        }
        for r in &vm.sidebar.sessions {
            let hosts: Vec<&str> = r.host_dots.iter().map(|d| d.name.as_str()).collect();
            let label = format!("{} {}{} {}", r.glyph, r.name, r.branch.as_ref().map(|b| format!(" {b}")).unwrap_or_default(), hosts.join(" "));
            let mut e = Element::new(&r.id, "session", label).at(f(&r.id, None)).st(r.active, "active").st(true, status_state(r.status));
            if let Some(b) = &r.agents {
                // §8 `sidebar.agents:<host>/<session>`: the row's first machine
                let id = format!("sidebar.agents:{}/{}", hosts.first().copied().unwrap_or_default(), r.name);
                e = e.kids(vec![agent_badge(&id, b, &f)]);
            }
            s.push(e);
            // GH #27: the session's nested app panels, each its own clickable row (`sidebar.session:web/<pane>`)
            for w in &r.panels {
                s.push(Element::new(&w.id, "session", format!("{} {}", w.glyph, w.name)).at(f(&w.id, None)).st(w.active, "active").st(true, status_state(w.status)));
            }
        }
        for r in &vm.sidebar.hosts {
            let label = if r.label.is_empty() { format!("{} {}{}", r.name, r.state, r.latency.as_ref().map(|l| format!(" {l}")).unwrap_or_default()) } else { format!("{} {}", r.name, r.label) };
            s.push(Element::new(&r.id, "host", label).at(f(&r.id, None)).st(true, &r.state));
        }
        // GH #28: the footer: its tabs, the Agents rows (`<glyph> <title> <age>`, states blocked/working/…, selected)
        let foot = &vm.sidebar.foot;
        for t in &foot.tabs {
            let label = if t.count.is_empty() { t.label.clone() } else { format!("{} {}", t.label, t.count) };
            s.push(Element::new(&t.id, "tab", label).at(f(&t.id, None)).st(t.active, "active"));
        }
        for r in &foot.agents {
            let st = match r.state {
                mmux_proto::agents::AgentState::Blocked => "blocked",
                mmux_proto::agents::AgentState::Working => "working",
                mmux_proto::agents::AgentState::Done => "done",
                mmux_proto::agents::AgentState::Idle => "idle",
            };
            let label = [r.glyph.as_str(), r.title.as_str(), r.age.as_str()].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join(" ");
            s.push(Element::new(&r.id, "agent", label).at(f(&r.id, None)).st(true, st).st(foot.selected.as_deref() == Some(r.id.as_str()), "selected"));
        }
        if let Some(e) = &foot.empty {
            s.push(Element::new("sidebar.foot.empty", "empty", e.clone()).at(f("sidebar.foot.empty", None)));
        }
        kids.push(Element::new("sidebar", "sidebar", "sidebar").at(f("sidebar", w.sidebar_rect)).kids(s));
    }

    // tabs
    let tabs: Vec<Element> = w.tabs.iter().map(|t| Element::new(&t.id, "tab", t.name.clone()).at(f(&t.id, None)).st(t.active, "active")).collect();
    kids.push(Element::new("tabs", "tabbar", "tabs").at(f("tabs", Some(w.tabs_rect))).kids(tabs));

    // panes
    let mut panes = Vec::new();
    for p in &w.panes {
        let label = format!("{} {}{}", p.header.machine, p.header.cwd, p.header.branch.as_ref().map(|b| format!(" {b}")).unwrap_or_default());
        let mut chip: Vec<Element> = p
            .header
            .agent
            .as_ref()
            .map(|b| agent_badge(&format!("pane.agent:{}", p.id.strip_prefix("pane:").unwrap_or(&p.id)), b, &f))
            .into_iter()
            .collect();
        if let Some(h) = &p.header.agent_human { // f52: "you have control" + Release
            chip.push(Element::new(&h.id, "badge", h.label.clone()).at(f(&h.id, None)).st(true, "human")); // f52
            chip.push(Element::new(&h.release_id, "button", h.release_label.clone()).at(f(&h.release_id, None))); // f52
        } // f52
        // app badges (`pane.appbadge:<app>/<host>/<pane>`, harness/apps/CONTRACTS.md §12.3)
        chip.extend(p.header.app_badges.iter().map(|b| Element::new(&b.id, "badge", b.label.clone()).at(f(&b.id, None))));
        // a web pane (docs/apps.md §8): its panel's web view fills the pane under the header
        if let Some(wp) = &p.web {
            let id = format!("webpane:{}/{}", wp.app, wp.panel);
            chip.push(Element::new(&id, "webpanel", format!("{} {}", wp.app, wp.title)).at(f(&id, Some(p.term_rect))));
        }
        panes.push(
            Element::new(&p.id, "pane", label)
                .at(f(&p.id, Some(p.rect)))
                .st(p.focused, "focused")
                .st(p.dimmed, "dimmed")
                .st(p.zoomed, "zoomed")
                .st(p.exited, "exited")
                .st(p.web.is_some(), "web")
                .kids(chip),
        );
    }
    for h in &w.handles {
        let id = format!("handle:{}-{}", h.path.iter().map(|i| i.to_string()).collect::<Vec<_>>().join("."), h.boundary);
        panes.push(Element::new(&id, "splitter", "split handle").at(f(&id, Some(h.rect))));
    }
    kids.push(Element::new("panes", "group", "panes").at(f("panes", Some(w.pane_area))).kids(panes));

    // inspector
    if vm.inspector.visible {
        let tabs: Vec<Element> = vm
            .inspector
            .tabs
            .iter()
            .map(|t| {
                Element::new(&t.id, "tab", format!("{} {}", t.title, t.host))
                    .at(f(&t.id, None))
                    .st(t.active, "active")
                    .st(t.pinned, "pinned")
                    .st(t.follow, "following")
                    // the active tab's ×: Swift reports its frame as `insp.close`
                    .kids(if t.active { vec![Element::new("insp.close", "button", format!("Close {}", t.title)).at(f("insp.close", None))] } else { vec![] })
            })
            .collect();
        let mut ik = if vm.inspector.collapsed { Vec::new() } else { tabs };
        if vm.inspector.collapsed {
            ik.push(Element::new("insp.expand", "button", "Expand inspector").at(f("insp.expand", None)));
        } else {
            // QA N14: the inspector "+" (open resource) button — Swift reports its frame as `insp.add`.
            ik.push(Element::new("insp.add", "button", "Open resource").at(f("insp.add", None)));
            ik.push(Element::new("insp.collapse", "button", "Collapse inspector").at(f("insp.collapse", None)));
        }
        let mut body = Vec::new();
        if let Some(crate::view::InspectorContentView::Diff(d)) = &vm.inspector.content {
            // Every diff action button the Swift side draws is reachable by id (S→R7: unstage_all, discard, unstage).
            let btn = |id: &String, label: &str| (!id.is_empty()).then(|| Element::new(id, "button", label.to_string()).at(f(id, None)));
            if d.staged {
                body.extend(btn(&d.unstage_all_id, "Unstage all"));
            } else {
                body.extend(btn(&d.stage_all_id, &format!("Stage all {}", d.summary)));
            }
            for file in &d.files {
                let mut kids: Vec<Element> = Vec::new();
                if !d.staged {
                    kids.extend(btn(&file.stage_id, "Stage file"));
                    kids.extend(btn(&file.discard_id, "Discard file"));
                }
                kids.extend(file.hunks.iter().map(|h| {
                    let actions: Vec<Element> = if d.staged {
                        btn(&h.unstage_id, "Unstage hunk").into_iter().collect()
                    } else {
                        btn(&h.stage_id, "Stage hunk").into_iter().chain(btn(&h.discard_id, "Discard hunk")).collect()
                    };
                    Element::new(&h.id, "hunk", h.header.clone()).at(f(&h.id, None)).kids(actions)
                }));
                body.push(Element::new(&file.id, "file", format!("{} +{} −{}", file.path, file.added, file.deleted)).at(f(&file.id, None)).kids(kids));
            }
        }
        // X4: plugin view elements (toolbar actions, rows, form fields, submit) by their core ids
        if let Some(crate::view::InspectorContentView::Plugin { model: Some(m), .. }) = &vm.inspector.content {
            use crate::pluginview::PluginBody;
            let title = |id: &str| m.actions.iter().find(|a| a.id == id).map(|a| a.title.clone()).unwrap_or_default();
            for a in &m.toolbar {
                body.push(Element::new(a, "button", title(a)).at(f(a, None)));
            }
            match &m.body {
                PluginBody::Tree { rows } | PluginBody::List { rows } => {
                    for r in rows {
                        body.push(Element::new(&r.id, "row", r.label.clone()).at(f(&r.id, None)).st(r.has_children && r.expanded, "expanded"));
                    }
                }
                PluginBody::Table { rows, .. } => {
                    for r in rows {
                        body.push(Element::new(&r.id, "row", r.cells.join(" · ")).at(f(&r.id, None)));
                    }
                }
                PluginBody::Form { fields, submit } => {
                    for fl in fields {
                        if let Some(segs) = fl.segments() {
                            // segmented number control: one clickable element per value (`<field id>=<n>`)
                            let kids: Vec<Element> = segs
                                .iter()
                                .map(|n| {
                                    let id = format!("{}={}", fl.id, n);
                                    let on = fl.value.as_f64().map(|v| v as i64 == *n).unwrap_or(false);
                                    Element::new(&id, "segment", format!("{} {}", fl.label, n)).at(f(&id, None)).st(on, "selected")
                                })
                                .collect();
                            body.push(Element::new(&fl.id, "segmented", fl.label.clone()).at(f(&fl.id, None)).st(fl.required, "required").kids(kids));
                            continue;
                        }
                        let role = if fl.input == "checkbox" { "checkbox" } else { "textfield" };
                        body.push(Element::new(&fl.id, role, fl.label.clone()).at(f(&fl.id, None)).st(fl.required, "required"));
                    }
                    if let Some(sb) = submit {
                        body.push(Element::new(sb, "button", title(sb)).at(f(sb, None)));
                    }
                }
                PluginBody::Markdown { .. } | PluginBody::Invalid { .. } => {}
            }
        }
        if let Some(crate::view::InspectorContentView::Relay(r)) = &vm.inspector.content {
            for b in &r.bridges {
                let kill: Vec<Element> = (!b.kill_id.is_empty())
                    .then(|| Element::new(&b.kill_id, "button", format!("Kill bridge {}", b.bridge)).at(f(&b.kill_id, None)))
                    .into_iter()
                    .collect();
                body.push(Element::new(&b.id, "row", b.title.clone()).at(f(&b.id, None)).st(b.up, "running").kids(kill));
            }
            for row in &r.feed {
                body.push(Element::new(&row.id, "row", format!("{} {} {} {}", row.time, row.edge, row.topic, row.detail)).at(f(&row.id, None)));
            }
        }
        if let Some(crate::view::InspectorContentView::Agents(a)) = &vm.inspector.content {
            for b in &a.filters {
                body.push(Element::new(&b.id, "button", b.label.clone()).at(f(&b.id, None)).st(b.active, "active"));
            }
            for l in &a.legacy {
                body.push(Element::new(&l.id, "banner", l.text.clone()).at(f(&l.id, None)));
            }
            if let Some(t) = &a.tag_filter { // f52: the active tag filter pill
                body.push(Element::new(&t.id, "button", t.label.clone()).at(f(&t.id, None)).st(true, "active")); // f52
            } // f52
            for r in &a.rows {
                body.push(
                    Element::new(&r.id, "row", format!("{} · {} · {}", r.label, r.status, r.detail))
                        .at(f(&r.id, None))
                        .st(true, r.state.as_str())
                        .st(r.seen, "seen")
                        .st(r.heuristic, "heuristic")
                        .kids(r.agent_session.as_ref().map(|s| session_elements(s, &f)).unwrap_or_default()), // f52: session chips and buttons
                );
            }
            if let Some(e) = &a.empty {
                body.push(Element::new("insp.agents.empty", "empty", e.title.clone()).at(f("insp.agents.empty", None)));
            }
        }
        // harness/apps/CONTRACTS.md §12.3: the Apps tab and app web panels
        if let Some(crate::view::InspectorContentView::Apps(a)) = &vm.inspector.content {
            let btn = |x: &crate::apps::ActionView| Element::new(&x.id, "button", x.label.clone()).at(f(&x.id, None));
            for r in &a.rows {
                let mut rk: Vec<Element> = r.actions.iter().map(btn).collect();
                if let Some(c) = &r.confirm {
                    // fu-ui: the inline confirm's buttons are elements too (ctl can click Remove / Cancel)
                    rk.push(Element::new(&c.confirm_id, "button", c.label.clone()).at(f(&c.confirm_id, None)));
                    rk.push(Element::new(&c.cancel_id, "button", "Cancel").at(f(&c.cancel_id, None)));
                }
                if let Some(st) = &r.settings {
                    // live settings: the scope picker, one field per `[config]` key (value = its label), resets
                    let mut sk = vec![Element::new(&st.scope.id, "popup", st.scope.label.clone()).at(f(&st.scope.id, None))];
                    for x in &st.fields {
                        let mut fk = Vec::new();
                        if let Some(rid) = &x.reset_id {
                            fk.push(Element::new(rid, "button", "Reset").at(f(rid, None)));
                        }
                        sk.push(Element::new(&x.id, &format!("setting-{}", x.kind), format!("{} = {}", x.key, x.value)).at(f(&x.id, None)).st(x.overridden, "overridden").kids(fk));
                    }
                    rk.push(Element::new(&st.id, "form", format!("{} settings", r.app)).at(f(&st.id, None)).kids(sk));
                }
                for inst in &r.instances {
                    let mut ik: Vec<Element> = inst.actions.iter().map(btn).collect();
                    if let Some(l) = &inst.logs {
                        ik.push(Element::new(&l.id, "log", format!("{} lines", l.lines.len())).at(f(&l.id, None)));
                    }
                    rk.push(Element::new(&inst.id, "row", inst.label.clone()).at(f(&inst.id, None)).st(true, &inst.state).st(inst.old_daemon, "old-daemon").kids(ik));
                }
                body.push(Element::new(&r.id, "row", r.title.clone()).at(f(&r.id, None)).st(true, &r.state).kids(rk));
            }
            if let Some(e) = &a.empty {
                body.push(Element::new("insp.apps.empty", "empty", e.title.clone()).at(f("insp.apps.empty", None)));
            }
        }
        if let Some(crate::view::InspectorContentView::AppPanel { app, panel, .. }) = &vm.inspector.content { // f36
            let id = format!("apppanel:{app}/{panel}");
            body.push(Element::new(&id, "webpanel", format!("{app} {panel}")).at(f(&id, None)));
        }
        ik.push(Element::new("insp.content", "content", "inspector content").at(f("insp.content", None)).kids(body));
        kids.push(Element::new("insp", "inspector", "inspector").at(f("insp", w.inspector_rect)).kids(ik));
    }

    // status bar
    let mut sl = Vec::new();
    if let Some(m) = &vm.status.mode {
        sl.push(format!("mode {m}"));
    }
    if let Some(p) = &vm.status.pending {
        sl.push(p.clone());
    }
    if let Some(k) = &vm.status.keys_to {
        sl.push(k.clone());
    }
    if let Some(d) = &vm.status.driving {
        sl.push(d.clone());
    }
    if let Some(m) = &vm.status.machine {
        sl.push(m.name.clone());
    }
    // clickable hints (`⌘K commands`, `⌃S keys`, `c session`…): Swift reports each as `status.hint:<i>`
    let hint_kids: Vec<Element> = vm
        .status
        .hints
        .iter()
        .enumerate()
        .filter(|(_, h)| h.command.is_some())
        .map(|(i, h)| {
            let id = format!("status.hint:{i}");
            Element::new(&id, "button", format!("{} {}", h.key, h.title)).at(f(&id, None))
        })
        .collect();
    let mut hint_kids = hint_kids;
    if let Some(a) = &vm.status.agents {
        // click = `agents open`
        hint_kids.push(Element::new("status.agents", "button", a.clone()).at(f("status.agents", None)));
    }
    // app status items (`status.app:<app>`, label = the `[ui] status` reply text)
    for it in &vm.status.apps {
        hint_kids.push(Element::new(&it.id, "button", it.label.clone()).at(f(&it.id, None)));
    }
    kids.push(Element::new("status", "statusbar", sl.join(" · ")).at(f("status", Some(w.status_rect))).kids(hint_kids));

    // popovers (on top: last)
    if let Some(wk) = &vm.which_key {
        let mut items = Vec::new();
        let mut i = 0;
        for g in &wk.groups {
            for e in &g.entries {
                let id = format!("whichkey.item:{i}");
                items.push(Element::new(&id, "menuitem", format!("{} {}", e.key, e.title)).at(f(&id, None)));
                i += 1;
            }
        }
        kids.push(Element::new("whichkey", "popover", format!("after {}", wk.sequence)).at(f("whichkey", None)).kids(items));
    }
    if let Some(p) = &vm.palette {
        let mut items = vec![Element::new("palette.input", "textfield", p.query.clone()).at(f("palette.input", None))];
        for (i, it) in p.items.iter().enumerate() {
            let label = format!("{}{}", it.item.c.title, it.item.c.binding.as_ref().map(|b| format!(" {b}")).unwrap_or_default());
            items.push(Element::new(&it.id, "option", label).at(f(&it.id, None)).st(i == p.selected, "selected"));
        }
        kids.push(Element::new("palette", "popover", "command palette").at(f("palette", None)).kids(items));
    }
    if let Some(p) = vm.picker.as_ref().filter(|_| vm.focus == "picker") {
        // M7: the picker's input, host chips and rows are addressable (ctl click --el …)
        let mut items = vec![Element::new("picker.input", "textfield", p.query.clone()).at(f("picker.input", None))];
        for h in &p.hosts {
            // Swift reports chips as `picker.host:<PickerHostView.id>`
            let id = format!("picker.host:{}", h.id);
            items.push(Element::new(&id, "button", h.name.clone()).at(f(&id, None)).st(h.active, "selected"));
        }
        for (i, it) in p.items.iter().enumerate() {
            items.push(Element::new(&it.id, "option", format!("{} {} {}", it.title, it.host, it.path)).at(f(&it.id, None)).st(i == p.selected, "selected"));
        }
        kids.push(Element::new("picker", "popover", "open resource").at(f("picker", None)).kids(items));
    } else if vm.focus == "picker" {
        kids.push(Element::new("picker", "popover", "open resource").at(f("picker", None)));
    }
    if let Some(c) = &vm.connect {
        let mut items: Vec<Element> =
            c.steps.iter().enumerate().map(|(i, s)| Element::new(format!("sheet.connect.step:{i}"), "step", format!("{} {}", s.name, s.state)).at(f(&format!("sheet.connect.step:{i}"), None)).st(true, &s.state)).collect();
        if let Some(pr) = &c.prompt {
            items.push(Element::new("sheet.connect.otp", "textfield", pr.clone()).at(f("sheet.connect.otp", None)).st(c.secret, "secret"));
            if let Some(on) = c.remember {
                items.push(Element::new("sheet.connect.remember", "checkbox", "Remember password").at(f("sheet.connect.remember", None)).st(on, "checked"));
            }
        }
        for (id, label) in [("sheet.connect.cancel", "Cancel"), ("sheet.connect.submit", if c.error.is_some() { "Retry" } else { "Verify" })] {
            items.push(Element::new(id, "button", label).at(f(id, None)));
        }
        kids.push(Element::new(&c.id, "sheet", format!("connecting {}", c.host)).at(f(&c.id, None)).kids(items));
    }
    if let Some(c) = &vm.consent {
        // the apps consent sheet (harness/apps/CONTRACTS.md §9.4, §12.3)
        let mut items: Vec<Element> =
            c.grants.iter().map(|g| Element::new(&g.id, "checkbox", format!("{} {}", g.node, g.grant)).at(f(&g.id, None)).st(g.checked, "checked")).collect();
        items.extend(c.schedules.iter().map(|sc| Element::new(&sc.id, "text", format!("{}: {}", sc.role, sc.text)).at(f(&sc.id, None)))); // scheduled jobs, in plain words
        items.extend(c.blobs.iter().map(|b| Element::new("sheet.consent.blobs", "text", &b.text).at(f("sheet.consent.blobs", None)))); // §16
        for (id, label) in [(&c.cancel_id, "Cancel"), (&c.approve_id, "Approve")] {
            items.push(Element::new(id, "button", label).at(f(id, None)));
        }
        kids.push(Element::new(&c.id, "sheet", format!("install {} {}", c.app, c.version)).at(f(&c.id, None)).kids(items));
    }
    if let Some(h) = &vm.hook {
        // the hook sheet (docs/hooks.md): its output and buttons
        let mut items = vec![Element::new("sheet.hook.output", "text", h.output.join("\n")).at(f("sheet.hook.output", None))];
        for b in &h.buttons {
            items.push(Element::new(&b.id, "button", b.label.clone()).at(f(&b.id, None)).st(b.primary, "primary"));
        }
        kids.push(Element::new(&h.id, "sheet", format!("{} {}", h.title, h.state)).at(f(&h.id, None)).st(true, &h.state).kids(items));
    }
    if let Some(pr) = &vm.pair {
        // the "Pair a phone…" sheet (docs/mobile.md): QR, machines, label, Regenerate / Close
        let mut items = vec![
            Element::new("sheet.pair.hint", "text", "Scan with the mmux app on your phone").at(f("sheet.pair.hint", None)),
            Element::new("sheet.pair.qr", "image", pr.uri.clone().unwrap_or_default()).at(f("sheet.pair.qr", None)).st(pr.busy, "busy"),
        ];
        if let Some(ms) = pr.expires_ms.filter(|_| !pr.busy) {
            items.push(Element::new("sheet.pair.expiry", "text", format!("expires at {ms} (unix ms)")).at(f("sheet.pair.expiry", None)));
        }
        items.extend(pr.hosts.iter().map(|h| Element::new(&h.id, "checkbox", h.name.clone()).at(f(&h.id, None)).st(h.checked, "checked")));
        items.push(Element::new("sheet.pair.label", "button", pr.label.clone()).at(f("sheet.pair.label", None)));
        items.extend(pr.failed.iter().map(|x| Element::new(&x.id, "text", format!("{}: {}", x.host, x.reason)).at(f(&x.id, None))));
        if let Some(e) = &pr.error {
            items.push(Element::new("sheet.pair.error", "text", e.clone()).at(f("sheet.pair.error", None)));
        }
        for (id, label) in [("sheet.pair.regenerate", "Regenerate"), ("sheet.pair.close", "Close")] {
            items.push(Element::new(id, "button", label).at(f(id, None)));
        }
        kids.push(Element::new(&pr.id, "sheet", pr.title.clone()).at(f(&pr.id, None)).kids(items));
    }
    for t in &vm.toasts {
        let id = t.key.as_deref().and_then(crate::paste::toast_element_id).unwrap_or_else(|| format!("toast:{}", t.id));
        let mut el = Element::new(&id, "toast", t.text.clone()).at(f(&id, None)).st(true, &t.level);
        if let Some(a) = &t.action {
            el = el.kids(vec![Element::new(&a.id, "button", a.label.clone()).at(f(&a.id, None))]); // fu-ui: Undo
        }
        kids.push(el);
    }
    root.rect = frames.get(&root.id).copied().or(Some(RectF { x: 0.0, y: 0.0, w: w.status_rect.w, h: w.status_rect.y + w.status_rect.h }));
    root.children = kids;
    root
}

fn status_state(s: crate::view::Status) -> &'static str {
    match s {
        crate::view::Status::Running => "running",
        crate::view::Status::Waiting => "waiting",
        crate::view::Status::Done => "done",
        crate::view::Status::Idle => "idle",
    }
}

/// Deepest, top-most element containing the point. Later siblings are on top
/// (popovers are added last).
pub fn hit_test(root: &Element, x: f64, y: f64) -> Option<&Element> {
    fn go(e: &Element, x: f64, y: f64) -> Option<&Element> {
        for c in e.children.iter().rev() {
            if let Some(h) = go(c, x, y) {
                return Some(h);
            }
        }
        // groups without own rect can still contain hits via children only
        match e.rect {
            Some(r) if r.contains(x, y) && r.w > 0.0 && r.h > 0.0 => Some(e),
            _ => None,
        }
    }
    go(root, x, y)
}

/// M3: a point inside `id`'s rect where [`hit_test`] lands on `id` (or one of its
/// children). Tries the center first, then a 9×5 grid. `Err(top id)` when every sample is
/// covered by another element.
pub fn press_point(root: &Element, id: &str) -> Result<(f64, f64), String> {
    let Some(e) = root.get(id) else { return Err(String::new()) };
    let Some(r) = e.rect else { return Err(String::new()) };
    let mine = |x: f64, y: f64| hit_test(root, x, y).map(|h| h.id == id || e.get(&h.id).is_some());
    let (cx, cy) = r.center();
    let mut first_cover = None;
    match mine(cx, cy) {
        Some(true) => return Ok((cx, cy)),
        Some(false) => first_cover = hit_test(root, cx, cy).map(|h| h.id.clone()),
        None => {}
    }
    for j in 1..=5 {
        for k in 1..=9 {
            let (x, y) = (r.x + r.w * k as f64 / 10.0, r.y + r.h * j as f64 / 6.0);
            match mine(x, y) {
                Some(true) => return Ok((x, y)),
                Some(false) if first_cover.is_none() => first_cover = hit_test(root, x, y).map(|h| h.id.clone()),
                _ => {}
            }
        }
    }
    Err(first_cover.unwrap_or_else(|| "nothing (zero-size element)".into()))
}

/// One term of a find query.
#[derive(Debug, Clone, PartialEq)]
pub enum Term {
    Role(String),
    /// glob over ids (`*` any run)
    Id(String),
    LabelContains(String),
    LabelEq(String),
    State(String),
    Text(String),
}

/// Parse `role:tab label~=design`, `id:pane:*`, `state:focused`, plain text.
pub fn parse_query(q: &str) -> Vec<Term> {
    let mut out = Vec::new();
    for tok in split_query(q) {
        let t = if let Some(v) = tok.strip_prefix("role:") {
            Term::Role(v.into())
        } else if let Some(v) = tok.strip_prefix("id:") {
            Term::Id(v.into())
        } else if let Some(v) = tok.strip_prefix("label~=") {
            Term::LabelContains(v.into())
        } else if let Some(v) = tok.strip_prefix("label=") {
            Term::LabelEq(v.into())
        } else if let Some(v) = tok.strip_prefix("state:") {
            Term::State(v.into())
        } else {
            Term::Text(tok)
        };
        out.push(t);
    }
    out
}

fn split_query(q: &str) -> Vec<String> {
    // whitespace split with "quoted values"
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut inq = false;
    for c in q.chars() {
        match c {
            '"' | '\'' => inq = !inq,
            c if c.is_whitespace() && !inq => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

pub fn glob(pat: &str, s: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let t: Vec<char> = s.chars().collect();
    let (mut pi, mut ti, mut star, mut mark) = (0, 0, None, 0);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            pi += 1;
            mark = ti;
        } else if let Some(sp) = star {
            pi = sp + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn matches(e: &Element, terms: &[Term]) -> bool {
    terms.iter().all(|t| match t {
        Term::Role(r) => e.role == *r,
        Term::Id(g) => glob(g, &e.id),
        Term::LabelContains(s) => e.label.to_lowercase().contains(&s.to_lowercase()),
        Term::LabelEq(s) => e.label == *s,
        Term::State(s) => e.state.iter().any(|x| x == s),
        Term::Text(s) => {
            let s = s.to_lowercase();
            e.label.to_lowercase().contains(&s) || e.id.to_lowercase().contains(&s)
        }
    })
}

/// `mmux ctl find <query>`.
pub fn find<'a>(root: &'a Element, query: &str) -> Vec<&'a Element> {
    let terms = parse_query(query);
    root.flatten().into_iter().filter(|e| !std::ptr::eq(*e, root) && matches(e, &terms)).collect()
}

/// `shot --marks`: numbered labels for visible leaf-ish elements with rects.
/// Returns (mark number → id) in tree order.
pub fn marks(root: &Element) -> Vec<(usize, String)> {
    root.flatten()
        .into_iter()
        .filter(|e| e.rect.is_some_and(|r| r.w > 0.0 && r.h > 0.0))
        .filter(|e| !matches!(e.role.as_str(), "window" | "group" | "tabbar"))
        .enumerate()
        .map(|(i, e)| (i + 1, e.id.clone()))
        .collect()
}

/// Ingest frames reported by Swift: replaces the window's map.
pub fn ingest_frames(store: &mut BTreeMap<u64, BTreeMap<String, RectF>>, window: u64, frames: Vec<(String, RectF)>) {
    store.insert(window, frames.into_iter().collect());
}

/// Center point of an element, for `click --el`.
pub fn center(root: &Element, id: &str) -> Option<(f64, f64)> {
    root.get(id).and_then(|e| e.rect).map(|r| r.center())
}

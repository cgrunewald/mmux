//! Test-only tracing capture: a process-global subscriber that records every
//! event (level, target, message, own fields, and the fields of every
//! enclosing span) so a test can assert a log line exists. Global (not
//! thread-local) so events from spawned tokio tasks are captured too; tests
//! filter by a field value unique to them.

use std::{
    collections::BTreeMap,
    fmt::Debug,
    sync::{Mutex, OnceLock},
};

use tracing::{
    field::{Field, Visit},
    span, Event, Level, Subscriber,
};
use tracing_subscriber::{layer::Context, prelude::*, registry::LookupSpan, Layer};

#[derive(Clone, Debug)]
pub struct Captured {
    pub level: Level,
    pub target: String,
    pub message: String,
    /// The event's own fields plus those of every enclosing span (inner wins).
    pub fields: BTreeMap<String, String>,
}

impl Captured {
    pub fn field(&self, k: &str) -> Option<&str> {
        self.fields.get(k).map(String::as_str)
    }
}

static EVENTS: Mutex<Vec<Captured>> = Mutex::new(Vec::new());
static INIT: OnceLock<()> = OnceLock::new();

#[derive(Default)]
struct Fields(BTreeMap<String, String>);
impl Visit for Fields {
    fn record_debug(&mut self, f: &Field, v: &dyn Debug) {
        self.0.insert(f.name().to_string(), format!("{v:?}"));
    }
    fn record_str(&mut self, f: &Field, v: &str) {
        self.0.insert(f.name().to_string(), v.to_string());
    }
}

struct SpanFields(BTreeMap<String, String>);

struct Cap;
impl<S: Subscriber + for<'a> LookupSpan<'a>> Layer<S> for Cap {
    fn on_new_span(&self, attrs: &span::Attributes<'_>, id: &span::Id, ctx: Context<'_, S>) {
        let mut f = Fields::default();
        attrs.record(&mut f);
        if let Some(s) = ctx.span(id) {
            s.extensions_mut().insert(SpanFields(f.0));
        }
    }
    fn on_record(&self, id: &span::Id, values: &span::Record<'_>, ctx: Context<'_, S>) {
        if let Some(s) = ctx.span(id) {
            let mut f = Fields::default();
            values.record(&mut f);
            let mut ext = s.extensions_mut();
            if let Some(sf) = ext.get_mut::<SpanFields>() {
                sf.0.extend(f.0);
            }
        }
    }
    fn on_event(&self, ev: &Event<'_>, ctx: Context<'_, S>) {
        let mut fields = BTreeMap::new();
        if let Some(scope) = ctx.event_scope(ev) {
            for s in scope.from_root() {
                if let Some(sf) = s.extensions().get::<SpanFields>() {
                    fields.extend(sf.0.clone());
                }
            }
        }
        let mut own = Fields::default();
        ev.record(&mut own);
        let message = own.0.remove("message").unwrap_or_default();
        fields.extend(own.0);
        EVENTS.lock().unwrap().push(Captured {
            level: *ev.metadata().level(),
            target: ev.metadata().target().to_string(),
            message,
            fields,
        });
    }
}

/// Install the capture subscriber (idempotent, process-global).
pub fn install() {
    INIT.get_or_init(|| {
        let _ = tracing_subscriber::registry().with(Cap).try_init();
    });
}

/// Every event captured so far that matches `pred`.
pub fn find(pred: impl Fn(&Captured) -> bool) -> Vec<Captured> {
    EVENTS.lock().unwrap().iter().filter(|e| pred(e)).cloned().collect()
}

/// Wait (up to `secs`) for an event matching `pred`; panics with the captured log if none.
pub async fn wait_for(secs: u64, what: &str, pred: impl Fn(&Captured) -> bool) -> Captured {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    loop {
        if let Some(e) = find(&pred).into_iter().next() {
            return e;
        }
        if std::time::Instant::now() > until {
            let all = EVENTS.lock().unwrap().clone();
            panic!("no captured event: {what}\ncaptured:\n{all:#?}");
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

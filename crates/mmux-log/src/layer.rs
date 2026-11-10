//! The JSON-lines file layer: one object per event.
//!
//! ```text
//!  {"ts":"2026-12-09T16:44:01.123Z","level":"info","component":"mmuxd","target":"mmuxd::apps",
//!   "msg":"…","pid":123,"node":"forge","version":"0.2.0", <span fields, root → leaf>, <event fields>}
//! ```
//!
//! Span fields are flattened (an inner span or the event wins on a clash); a
//! field that would overwrite a record key is stored as `field.<name>`. Every
//! string is redacted ([`crate::redact`]); a secret-named field is `***`.

use std::sync::{Arc, Mutex};

use serde_json::{Map, Value};
use tracing::{
    field::{Field, Visit},
    span, Event, Subscriber,
};
use tracing_subscriber::{layer::Context, registry::LookupSpan, Layer};

use crate::{redact, rotate::Rotator};

/// Keys every record has.
pub const RECORD_KEYS: &[&str] = &["ts", "level", "component", "target", "msg", "pid", "node", "version"];

/// Where records go and the fixed fields they carry.
pub struct Sink {
    pub rot: Mutex<Rotator>,
    pub component: &'static str,
    pub version: String,
    pub pid: u32,
}

impl Sink {
    /// Append one record (already a full object). Errors are dropped: logging never fails the caller.
    pub fn write(&self, rec: &Map<String, Value>) {
        let mut line = serde_json::to_vec(rec).unwrap_or_default();
        line.push(b'\n');
        if let Ok(mut r) = self.rot.lock() {
            let _ = r.write_line(&line);
        }
    }

    /// A record with the fixed fields filled in.
    pub fn record(&self, level: &str, target: &str, msg: &str) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("ts".into(), Value::String(crate::time::rfc3339_ms(crate::time::now_ms())));
        m.insert("level".into(), Value::String(level.to_owned()));
        m.insert("component".into(), Value::String(self.component.to_owned()));
        m.insert("target".into(), Value::String(target.to_owned()));
        m.insert("msg".into(), Value::String(redact::text(msg)));
        m.insert("pid".into(), Value::from(self.pid));
        m.insert("node".into(), Value::String(crate::node()));
        m.insert("version".into(), Value::String(self.version.clone()));
        m
    }
}

/// The span's recorded fields (stored in its extensions).
#[derive(Default)]
struct Fields(Vec<(String, Value)>);

#[derive(Default)]
struct Visitor {
    fields: Vec<(String, Value)>,
    msg: Option<String>,
}

impl Visitor {
    fn put(&mut self, f: &Field, v: Value) {
        let name = f.name();
        if name == "message" {
            self.msg = Some(match v {
                Value::String(s) => s,
                o => o.to_string(),
            });
            return;
        }
        let v = if redact::is_secret_key(name) {
            Value::String(redact::MASK.to_owned())
        } else {
            match v {
                Value::String(s) => Value::String(redact::text(&s)),
                o => o,
            }
        };
        self.fields.retain(|(k, _)| k != name);
        self.fields.push((name.to_owned(), v));
    }
}

impl Visit for Visitor {
    fn record_str(&mut self, f: &Field, v: &str) { self.put(f, Value::String(v.to_owned())) }
    fn record_i64(&mut self, f: &Field, v: i64) { self.put(f, Value::from(v)) }
    fn record_u64(&mut self, f: &Field, v: u64) { self.put(f, Value::from(v)) }
    fn record_bool(&mut self, f: &Field, v: bool) { self.put(f, Value::from(v)) }
    fn record_f64(&mut self, f: &Field, v: f64) { self.put(f, serde_json::Number::from_f64(v).map_or(Value::Null, Value::Number)) }
    fn record_error(&mut self, f: &Field, v: &(dyn std::error::Error + 'static)) { self.put(f, Value::String(v.to_string())) }
    fn record_debug(&mut self, f: &Field, v: &dyn std::fmt::Debug) { self.put(f, Value::String(format!("{v:?}"))) }
}

/// The file layer.
pub struct JsonLayer {
    pub sink: Arc<Sink>,
}

fn level_str(l: &tracing::Level) -> &'static str {
    match *l {
        tracing::Level::TRACE => "trace",
        tracing::Level::DEBUG => "debug",
        tracing::Level::INFO => "info",
        tracing::Level::WARN => "warn",
        tracing::Level::ERROR => "error",
    }
}

impl<S> Layer<S> for JsonLayer
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn on_new_span(&self, attrs: &span::Attributes<'_>, id: &span::Id, ctx: Context<'_, S>) {
        let Some(span) = ctx.span(id) else { return };
        let mut v = Visitor::default();
        attrs.record(&mut v);
        span.extensions_mut().insert(Fields(v.fields));
    }

    fn on_record(&self, id: &span::Id, values: &span::Record<'_>, ctx: Context<'_, S>) {
        let Some(span) = ctx.span(id) else { return };
        let mut v = Visitor::default();
        values.record(&mut v);
        let mut ext = span.extensions_mut();
        match ext.get_mut::<Fields>() {
            Some(f) => {
                for (k, val) in v.fields {
                    f.0.retain(|(x, _)| *x != k);
                    f.0.push((k, val));
                }
            }
            None => ext.insert(Fields(v.fields)),
        }
    }

    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
        let meta = event.metadata();
        let mut v = Visitor::default();
        event.record(&mut v);
        // tracing-log style events carry their real target in `log.target`
        let target = meta.target();
        let mut rec = self.sink.record(level_str(meta.level()), target, v.msg.as_deref().unwrap_or(""));
        let mut put = |k: String, val: Value| {
            let key = if RECORD_KEYS.contains(&k.as_str()) { format!("field.{k}") } else { k };
            rec.insert(key, val);
        };
        if let Some(scope) = ctx.event_scope(event) {
            let mut spans = Vec::new();
            for s in scope.from_root() {
                if let Some(f) = s.extensions().get::<Fields>() {
                    for (k, val) in &f.0 {
                        put(k.clone(), val.clone());
                    }
                }
                spans.push(s.name());
            }
            if !spans.is_empty() {
                put("spans".into(), Value::String(spans.join(":")));
            }
        }
        for (k, val) in v.fields {
            put(k, val);
        }
        self.sink.write(&rec);
    }
}

//! `keep_alive`: a request to `target` every `every` (a lease renewal, a
//! presence beat) on its own thread. The first beat goes out after `every`.
//! Each beat is one [`App::request`] (its own key, retried within `every`).
//! A reply error with reason `lease_lost` ends it and is reported once to the
//! callback; other errors are kept in [`KeepAlive::last_error`] and the beats
//! go on. Stops on [`KeepAlive::stop`], on drop, or when the app stops.

use std::{
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Condvar, Mutex,
    },
    thread,
    time::Duration,
};

use serde_json::Value;

use crate::{
    app::{lock, App, ReqOpts, Target},
    error::AppError,
};

/// The reason that ends a keep-alive (CONTRACTS §13).
pub const LEASE_LOST: &str = "lease_lost";

#[derive(Default)]
struct Shared {
    stop: Mutex<bool>,
    cv: Condvar,
    beats: AtomicU64,
    last_error: Mutex<Option<AppError>>,
    lost: Mutex<Option<AppError>>,
}

/// A running keep-alive; stops on [`KeepAlive::stop`] or drop.
pub struct KeepAlive {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for KeepAlive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.debug_struct("KeepAlive").field("beats", &self.beats()).field("stopped", &self.is_stopped()).finish() }
}

impl KeepAlive {
    /// No beat starts after this returns.
    pub fn stop(&self) {
        *lock(&self.shared.stop) = true;
        self.shared.cv.notify_all();
    }

    pub fn is_stopped(&self) -> bool { *lock(&self.shared.stop) }

    /// Beats sent (answered or not).
    pub fn beats(&self) -> u64 { self.shared.beats.load(Ordering::SeqCst) }

    /// The last beat's error, if it failed.
    pub fn last_error(&self) -> Option<AppError> { lock(&self.shared.last_error).clone() }

    /// The `lease_lost` error that ended it, if any.
    pub fn lost(&self) -> Option<AppError> { lock(&self.shared.lost).clone() }
}

impl Drop for KeepAlive {
    fn drop(&mut self) { self.stop() }
}

impl App {
    /// `app.keepAlive(target, topic, data, every)`.
    pub fn keep_alive(&self, target: Target, topic: &str, data: Value, every: Duration) -> Result<KeepAlive, AppError> { self.keep_alive_with(target, topic, data, every, |_| {}) }

    /// As [`App::keep_alive`], calling `on_lost` once when a beat's reply is `lease_lost`.
    pub fn keep_alive_with<F>(&self, target: Target, topic: &str, data: Value, every: Duration, on_lost: F) -> Result<KeepAlive, AppError>
    where
        F: FnOnce(AppError) + Send + 'static,
    {
        let every = every.max(Duration::from_millis(10));
        let shared = Arc::new(Shared::default());
        let (s, app, topic) = (shared.clone(), self.clone(), topic.to_owned());
        thread::Builder::new()
            .name("mmux-app-sdk-keepalive".into())
            .spawn(move || {
                let mut on_lost = Some(on_lost);
                loop {
                    {
                        let g = lock(&s.stop);
                        let (g, _) = s.cv.wait_timeout_while(g, every, |stop| !*stop).unwrap_or_else(|e| e.into_inner());
                        if *g || app.is_stopped() {
                            return;
                        }
                    }
                    s.beats.fetch_add(1, Ordering::SeqCst);
                    match app.request(&target, &topic, data.clone(), ReqOpts::timeout(every)) {
                        Ok(_) => *lock(&s.last_error) = None,
                        Err(e) if e.has_reason(LEASE_LOST) => {
                            *lock(&s.lost) = Some(e.clone());
                            *lock(&s.last_error) = Some(e.clone());
                            *lock(&s.stop) = true;
                            if let Some(f) = on_lost.take() {
                                f(e);
                            }
                            return;
                        }
                        Err(e) => *lock(&s.last_error) = Some(e),
                    }
                }
            })
            .map_err(|e| AppError::new(crate::ErrorCode::Internal, e.to_string()))?;
        Ok(KeepAlive { shared })
    }
}

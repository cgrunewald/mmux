//! ES module loader. h01 ships an in-memory loader (path → source, parsed on first import, cached) so the smoke
//! test exercises Boa's async `ModuleLoader` trait; h05 replaces it with `herdr`/`gpui-kit`/`fs/promises`/relative resolution.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;

use boa_engine::module::ModuleRequest;
use boa_engine::module::{ModuleLoader, Referrer};
use boa_engine::{js_error, Context, JsResult, JsString, Module, Source};

/// In-memory loader. Specifiers starting with `./` or `../` resolve against the referrer's path; others are
/// looked up verbatim. Each path parses once; later imports get the cached `Module`.
#[derive(Default)]
pub struct MemLoader {
    sources: RefCell<HashMap<PathBuf, String>>,
    cache: RefCell<HashMap<PathBuf, Module>>,
}

impl MemLoader {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&self, path: impl Into<PathBuf>, src: impl Into<String>) {
        let path = path.into();
        self.cache.borrow_mut().remove(&path);
        self.sources.borrow_mut().insert(path, src.into());
    }

    /// Parse (or return the cached) module at `path`.
    pub fn load(&self, path: &Path, context: &mut Context) -> JsResult<Module> {
        if let Some(m) = self.cache.borrow().get(path) {
            return Ok(m.clone());
        }
        let src = self
            .sources
            .borrow()
            .get(path)
            .cloned()
            .ok_or_else(|| js_error!(TypeError: "module not found: {}", path.display()))?;
        let module = Module::parse(
            Source::from_bytes(src.as_bytes()).with_path(path),
            None,
            context,
        )?;
        self.cache
            .borrow_mut()
            .insert(path.to_path_buf(), module.clone());
        Ok(module)
    }
}

/// `./x.js` / `../x.js` against the referrer's directory; anything else verbatim. Lexical (no filesystem).
pub fn resolve(specifier: &JsString, referrer: Option<&Path>) -> JsResult<PathBuf> {
    let spec = specifier.to_std_string_escaped();
    if !(spec.starts_with("./") || spec.starts_with("../")) {
        return Ok(PathBuf::from(spec));
    }
    let dir = referrer
        .and_then(Path::parent)
        .ok_or_else(|| js_error!(TypeError: "relative import {spec:?} without a referrer path"))?;
    let mut out = PathBuf::new();
    for c in dir.join(&spec).components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    Ok(out)
}

impl ModuleLoader for MemLoader {
    async fn load_imported_module(
        self: Rc<Self>,
        referrer: Referrer,
        request: ModuleRequest,
        context: &RefCell<&mut Context>,
    ) -> JsResult<Module> {
        let path = resolve(request.specifier(), referrer.path())?;
        self.load(&path, &mut context.borrow_mut())
    }
}

//! ES module loaders.
//!
//! - [`ModLoader`] (h05, what [`super::runtime::Runtime`] uses): bare specifiers resolve to **native modules**
//!   registered with [`ModLoader::register`] (`herdr`, `gpui-kit`, `gpui-base`, `fs/promises`, …; built lazily
//!   as synthetic modules on first import, then cached for the life of the loader). `./x.js` / `../x.js` (and
//!   absolute paths) resolve against the importing file and must stay inside the app home; each file is read from
//!   disk, parsed once per build and cached, so module top level runs once per source version and is shared by
//!   every copy. [`ModLoader::clear_files`] drops the file cache (hot reload).
//!   Files are cached per **realm** ([`super::realms`]): a module runs in the realm of the mod (bundle) that
//!   loaded it, and a file another bundle imports gets its own instance in that bundle's realm (no object of
//!   one bundle's realm reaches another's through a shared module). Natives are built in the host realm and
//!   hardened ([`super::realms::harden`]) before any mod sees them.
//! - [`MemLoader`] (h01): in-memory path → source, used by the smoke test and `Engine` until h13 switches it.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;

use boa_engine::module::ModuleRequest;
use boa_engine::module::SyntheticModuleInitializer;
use boa_engine::module::{ModuleLoader, Referrer};
use boa_engine::object::ObjectInitializer;
use boa_engine::property::{Attribute, PropertyKey};
use boa_engine::realm::Realm;
use boa_engine::{js_error, Context, JsObject, JsResult, JsString, JsValue, Module, Source};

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
        mmux_js::nesting::check(&src).map_err(|e| js_error!(SyntaxError: "{}: {}", path.display(), e))?;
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
    let dir = referrer.and_then(Path::parent).ok_or_else(
        || js_error!(TypeError: "relative import {:?} without a referrer path", spec),
    )?;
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

/// Builds a native module's exports: `(export name, value)` pairs. `"default"` is the default export.
/// Called once, on the first import of that module (inside the shared realm, on the engine thread).
pub type NativeModuleBuilder = Rc<dyn Fn(&mut Context) -> JsResult<Vec<(String, JsValue)>>>;

struct Native {
    builder: NativeModuleBuilder,
    module: Option<Module>,
}

/// `(len, mtime)` of a source file when it was loaded; a change means a new source version.
pub type Fingerprint = (u64, Option<std::time::SystemTime>);

pub fn fingerprint(path: &Path) -> Option<Fingerprint> {
    let md = std::fs::metadata(path).ok()?;
    Some((md.len(), md.modified().ok()))
}

/// (realm slot, absolute path) of a cached file module.
type FileKey = (usize, PathBuf);

/// The runtime's module loader. See the module docs.
pub struct ModLoader {
    home: PathBuf,
    natives: RefCell<HashMap<String, Native>>,
    /// (realm slot, path) → module. Slot = index in `realms`.
    files: RefCell<HashMap<FileKey, (Option<Fingerprint>, Module)>>,
    /// Realms modules were parsed in (slot order). `Realm` is `Eq` but not `Hash`; there are a handful.
    realms: RefCell<Vec<Realm>>,
}

impl ModLoader {
    /// `home` = the app home root; file imports outside it are refused.
    pub fn new(home: impl Into<PathBuf>) -> Self {
        ModLoader {
            home: super::fs::normalize(&home.into()),
            natives: RefCell::default(),
            files: RefCell::default(),
            realms: RefCell::default(),
        }
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    /// Registers (or replaces) a native module. Replacing drops the cached module, so later imports (e.g. after
    /// a reload) see the new exports; modules already linked keep the old bindings.
    pub fn register(&self, name: &str, builder: NativeModuleBuilder) {
        self.natives.borrow_mut().insert(
            name.to_string(),
            Native {
                builder,
                module: None,
            },
        );
    }

    pub fn is_native(&self, name: &str) -> bool {
        self.natives.borrow().contains_key(name)
    }

    /// The synthetic module for native `name`, building it on first use.
    pub fn native(&self, name: &str, context: &mut Context) -> JsResult<Module> {
        let builder = {
            let natives = self.natives.borrow();
            let n = natives
                .get(name)
                .ok_or_else(|| js_error!(TypeError: "unknown module {:?}", name))?;
            if let Some(m) = &n.module {
                return Ok(m.clone());
            }
            n.builder.clone()
        };
        // natives live in the host realm (an import from a mod's realm must not build them there) and are
        // hardened: every realm shares them
        let host = super::realms::host_realm(context);
        let saved = host.map(|r| context.enter_realm(r));
        let built = builder(context).and_then(|exports| {
            for (_, v) in &exports {
                super::realms::harden(v, context)?;
            }
            Ok(exports)
        });
        let r = built.map(|exports| Self::synthetic(name, exports, context));
        if let Some(r) = saved {
            context.enter_realm(r);
        }
        let module = r?;
        if let Some(n) = self.natives.borrow_mut().get_mut(name) {
            n.module = Some(module.clone());
        }
        Ok(module)
    }

    fn synthetic(name: &str, exports: Vec<(String, JsValue)>, context: &mut Context) -> Module {
        let names: Vec<JsString> = exports
            .iter()
            .map(|(k, _)| JsString::from(k.as_str()))
            .collect();
        let mut init = ObjectInitializer::new(context);
        for (k, v) in exports {
            init.property(JsString::from(k.as_str()), v, Attribute::all());
        }
        let holder: JsObject = init.build();
        let module = Module::synthetic(
            &names,
            SyntheticModuleInitializer::from_copy_closure_with_captures(
                |m, holder: &JsObject, ctx| {
                    for key in holder.own_property_keys(ctx)? {
                        if let PropertyKey::String(name) = &key {
                            let v = holder.get(key.clone(), ctx)?;
                            m.set_export(name, v)?;
                        }
                    }
                    Ok(())
                },
                holder,
            ),
            Some(PathBuf::from(format!("native:{name}"))),
            None,
            context,
        );
        module
    }

    /// Resolves a specifier against the importing file. Natives win for bare names.
    pub fn resolve_specifier(&self, spec: &str, referrer: Option<&Path>) -> JsResult<Resolved> {
        if self.is_native(spec) {
            return Ok(Resolved::Native(spec.to_string()));
        }
        let path = if spec.starts_with("./") || spec.starts_with("../") {
            resolve(&JsString::from(spec), referrer.filter(|p| p.is_absolute()))?
        } else if spec.starts_with('/') {
            super::fs::normalize(Path::new(spec))
        } else {
            return Err(
                js_error!(TypeError: "unknown module {:?} (mods can import herdr, gpui-kit, gpui-base, fs/promises, buffer, crypto and relative ./files)", spec),
            );
        };
        if !path.starts_with(&self.home) {
            return Err(js_error!(TypeError: "import {:?} leaves the app home", spec));
        }
        Ok(Resolved::File(path))
    }

    fn slot(&self, realm: &Realm) -> usize {
        let mut realms = self.realms.borrow_mut();
        if let Some(i) = realms.iter().position(|r| r == realm) {
            return i;
        }
        realms.push(realm.clone());
        realms.len() - 1
    }

    /// Parses (or returns the cached) source module at absolute `path` in the current realm.
    pub fn load_file(&self, path: &Path, context: &mut Context) -> JsResult<Module> {
        let realm = context.realm().clone();
        self.load_file_in(path, realm, context)
    }

    /// Parses (or returns the cached) source module at absolute `path`, as a module of `realm`.
    pub fn load_file_in(&self, path: &Path, realm: Realm, context: &mut Context) -> JsResult<Module> {
        let key = (self.slot(&realm), path.to_path_buf());
        if let Some((_, m)) = self.files.borrow().get(&key) {
            return Ok(m.clone());
        }
        let fp = fingerprint(path);
        let src = std::fs::read(path)
            .map_err(|e| js_error!(TypeError: "cannot read module {}: {}", path.display(), e))?;
        mmux_js::nesting::check(&String::from_utf8_lossy(&src))
            .map_err(|e| js_error!(SyntaxError: "{}: {}", path.display(), e))?;
        let module = Module::parse(Source::from_bytes(&src).with_path(path), Some(realm), context)
            .map_err(|e| with_parse_location(e, path))?;
        self.files.borrow_mut().insert(key, (fp, module.clone()));
        Ok(module)
    }

    /// Every file loaded since the last [`Self::clear_files`], with its fingerprint at load time.
    pub fn loaded_files(&self) -> Vec<(PathBuf, Option<Fingerprint>)> {
        self.files
            .borrow()
            .iter()
            .map(|((_, p), (fp, _))| (p.clone(), *fp))
            .collect::<std::collections::BTreeMap<_, _>>()
            .into_iter()
            .collect()
    }

    /// Whether any loaded file changed on disk (size, mtime, or vanished).
    pub fn files_changed(&self) -> bool {
        self.files
            .borrow()
            .iter()
            .any(|((_, p), (fp, _))| fingerprint(p) != *fp)
    }

    /// Drops every cached file module: the next import re-reads and re-evaluates (new build).
    pub fn clear_files(&self) {
        self.files.borrow_mut().clear();
    }
}

/// Boa parse errors say "… at line N, col M" without a file; rewrite to "…\n    at <path>:N:M" so the Diag gets
/// file and line.
fn with_parse_location(e: boa_engine::JsError, path: &Path) -> boa_engine::JsError {
    let msg = match e.as_native() {
        Some(n) => n.message().to_string(),
        None => return e,
    };
    let Some(i) = msg.rfind(" at line ") else {
        return e;
    };
    let (text, loc) = msg.split_at(i);
    let mut nums = loc
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty());
    let (Some(line), col) = (nums.next(), nums.next().unwrap_or("1")) else {
        return e;
    };
    boa_engine::JsNativeError::syntax()
        .with_message(format!("{text}\n    at {}:{line}:{col}", path.display()))
        .into()
}

/// A resolved import.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolved {
    Native(String),
    File(PathBuf),
}

impl ModuleLoader for ModLoader {
    async fn load_imported_module(
        self: Rc<Self>,
        referrer: Referrer,
        request: ModuleRequest,
        context: &RefCell<&mut Context>,
    ) -> JsResult<Module> {
        let spec = request.specifier().to_std_string_escaped();
        match self.resolve_specifier(&spec, referrer.path())? {
            Resolved::Native(name) => self.native(&name, &mut context.borrow_mut()),
            Resolved::File(path) => {
                // the importing module's realm (a dynamic import from a script: the realm it names)
                let realm = match &referrer {
                    Referrer::Module(m) => Some(m.realm().clone()),
                    Referrer::Realm(r) => Some(r.clone()),
                    Referrer::Script(_) => None,
                };
                let mut ctx = context.borrow_mut();
                let realm = realm.unwrap_or_else(|| ctx.realm().clone());
                self.load_file_in(&path, realm, &mut ctx)
            }
        }
    }
}

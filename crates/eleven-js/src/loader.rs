//! ES module loading for pages: resolution through an import map, and
//! network fetches through the same SSRF-checked client as `fetch`.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use deno_core::{
    ModuleLoadOptions, ModuleLoadReferrer, ModuleLoadResponse, ModuleLoader, ModuleSource,
    ModuleSourceCode, ModuleSpecifier, ModuleType, OpState, ResolutionKind,
};
use deno_error::JsErrorBox;
use url::Url;

use crate::ops::NetState;

/// WHATWG import map (simplified: `imports` and `scopes`).
#[derive(Debug, Default, Clone)]
pub struct ImportMap {
    imports: BTreeMap<String, String>,
    scopes: Vec<(String, BTreeMap<String, String>)>,
}

fn normalize_key(key: &str, base: &Url) -> String {
    let url_like = key.starts_with('/')
        || key.starts_with("./")
        || key.starts_with("../")
        || Url::parse(key).is_ok();
    if url_like {
        if let Ok(u) = base.join(key) {
            return u.to_string();
        }
    }
    key.to_owned()
}

fn parse_table(v: &serde_json::Value, base: &Url) -> Result<BTreeMap<String, String>, String> {
    let obj = v.as_object().ok_or("import map table must be an object")?;
    let mut out = BTreeMap::new();
    for (k, v) in obj {
        // Entries with non-string or unresolvable targets are ignored.
        let Some(target) = v.as_str() else { continue };
        let resolved = if target.starts_with('/')
            || target.starts_with("./")
            || target.starts_with("../")
            || Url::parse(target).is_ok()
        {
            match base.join(target) {
                Ok(u) => u.to_string(),
                Err(_) => continue,
            }
        } else {
            continue;
        };
        out.insert(normalize_key(k, base), resolved);
    }
    Ok(out)
}

fn match_table(table: &BTreeMap<String, String>, spec: &str) -> Option<String> {
    if let Some(v) = table.get(spec) {
        return Some(v.clone());
    }
    table
        .iter()
        .filter(|(k, _)| k.ends_with('/') && spec.starts_with(k.as_str()))
        .max_by_key(|(k, _)| k.len())
        .map(|(k, v)| format!("{v}{}", &spec[k.len()..]))
}

impl ImportMap {
    /// Parse an import map document; relative URLs resolve against `base`.
    pub fn parse(json: &str, base: &Url) -> Result<Self, String> {
        let v: serde_json::Value =
            serde_json::from_str(json).map_err(|e| format!("invalid import map: {e}"))?;
        let imports = match v.get("imports") {
            Some(i) => parse_table(i, base)?,
            None => BTreeMap::new(),
        };
        let mut scopes = Vec::new();
        if let Some(s) = v.get("scopes").and_then(|s| s.as_object()) {
            for (prefix, table) in s {
                scopes.push((normalize_key(prefix, base), parse_table(table, base)?));
            }
        }
        scopes.sort_by_key(|(p, _)| std::cmp::Reverse(p.len()));
        Ok(Self { imports, scopes })
    }

    /// Add the rules of `other` (a later import map extends, never replaces).
    pub fn merge(&mut self, other: ImportMap) {
        for (k, v) in other.imports {
            self.imports.entry(k).or_insert(v);
        }
        self.scopes.extend(other.scopes);
        self.scopes.sort_by_key(|(p, _)| std::cmp::Reverse(p.len()));
    }

    /// Resolve `specifier` as imported from `referrer`.
    pub fn resolve(&self, specifier: &str, referrer: &str) -> Result<Url, String> {
        let as_url = if specifier.starts_with('/')
            || specifier.starts_with("./")
            || specifier.starts_with("../")
        {
            Url::parse(referrer)
                .ok()
                .and_then(|b| b.join(specifier).ok())
        } else {
            Url::parse(specifier).ok()
        };
        let normalized = as_url
            .as_ref()
            .map_or_else(|| specifier.to_owned(), ToString::to_string);
        for (prefix, table) in &self.scopes {
            let in_scope = referrer == prefix
                || (prefix.ends_with('/') && referrer.starts_with(prefix.as_str()));
            if in_scope {
                if let Some(hit) = match_table(table, &normalized) {
                    return Url::parse(&hit).map_err(|e| e.to_string());
                }
            }
        }
        if let Some(hit) = match_table(&self.imports, &normalized) {
            return Url::parse(&hit).map_err(|e| e.to_string());
        }
        as_url.ok_or_else(|| format!("Failed to resolve module specifier \"{specifier}\""))
    }
}

/// Import map storage in `OpState`.
#[derive(Default)]
pub struct ModuleState {
    pub import_map: ImportMap,
    /// Document URL: the referrer for scripts that are not themselves modules.
    pub base: Option<Url>,
}

/// Module loader for pages. It reaches the runtime's `OpState` (for the
/// import map and the HTTP client) through a handle attached after the
/// runtime is built.
#[derive(Default)]
pub struct PageLoader {
    state: RefCell<Option<Rc<RefCell<OpState>>>>,
}

impl PageLoader {
    pub fn new() -> Rc<Self> {
        Rc::new(Self::default())
    }

    pub fn attach(&self, state: Rc<RefCell<OpState>>) {
        *self.state.borrow_mut() = Some(state);
    }

    fn state(&self) -> Option<Rc<RefCell<OpState>>> {
        self.state.borrow().clone()
    }
}

fn is_html(content_type: Option<&str>) -> bool {
    content_type.is_some_and(|c| c.to_ascii_lowercase().contains("text/html"))
}

impl ModuleLoader for PageLoader {
    fn resolve(
        &self,
        specifier: &str,
        referrer: &str,
        _kind: ResolutionKind,
    ) -> Result<ModuleSpecifier, JsErrorBox> {
        let (map, base) = self
            .state()
            .and_then(|s| {
                s.borrow()
                    .try_borrow::<ModuleState>()
                    .map(|m| (m.import_map.clone(), m.base.clone()))
            })
            .unwrap_or_default();
        // Dynamic imports from classic scripts carry a synthetic referrer
        // (`ext:...`, `<eval>`); resolve those against the document.
        let referrer = if referrer.starts_with("http://") || referrer.starts_with("https://") {
            referrer.to_owned()
        } else {
            base.map_or_else(|| referrer.to_owned(), |b| b.to_string())
        };
        map.resolve(specifier, &referrer)
            .map_err(JsErrorBox::generic)
    }

    fn load(
        &self,
        specifier: &ModuleSpecifier,
        _referrer: Option<&ModuleLoadReferrer>,
        _options: ModuleLoadOptions,
    ) -> ModuleLoadResponse {
        let url = specifier.clone();
        if !matches!(url.scheme(), "http" | "https") {
            return ModuleLoadResponse::Sync(Err(JsErrorBox::generic(format!(
                "cannot load module {url}: unsupported scheme"
            ))));
        }
        let client = self
            .state()
            .ok_or_else(|| JsErrorBox::generic("no runtime"))
            .and_then(|s| {
                let mut st = s.borrow_mut();
                let net = st
                    .try_borrow_mut::<NetState>()
                    .ok_or_else(|| JsErrorBox::generic("network unavailable"))?;
                net.client()
            });
        let client = match client {
            Ok(c) => c,
            Err(e) => return ModuleLoadResponse::Sync(Err(e)),
        };
        ModuleLoadResponse::Async(Box::pin(async move {
            let resp = client
                .send(eleven_net::Request::get(url.clone()))
                .await
                .map_err(|e| JsErrorBox::generic(format!("failed to load module {url}: {e}")))?;
            if !(200..300).contains(&resp.status) {
                return Err(JsErrorBox::generic(format!(
                    "failed to load module {url}: HTTP {}",
                    resp.status
                )));
            }
            if is_html(resp.content_type()) {
                return Err(JsErrorBox::generic(format!(
                    "failed to load module {url}: unexpected MIME type text/html"
                )));
            }
            Ok(ModuleSource::new(
                ModuleType::JavaScript,
                ModuleSourceCode::String(resp.text().into()),
                &url,
                None,
            ))
        }))
    }
}

//! Embeddable, synchronous page API: [`Browser`] holds shared state (cookies,
//! policy), [`Page`] loads documents and evaluates scripts. Every request
//! goes through the SSRF policy; `allow_private_network` is the only opt-out.

use std::sync::Arc;
use std::time::Duration;

use eleven_cdp::{NavOutcome, Settings, Worker, WorkerError};
use serde_json::{json, Value};

pub use eleven_cdp::NavOutcome as Navigation;
pub use eleven_net::CookieJar as CookieStore;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("could not start the page worker: {0}")]
    Start(String),
    #[error("{0}")]
    Worker(#[from] WorkerError),
    #[error("navigation failed: {0}")]
    Navigation(String),
    #[error("javascript error: {0}")]
    Script(String),
    #[error("{0}")]
    Action(String),
    #[error("screenshot failed: {0}")]
    Screenshot(String),
}

pub type Result<T> = std::result::Result<T, Error>;

/// Shared configuration and cookie jar for the pages it creates.
#[derive(Debug, Clone)]
pub struct Browser {
    settings: Settings,
    user_agent: Option<String>,
}

impl Default for Browser {
    fn default() -> Self {
        Self::new()
    }
}

impl Browser {
    pub fn new() -> Self {
        Self {
            settings: Settings::default(),
            user_agent: None,
        }
    }

    /// Allow loopback, private and link-local targets (off by default).
    #[must_use]
    pub fn allow_private_network(mut self, yes: bool) -> Self {
        self.settings.allow_private_network = yes;
        self
    }

    #[must_use]
    pub fn navigation_timeout(mut self, d: Duration) -> Self {
        self.settings.navigation_timeout = d;
        self
    }

    #[must_use]
    pub fn user_agent(mut self, ua: impl Into<String>) -> Self {
        self.user_agent = Some(ua.into());
        self
    }

    /// The cookie jar shared by all pages of this browser.
    pub fn cookies(&self) -> Arc<CookieStore> {
        self.settings.jar.clone()
    }

    pub fn new_page(&self) -> Result<Page> {
        let worker = Worker::spawn(&self.settings).map_err(|e| Error::Start(e.to_string()))?;
        worker.rules().set_user_agent(self.user_agent.clone());
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| Error::Start(e.to_string()))?;
        Ok(Page {
            worker,
            rt,
            last: None,
        })
    }
}

/// One page: its own JS engine and DOM on a dedicated worker thread.
pub struct Page {
    worker: Worker,
    rt: tokio::runtime::Runtime,
    last: Option<NavOutcome>,
}

impl Page {
    /// Load `url`, run its scripts and wait for the page to settle.
    pub fn goto(&mut self, url: &str) -> Result<&NavOutcome> {
        let out = self.rt.block_on(self.worker.navigate(url, Vec::new()))?;
        if let Some(e) = &out.error {
            return Err(Error::Navigation(e.clone()));
        }
        Ok(self.last.insert(out))
    }

    /// Follow navigations the page asked for (link clicks, form submits).
    pub fn follow(&mut self) -> Result<Option<&NavOutcome>> {
        match self.rt.block_on(self.worker.follow())? {
            Some(o) => Ok(Some(self.last.insert(o))),
            None => Ok(None),
        }
    }

    pub fn url(&self) -> Option<&str> {
        self.last.as_ref().map(|o| o.url.as_str())
    }

    pub fn title(&self) -> Option<&str> {
        self.last.as_ref().map(|o| o.title.as_str())
    }

    pub fn status(&self) -> Option<u16> {
        self.last.as_ref().map(|o| o.status)
    }

    /// Evaluate an expression and return its JSON value. This is the page
    /// scripting API: the code runs inside the sandboxed page engine (own V8
    /// isolate, watchdog, SSRF-gated network), never in the host process.
    pub fn eval(&mut self, expression: &str) -> Result<Value> {
        let v = self.rt.block_on(self.worker.runtime(
            "Runtime.evaluate",
            json!({ "expression": expression, "returnByValue": true, "awaitPromise": true }),
        ))?;
        if let Some(e) = v.get("__error") {
            return Err(Error::Script(
                e["message"].as_str().unwrap_or("failed").into(),
            ));
        }
        if let Some(d) = v.get("exceptionDetails") {
            let msg = d["exception"]["description"]
                .as_str()
                .or_else(|| d["text"].as_str())
                .unwrap_or("exception");
            return Err(Error::Script(msg.to_owned()));
        }
        Ok(v["result"]["value"].clone())
    }

    fn eval_string(&mut self, expression: &str) -> Result<String> {
        Ok(self
            .eval(expression)?
            .as_str()
            .unwrap_or_default()
            .to_owned())
    }

    /// The serialized document.
    pub fn content(&mut self) -> Result<String> {
        self.eval_string("document.documentElement.outerHTML")
    }

    /// The text content of the body.
    pub fn text(&mut self) -> Result<String> {
        self.eval_string("document.body ? document.body.textContent : ''")
    }

    /// Absolute hrefs of all links.
    pub fn links(&mut self) -> Result<Vec<String>> {
        let v = self.eval(
            "Array.from(document.querySelectorAll('a[href]'), a => new URL(a.getAttribute('href'), location.href).href)",
        )?;
        Ok(v.as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default())
    }

    /// Run `body` (JS using `el`, the first match of `selector`) and map a
    /// missing or unusable element to [`Error::Action`].
    fn act(&mut self, selector: &str, body: &str) -> Result<()> {
        let sel = serde_json::to_string(selector).map_err(|e| Error::Script(e.to_string()))?;
        let js = format!(
            "(function(){{var el=document.querySelector({sel});\
             if(!el)return 'no element matches '+{sel};\
             if(el.hasAttribute('disabled'))return 'element is disabled';\
             var fire=function(t,i){{el.dispatchEvent(new Event(t,Object.assign({{bubbles:true,cancelable:true}},i||{{}})))}};\
             var kb=function(t,k){{var e=new Event(t,{{bubbles:true,cancelable:true}});e.key=k;el.dispatchEvent(e);return e}};\
             {body}\
             return null}})()"
        );
        match self.eval(&js)? {
            Value::Null => Ok(()),
            Value::String(m) => Err(Error::Action(format!("{selector}: {m}"))),
            _ => Ok(()),
        }
    }

    /// Click the first element matching `selector`, then load any navigation
    /// the click caused (link, form submit).
    pub fn click(&mut self, selector: &str) -> Result<()> {
        self.act(
            selector,
            "fire('mousedown');if(el.focus)el.focus();fire('mouseup');el.click();",
        )?;
        self.follow()?;
        Ok(())
    }

    /// Replace the value of a text field and fire `input` and `change`.
    pub fn fill(&mut self, selector: &str, value: &str) -> Result<()> {
        let v = serde_json::to_string(value).map_err(|e| Error::Script(e.to_string()))?;
        self.act(
            selector,
            &format!(
                "if(el.hasAttribute('readonly'))return 'element is read-only';\
                 if(!/^(input|textarea)$/.test(el.localName))return 'not a text field';\
                 if(el.focus)el.focus();el.value={v};fire('input');fire('change');"
            ),
        )
    }

    /// Type text one character at a time (keydown, input, keyup per key).
    pub fn type_text(&mut self, selector: &str, text: &str) -> Result<()> {
        let t = serde_json::to_string(text).map_err(|e| Error::Script(e.to_string()))?;
        self.act(
            selector,
            &format!(
                "if(!/^(input|textarea)$/.test(el.localName))return 'not a text field';\
                 if(el.focus)el.focus();\
                 for(var c of {t}){{kb('keydown',c);\
                 el.value=(el.value||'')+c;fire('input');\
                 kb('keyup',c);}}\
                 fire('change');"
            ),
        )
    }

    /// Press one key on the element. `Enter` in a text field submits its form.
    pub fn press(&mut self, selector: &str, key: &str) -> Result<()> {
        let k = serde_json::to_string(key).map_err(|e| Error::Script(e.to_string()))?;
        self.act(
            selector,
            &format!(
                "var k={k};var d=kb('keydown',k);\
                 if(!d.defaultPrevented&&k==='Enter'&&el.form){{el.form.requestSubmit();}}\
                 kb('keyup',k);"
            ),
        )?;
        self.follow()?;
        Ok(())
    }

    /// Choose the option of a `<select>` whose value or text equals `value`.
    pub fn select_option(&mut self, selector: &str, value: &str) -> Result<()> {
        let v = serde_json::to_string(value).map_err(|e| Error::Script(e.to_string()))?;
        self.act(
            selector,
            &format!(
                "if(el.localName!=='select')return 'not a select';\
                 var o=Array.from(el.querySelectorAll('option')),w={v},\
                 m=o.find(function(x){{return x.getAttribute('value')===w}})||\
                 o.find(function(x){{return x.textContent.trim()===w}});\
                 if(!m)return 'no option '+w;\
                 for(var x of o)x.selected=(x===m);\
                 el.value=m.hasAttribute('value')?m.getAttribute('value'):m.textContent.trim();\
                 fire('input');fire('change');"
            ),
        )
    }

    /// Render the page to PNG bytes (viewport 800x600 unless `full_page`).
    /// Needs a build with the `render` feature.
    pub fn screenshot(&mut self, full_page: bool) -> Result<Vec<u8>> {
        let v = self.rt.block_on(self.worker.runtime(
            "Runtime.evaluate",
            json!({ "expression": eleven_cdp::SNAPSHOT_FULL_JS, "returnByValue": true, "awaitPromise": true }),
        ))?;
        let snap = eleven_cdp::snapshot_from_result(&v)
            .ok_or_else(|| Error::Screenshot("the page could not be captured".into()))?;
        eleven_cdp::png_from_snapshot(snap, full_page).map_err(Error::Screenshot)
    }

    /// Snapshots of the elements matching a CSS selector.
    pub fn select(&mut self, selector: &str) -> Result<Vec<Element>> {
        let sel = serde_json::to_string(selector).map_err(|e| Error::Script(e.to_string()))?;
        let v = self.eval(&format!(
            "Array.from(document.querySelectorAll({sel}), e => ({{tag: e.localName, text: e.textContent, html: e.outerHTML, attrs: Object.fromEntries(e.getAttributeNames().map(n => [n, e.getAttribute(n)]))}}))"
        ))?;
        let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
        Ok(v.as_array()
            .map(|a| {
                a.iter()
                    .map(|e| Element {
                        tag: text(&e["tag"]),
                        text: text(&e["text"]),
                        html: text(&e["html"]),
                        attrs: e["attrs"]
                            .as_object()
                            .map(|m| m.iter().map(|(k, v)| (k.clone(), text(v))).collect())
                            .unwrap_or_default(),
                    })
                    .collect()
            })
            .unwrap_or_default())
    }
}

/// A snapshot of one matched element.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Element {
    pub tag: String,
    pub text: String,
    pub html: String,
    pub attrs: Vec<(String, String)>,
}

impl Element {
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

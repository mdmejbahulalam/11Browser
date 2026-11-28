# Use as a Rust library

```toml
[dependencies]
eleven = { path = "crates/eleven" }   # features: render, stealth
```
```rust
let browser = eleven::Browser::new();            // .allow_private_network(true), .user_agent(..), .navigation_timeout(..)
let mut page = browser.new_page()?;
page.goto("https://example.com")?;
println!("{}", page.title().unwrap_or_default());
for el in page.select("a[href]")? { println!("{:?}", el.attr("href")); }
let n = page.eval("document.links.length")?;      // serde_json::Value
```
`Page` also has `content`, `text`, `links`, `follow` (load navigations the page requested), `url`, `status`. `Browser::cookies()` returns the shared jar. The API is synchronous; each page owns a worker thread and a small runtime, so do not call it from inside another Tokio runtime. Actions take a CSS selector: `click` (then follows the navigation), `fill`, `type_text`, `press`, `select_option`, and `screenshot(full_page)` (render builds, PNG bytes). Missing or disabled elements give `Error::Action`.

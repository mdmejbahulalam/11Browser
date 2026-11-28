//! Embeddable 11Browser.
//!
//! ```no_run
//! let mut page = eleven::Browser::new().new_page()?;
//! page.goto("https://example.com")?;
//! println!("{}", page.text()?);
//! # Ok::<(), eleven::Error>(())
//! ```

pub use eleven_browser::{Browser, CookieStore, Element, Error, Navigation, Page, Result};

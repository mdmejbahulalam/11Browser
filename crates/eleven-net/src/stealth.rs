//! Consistent browser identity (feature `stealth`).
//!
//! One seed picks one coherent identity: User-Agent, client hints headers,
//! Accept-Language, and the navigator and screen values the page sees. It
//! makes the process present a normal, internally consistent Chrome-like
//! browser and masks the `navigator.webdriver` automation marker. It is not
//! a bot-detection bypass: TLS and HTTP/2 fingerprints are those of rustls
//! and hyper, headers keep hyper's order, and there is no CAPTCHA, behavior
//! or IP-reputation tooling.

use std::hash::{BuildHasher, Hasher};
use std::sync::{Arc, OnceLock};

use serde_json::json;

/// Chrome major version the identity claims.
pub const CHROME_MAJOR: u32 = 140;

#[derive(Debug)]
pub struct Identity {
    pub seed: u64,
    pub user_agent: String,
    /// Headers every request carries unless the caller sets them.
    pub headers: Vec<(&'static str, String)>,
    pub hardware_concurrency: u32,
    pub screen: (u32, u32),
    /// Host suffixes whose requests are refused (from `--tracker-list`).
    pub blocked_hosts: Vec<String>,
    brands: Vec<(&'static str, &'static str)>,
}

static ACTIVE: OnceLock<Arc<Identity>> = OnceLock::new();

/// A fresh random seed.
pub fn random_seed() -> u64 {
    std::collections::hash_map::RandomState::new()
        .build_hasher()
        .finish()
}

/// The identity of this process, if [`activate`] ran.
pub fn active() -> Option<Arc<Identity>> {
    ACTIVE.get().cloned()
}

/// Fix the identity for the whole process (first call wins).
pub fn activate(seed: u64, blocked_hosts: Vec<String>) -> Arc<Identity> {
    ACTIVE
        .get_or_init(|| Arc::new(Identity::from_seed(seed, blocked_hosts)))
        .clone()
}

/// SplitMix64 finalizer: spreads small seeds over all bits.
fn splitmix(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

impl Identity {
    pub fn from_seed(seed: u64, blocked_hosts: Vec<String>) -> Identity {
        let pick = |n: u64, salt: u64| {
            splitmix(seed.wrapping_add(salt.wrapping_mul(0x9E37_79B9_7F4A_7C15))) % n
        };
        let (chromium, grease, chrome) = (
            ("Chromium", "140"),
            ("Not=A?Brand", "24"),
            ("Google Chrome", "140"),
        );
        // Chrome shuffles the brand order per major version; so do we.
        let brands = match pick(3, 1) {
            0 => vec![chromium, grease, chrome],
            1 => vec![grease, chromium, chrome],
            _ => vec![chrome, chromium, grease],
        };
        let sec_ch_ua = brands
            .iter()
            .map(|(b, v)| format!("\"{b}\";v=\"{v}\""))
            .collect::<Vec<_>>()
            .join(", ");
        let user_agent = format!(
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{CHROME_MAJOR}.0.0.0 Safari/537.36"
        );
        let screens = [(1920, 1080), (1536, 864), (2560, 1440), (1366, 768)];
        let cores = [4, 8, 12, 16];
        Identity {
            seed,
            user_agent,
            headers: vec![
                ("accept-language", "en-US,en;q=0.9".to_owned()),
                ("sec-ch-ua", sec_ch_ua),
                ("sec-ch-ua-mobile", "?0".to_owned()),
                ("sec-ch-ua-platform", "\"Windows\"".to_owned()),
            ],
            hardware_concurrency: cores[pick(4, 2) as usize],
            screen: screens[pick(4, 3) as usize],
            blocked_hosts,
            brands,
        }
    }

    /// What the page-side shim applies (`__eleven_apply_identity`).
    pub fn page_json(&self) -> String {
        let brands: Vec<_> = self
            .brands
            .iter()
            .map(|(b, v)| json!({ "brand": b, "version": v }))
            .collect();
        let full: Vec<_> = self
            .brands
            .iter()
            .map(|(b, v)| json!({ "brand": b, "version": format!("{v}.0.0.0") }))
            .collect();
        json!({
            "userAgent": self.user_agent,
            "platform": "Win32",
            "vendor": "Google Inc.",
            "languages": ["en-US", "en"],
            "hardwareConcurrency": self.hardware_concurrency,
            "deviceMemory": 8,
            "brands": brands,
            "fullVersionList": full,
            "uaPlatform": "Windows",
            "platformVersion": "10.0.0",
            "architecture": "x86",
            "bitness": "64",
            "screen": { "width": self.screen.0, "height": self.screen.1 },
        })
        .to_string()
    }

    /// Whether requests to `host` are refused.
    pub fn blocks(&self, host: &str) -> bool {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        self.blocked_hosts
            .iter()
            .any(|s| host == *s || host.ends_with(&format!(".{s}")))
    }
}

/// Parse a tracker list: one host suffix per line, `#` comments.
pub fn parse_host_list(text: &str) -> Vec<String> {
    text.lines()
        .map(|l| {
            l.split('#')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase()
        })
        .filter(|l| !l.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_is_deterministic_and_self_consistent() {
        let a = Identity::from_seed(7, vec![]);
        let b = Identity::from_seed(7, vec![]);
        assert_eq!(a.page_json(), b.page_json());
        assert!(a.user_agent.contains("Chrome/140.0.0.0"));
        let ch = &a.headers.iter().find(|(k, _)| *k == "sec-ch-ua").unwrap().1;
        assert!(ch.contains("\"Chromium\";v=\"140\""));
        assert!(ch.contains("\"Google Chrome\";v=\"140\""));
        let seeds: std::collections::HashSet<_> = (0..40)
            .map(|s| Identity::from_seed(s, vec![]).page_json())
            .collect();
        assert!(seeds.len() > 1, "seeds must vary the identity");
    }

    #[test]
    fn host_lists_match_suffixes_on_label_boundaries() {
        let id = Identity::from_seed(1, parse_host_list("# c\nTracker.test\n\nads.example # x\n"));
        assert!(id.blocks("tracker.test"));
        assert!(id.blocks("a.b.tracker.test."));
        assert!(!id.blocks("nottracker.test"));
        assert!(id.blocks("ads.example"));
    }
}

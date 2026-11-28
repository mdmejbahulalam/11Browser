//! `--obey-robots`: a small robots.txt (RFC 9309) check for the top-level URL
//! of `fetch` and `scrape`. Product token `11browser`, falling back to `*`.

use anyhow::{bail, Result};
use eleven_net::Client;

const TOKEN: &str = "11browser";

#[derive(Default)]
struct Group {
    agents: Vec<String>,
    /// (allow, path pattern)
    rules: Vec<(bool, String)>,
}

fn parse(text: &str) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    let mut open = false; // the last directive was a user-agent line
    for raw in text.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let (k, v) = (k.trim().to_ascii_lowercase(), v.trim());
        match k.as_str() {
            "user-agent" => {
                if !open {
                    groups.push(Group::default());
                }
                if let Some(g) = groups.last_mut() {
                    g.agents.push(v.to_ascii_lowercase());
                }
                open = true;
            }
            "allow" | "disallow" => {
                open = false;
                if let Some(g) = groups.last_mut() {
                    if !v.is_empty() {
                        g.rules.push((k == "allow", v.to_owned()));
                    }
                }
            }
            _ => {}
        }
    }
    groups
}

/// Length of the match when `pattern` (with `*` and a trailing `$`) matches
/// the start of `path`.
fn matches(pattern: &str, path: &str) -> Option<usize> {
    let (pat, anchored) = pattern
        .strip_suffix('$')
        .map_or((pattern, false), |p| (p, true));
    let parts: Vec<&str> = pat.split('*').collect();
    let mut pos = 0;
    for (i, part) in parts.iter().enumerate() {
        if i == 0 {
            if !path.starts_with(part) {
                return None;
            }
            pos = part.len();
        } else if i == parts.len() - 1 && anchored {
            return path[pos..].ends_with(part).then_some(pattern.len());
        } else {
            pos += path[pos..].find(part)? + part.len();
        }
    }
    (!anchored || pos == path.len()).then_some(pattern.len())
}

/// Whether `path` (with query) may be fetched under these robots rules.
pub fn allowed(robots: &str, path: &str) -> bool {
    let groups = parse(robots);
    let pick = |name: &str| {
        groups
            .iter()
            .filter(|g| g.agents.iter().any(|a| a == name))
            .flat_map(|g| g.rules.iter())
            .collect::<Vec<_>>()
    };
    let mut rules = pick(TOKEN);
    if rules.is_empty() {
        rules = pick("*");
    }
    let mut best: Option<(usize, bool)> = None;
    for (allow, pat) in rules {
        if let Some(len) = matches(pat, path) {
            if best.is_none_or(|(l, a)| len > l || (len == l && *allow && !a)) {
                best = Some((len, *allow));
            }
        }
    }
    best.is_none_or(|(_, a)| a)
}

/// Fail when robots.txt of the URL's origin forbids it. A missing file
/// (4xx) allows everything; a server error forbids everything.
pub async fn check(client: &Client, url: &str) -> Result<()> {
    let u = url::Url::parse(url)?;
    let robots = u.join("/robots.txt")?;
    let resp = match client.get(robots.as_str()).await {
        Ok(r) => r,
        Err(e) => bail!("robots.txt could not be fetched ({e}); refusing under --obey-robots"),
    };
    if resp.status >= 500 {
        bail!(
            "robots.txt answered HTTP {}; refusing under --obey-robots",
            resp.status
        );
    }
    if !(200..300).contains(&resp.status) {
        return Ok(());
    }
    let mut path = u.path().to_owned();
    if let Some(q) = u.query() {
        path.push('?');
        path.push_str(q);
    }
    if allowed(&resp.text(), &path) {
        Ok(())
    } else {
        bail!("blocked by robots.txt: {url}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn longest_match_wins_and_allow_beats_disallow_on_ties() {
        let t = "User-agent: *\nDisallow: /private\nAllow: /private/open\nDisallow: /*.pdf$\n";
        assert!(allowed(t, "/public"));
        assert!(!allowed(t, "/private/x"));
        assert!(allowed(t, "/private/open/x"));
        assert!(!allowed(t, "/a/b.pdf"));
        assert!(allowed(t, "/a/b.pdf?x=1"));
    }

    #[test]
    fn own_token_group_overrides_the_wildcard_group() {
        let t = "User-agent: *\nDisallow: /\n\nUser-agent: 11browser\nDisallow: /nope\n";
        assert!(allowed(t, "/fine"));
        assert!(!allowed(t, "/nope/1"));
        assert!(allowed("", "/x"));
        assert!(!allowed("User-agent: *\nDisallow: /\n", "/x"));
    }
}

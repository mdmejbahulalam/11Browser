# Configure stealth and proxies

Build with `--features stealth` (cmake and NASM are not needed yet) and pass `--stealth`.

## What `--stealth` does
One seed (`--stealth-seed N`, random per run by default) picks one internally consistent identity for the whole process, including `serve --workers` children and `scrape`:
- `User-Agent`, `Sec-CH-UA`, `Sec-CH-UA-Mobile`, `Sec-CH-UA-Platform` and `Accept-Language` headers on every request.
- The same values in the page: `navigator.userAgent`, `platform`, `vendor`, `languages`, `hardwareConcurrency`, `deviceMemory`, `userAgentData` (brands, `getHighEntropyValues`), `screen`.
- `navigator.webdriver` reads `false`.
- Script shims report `[native code]` from `Function.prototype.toString`.
- `--tracker-list FILE`: refuse requests to the host suffixes listed (one per line, `#` comments). No list is bundled.

`--user-agent` is ignored with `--stealth`, so the pieces cannot disagree.

## What it does not do
- TLS and HTTP/2 fingerprints are those of rustls and hyper, and header order is hyper's. A BoringSSL profile that reproduces Chrome's TLS/HTTP2 fingerprint is deliberately not built: it would be bot-detection evasion, which is out of scope.
- The shims are plain JavaScript objects: `navigator` has own properties, and a script that inspects prototypes or property descriptors can tell.
- No WebGL, canvas pixel readback, audio or font fingerprint surface exists, so there is nothing to make consistent there. WebGL is deliberately not faked: inventing GPU strings would be fingerprint spoofing, not a consistent identity.
- Timezone is pinned to UTC: `Date` local getters, setters, `toString`, `Date` construction from parts or zone-less strings, and `Intl.DateTimeFormat` all behave as UTC, so the host zone cannot leak. It is a JavaScript patch, not an OS-level change.
- It does not solve CAPTCHAs, mimic human input, or fix IP reputation. It contains no bot-detection evasion tooling and will not get one.

## Proxies
`--proxy URL` (HTTP, HTTPS or SOCKS5, give the proxy as an IP address) or `ELEVEN_PROXY`. Pages still go through the SSRF policy.

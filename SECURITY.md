# Security policy

## Reporting a vulnerability
Report privately through GitHub Security Advisories on this repository (or email the maintainers listed in the repository profile). Do not open a public issue. Expect an acknowledgement within 3 working days.

## Scope
In scope: SSRF bypasses (`eleven-ssrf`), the CDP server (loopback binding, `CDP_TOKEN`, WebSocket origin policy), JS sandbox escapes, crashes or hangs caused by a single page, HTML serialization or key-event escaping bugs.
Out of scope: bot-detection evasion (stealth is limited to a consistent identity), results of running with `--allow-private-network` against internal hosts.

## Supported versions
Only the latest release receives fixes while the project is pre-1.0.

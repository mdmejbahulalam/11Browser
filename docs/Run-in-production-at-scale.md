# Run in production at scale

- **Bulk fetching:** `scrape --concurrency N` runs one thread per URL with its own client and hard deadline; a hung page cannot block the others or the exit.
- **CDP pool:** `serve --workers N` starts a balancer on one port in front of N worker processes (least-open-connections pick, `503` + `Retry-After` when none is ready or above 2048 connections). Dead workers are replaced.
- **Recycling:** `--worker-max-connections`, `--worker-max-age`, `--worker-max-rss`, with `--worker-drain-timeout` for open connections.
- **Readiness:** `--ready-file` is written when serving and rewritten when the worker set changes (`{"pid","port","workers":[...]}`).
- **Security:** keep the bind on loopback or set `CDP_TOKEN` and `--allow-origin` deliberately; never use `--allow-private-network` against untrusted input.
- **Docker:** see Installation; publish on loopback and put a reverse proxy with TLS in front.
- **Limits:** each page has load and per-script budgets, a termination watchdog and a process-level deadline. Watch RSS with `--worker-max-rss`.

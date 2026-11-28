# Markdown extraction

```powershell
11browser fetch https://example.com --dump markdown
11browser fetch https://app.example.com --js --dump markdown   # after scripts ran
11browser scrape https://a.test https://b.test --format text --concurrency 8
```
The converter keeps headings, paragraphs, lists, links, emphasis and code, flattens tables to plain text, and drops scripts and styles. For single-page apps use `--js` (and `--wait-until networkidle` if content arrives late). `--dump links` gives absolute http(s) links, first occurrence only, one per line.

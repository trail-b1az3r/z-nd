# sitescan

Fetches the home pages of random websites, politely, and reports what they are: status, final URL after redirects, title, description, language, generator, server, size, link count and response time.

```sh
cd examples/sitescan
zap run                                  # 600 random sites from the top 100,000
zap run -- --count 50 --jobs 8           # fewer sites, gentler
zap run -- --sites my-sites.txt          # your own list, one domain per line
zap test                                 # the HTML and robots.txt parsers, offline
```

Options: `--count N` (600), `--top N` (sample from the top N domains, 100000), `--jobs N` (parallel requests, 24), `--timeout SECONDS` (per request, 15), `--sites FILE`, `--out DIR` (`sitescan-out`).

How it works:

* **Which sites.** A random sample of the [Tranco list](https://tranco-list.eu), a research ranking of popular domains (downloaded once into the output folder). Popular-domain lists include API and CDN hostnames with no website, so expect a share of connection failures.
* **Politeness.** Each site's `robots.txt` is read first; a site that disallows `/` for `sitescan` or for everyone is skipped. Then exactly one request per home page, with redirects followed (at most 5), a 15-second limit, a 5 MB cap and a `User-Agent` that says what it is. Sites without working HTTPS get one retry over HTTP.
* **Fetching.** `curl`'s parallel mode does the network work; Zsharpend picks the sites, applies the robots rules, pulls the facts out of the HTML (`src/html.zxx`) and writes the reports. It needs the `os` extender, `curl` and `unzip`.

Output, in the `--out` folder: `results.jsonl` (one JSON object per site), `results.csv` (the same, for a spreadsheet), the downloaded pages in `pages/`, and a summary on screen:

```text
Scanned 600 sites in 106 s.
  2xx: 360, 3xx: 2, 4xx: 101, 5xx: 7, no answer: 123, skipped (robots.txt): 7
  median response 685 ms, 18.6 MB downloaded
  servers: cloudflare 171, nginx 69, apache 46, vercel 14, cloudfront 11, openresty 11
  languages: en 200, de 18, es 11, ru 9, ja 7, zh 7, fr 6, id 4
```

Many 4xx answers are sites (often behind Cloudflare) refusing clients that aren't browsers; sitescan doesn't pretend to be one.

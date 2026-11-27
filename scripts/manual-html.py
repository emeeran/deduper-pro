#!/usr/bin/env python3
"""Turn data/manual.md into a standalone HTML page (same subset the app reads:
# chapter, ## section, - bullet, 1. numbered, **bold**, `code`).
Usage: scripts/manual-html.py data/manual.md OUT.html VERSION"""
import html, re, sys

def inline(s):
    out, bold, code, i = [], False, False, 0
    while i < len(s):
        if not code and s.startswith("**", i):
            out.append("</strong>" if bold else "<strong>"); bold = not bold; i += 2
        elif s[i] == "`":
            out.append("</code>" if code else "<code>"); code = not code; i += 1
        else:
            out.append(html.escape(s[i])); i += 1
    if code: out.append("</code>")
    if bold: out.append("</strong>")
    return "".join(out)

def slug(t):
    return re.sub(r"[^a-z0-9]+", "-", t.lower()).strip("-")

def main(src, dst, version):
    chapters, body, para, lst = [], [], [], None
    def flush():
        nonlocal lst
        if para:
            body.append("<p>%s</p>" % inline(" ".join(para))); para.clear()
    def close_list():
        nonlocal lst
        if lst: body.append("</%s>" % lst); lst = None
    def open_list(kind):
        nonlocal lst
        if lst != kind:
            close_list(); body.append("<%s>" % kind); lst = kind
    for raw in open(src, encoding="utf-8").read().splitlines():
        t = raw.rstrip()
        m = re.match(r"^(\d+)\. (.*)", t)
        if t.startswith("# "):
            flush(); close_list()
            title = t[2:].strip(); chapters.append(title)
            body.append('<h2 id="%s">%s</h2>' % (slug(title), html.escape(title)))
        elif t.startswith("## "):
            flush(); close_list(); body.append("<h3>%s</h3>" % inline(t[3:].strip()))
        elif t.startswith("- "):
            flush(); open_list("ul"); body.append("<li>%s</li>" % inline(t[2:].strip()))
        elif m:
            flush(); open_list("ol"); body.append("<li>%s</li>" % inline(m.group(2).strip()))
        elif not t.strip():
            flush(); close_list()
        else:
            close_list(); para.append(t.strip())
    flush(); close_list()
    toc = "\n".join('<li><a href="#%s">%s</a></li>' % (slug(c), html.escape(c)) for c in chapters)
    page = f"""<!doctype html>
<html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Deduper User Manual</title>
<style>
:root {{ color-scheme: light dark; --fg:#1e1e1e; --bg:#fafafa; --muted:#5e5c64; --accent:#1c71d8; --code:#ebebed; }}
@media (prefers-color-scheme: dark) {{ :root {{ --fg:#eeeeec; --bg:#242424; --muted:#c0bfbc; --accent:#78aeed; --code:#3a3a3a; }} }}
body {{ margin:0; font:16px/1.6 system-ui, "Cantarell", sans-serif; color:var(--fg); background:var(--bg); }}
main {{ max-width:760px; margin:0 auto; padding:24px 16px 64px; }}
h1 {{ margin-bottom:0; }} .ver {{ color:var(--muted); margin-top:4px; }}
h2 {{ margin-top:2.2em; border-bottom:1px solid color-mix(in srgb, var(--fg) 15%, transparent); padding-bottom:4px; }}
a {{ color:var(--accent); }} code {{ background:var(--code); padding:1px 5px; border-radius:4px; font-size:.92em; }}
nav ol {{ columns:2; }} @media (max-width:560px) {{ nav ol {{ columns:1; }} }}
</style></head><body><main>
<h1>Deduper User Manual</h1><p class="ver">Version {html.escape(version)}</p>
<nav><h2 style="margin-top:1em">Contents</h2><ol>
{toc}
</ol></nav>
{chr(10).join(body)}
</main></body></html>
"""
    open(dst, "w", encoding="utf-8").write(page)

if __name__ == "__main__":
    main(*sys.argv[1:4])

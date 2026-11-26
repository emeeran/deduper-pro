#!/usr/bin/env python3
"""Write packaging/flatpak/cargo-sources.json from Cargo.lock: every crates.io dependency as a
checksummed archive, vendored for an offline flatpak-builder build. Usage: flatpak-cargo-sources.py"""
import json, os, tomllib

repo = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
lock = tomllib.load(open(os.path.join(repo, "Cargo.lock"), "rb"))
sources = []
for pkg in lock["package"]:
    if pkg.get("source", "").startswith("registry+") and "checksum" in pkg:
        name, ver, sha = pkg["name"], pkg["version"], pkg["checksum"]
        dest = f"cargo/vendor/{name}-{ver}"
        sources.append({"type": "archive", "archive-type": "tar-gzip", "url": f"https://static.crates.io/crates/{name}/{name}-{ver}.crate",
                        "sha256": sha, "dest": dest})
        sources.append({"type": "inline", "contents": json.dumps({"package": sha, "files": {}}), "dest": dest, "dest-filename": ".cargo-checksum.json"})
sources.append({"type": "inline", "dest": "cargo", "dest-filename": "config",
                "contents": '[source.vendored-sources]\ndirectory = "cargo/vendor"\n\n[source.crates-io]\nreplace-with = "vendored-sources"\n'})
out = os.path.join(repo, "packaging/flatpak/cargo-sources.json")
json.dump(sources, open(out, "w"), indent=1)
print(f"{out}: {len(sources) // 2} crates")

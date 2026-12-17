#!/usr/bin/env python3
"""Download Dave's Redistricting's 2020 precinct data for every state into data/<st>/.

For each state this fetches the newest election table, demographic table, precinct
shapes and adjacency file from https://github.com/dra2020/vtd_data. California,
Hawaii, Oregon and West Virginia come as block groups, since DRA has no precincts
for them. Archives are read in memory; only the expected files are written out.

usage: fetch_dra.py [--only ST,ST,...] [--force]
Data is licensed CC BY-SA 4.0 with a no-selling condition; see each LICENSE file.
"""
import io, json, re, sys, urllib.request, zipfile
from pathlib import Path

REPO = "dra2020/vtd_data"
RAW = f"https://raw.githubusercontent.com/{REPO}/master/2020_VTD"
DATA = Path(__file__).resolve().parent.parent / "data"


def get(url):
    req = urllib.request.Request(url, headers={"User-Agent": "redistrict-fetch"})
    with urllib.request.urlopen(req, timeout=300) as r:
        return r.read()


def versions():
    """{state: {kind: [version numbers, newest first]}} from one listing call."""
    tree = json.loads(get(f"https://api.github.com/repos/{REPO}/git/trees/master?recursive=1"))
    out = {}
    for e in tree["tree"]:
        m = re.match(r"2020_VTD/([A-Z]{2})/(Election_Data|Demographic_Data|Geojson)_\1\.v(\d+)\.zip$", e["path"])
        if m:
            out.setdefault(m[1], {}).setdefault(m[2], []).append(int(m[3]))
    for kinds in out.values():
        for v in kinds.values():
            v.sort(reverse=True)
    return out


def archive(st, kind, v):
    return zipfile.ZipFile(io.BytesIO(get(f"{RAW}/{st}/{kind}_{st}.v{v:02d}.zip")))


def member(z, suffix):
    names = [n for n in z.namelist() if n.lower().endswith(suffix) and not n.endswith("/")]
    return names[0] if names else None


def fetch(st, kinds, force):
    d = DATA / st.lower()
    shapes = d / f"{st}_2020_vtd.geojson"
    if shapes.exists() and not force:
        return "already present"
    d.mkdir(parents=True, exist_ok=True)
    notes = []
    for kind, stem in (("Election_Data", "election_data"), ("Demographic_Data", "demographic_data")):
        v = kinds[kind][0]
        z = archive(st, kind, v)
        (d / f"{stem}_{st}.v{v:02d}.csv").write_bytes(z.read(member(z, ".csv")))
        notes.append(f"{stem} v{v:02d}")
    # The newest Geojson archive often holds only the adjacency file; walk back for shapes.
    got_shapes = got_adj = False
    for v in kinds["Geojson"]:
        z = archive(st, "Geojson", v)
        if not got_adj and member(z, "_graph.json"):
            (d / f"{st}_2020_dra_adjacency.json").write_bytes(z.read(member(z, "_graph.json")))
            for extra in ("LICENSE", "README"):
                if extra in z.namelist():
                    (d / extra).write_bytes(z.read(extra))
            got_adj = True
            notes.append(f"adjacency v{v:02d}")
        if not got_shapes and member(z, ".geojson"):
            shapes.write_bytes(z.read(member(z, ".geojson")))
            got_shapes = True
            notes.append(f"shapes v{v:02d}")
        if got_shapes and got_adj:
            break
    if not got_shapes:
        notes.append("NO SHAPES FOUND")
    return ", ".join(notes)


def main():
    args = sys.argv[1:]
    force = "--force" in args
    only = None
    if "--only" in args:
        only = set(args[args.index("--only") + 1].upper().split(","))
    all_versions = versions()
    for st in sorted(all_versions):
        if only and st not in only:
            continue
        try:
            print(f"{st}: {fetch(st, all_versions[st], force)}", flush=True)
        except Exception as e:  # keep going; report at the end
            print(f"{st}: FAILED {e!r}", flush=True)


if __name__ == "__main__":
    main()

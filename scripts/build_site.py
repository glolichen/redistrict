#!/usr/bin/env python3
"""Fill web/data/ with what the page loads for each state.

For every state in data/states.json (written by build_states.py):
  web/data/<st>.rdg        the packed graph the search runs on (copied)
  web/data/<st>.topo.json  precinct outlines for the map, as TopoJSON
plus web/data/states.json, the list the state picker reads.

Outlines are thinned with mapshaper, fetched through npx on first use.

    python3 scripts/build_site.py              # states not yet built
    python3 scripts/build_site.py --only NJ --force
"""
import argparse, json, os, shutil, subprocess, sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
MAPSHAPER = ["npx", "-y", "mapshaper@0.8.23"]
# Share of outline points kept. Corners where three precincts meet are always kept.
KEEP = "30%"
NAMES = dict(
    AL="Alabama", AK="Alaska", AZ="Arizona", AR="Arkansas", CA="California", CO="Colorado", CT="Connecticut",
    DE="Delaware", DC="District of Columbia", FL="Florida", GA="Georgia", HI="Hawaii", ID="Idaho", IL="Illinois",
    IN="Indiana", IA="Iowa", KS="Kansas", KY="Kentucky", LA="Louisiana", ME="Maine", MD="Maryland",
    MA="Massachusetts", MI="Michigan", MN="Minnesota", MS="Mississippi", MO="Missouri", MT="Montana",
    NE="Nebraska", NV="Nevada", NH="New Hampshire", NJ="New Jersey", NM="New Mexico", NY="New York",
    NC="North Carolina", ND="North Dakota", OH="Ohio", OK="Oklahoma", OR="Oregon", PA="Pennsylvania",
    PR="Puerto Rico", RI="Rhode Island", SC="South Carolina", SD="South Dakota", TN="Tennessee", TX="Texas",
    UT="Utah", VT="Vermont", VA="Virginia", WA="Washington", WV="West Virginia", WI="Wisconsin", WY="Wyoming",
)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--only", help="comma-separated state codes")
    ap.add_argument("--force", action="store_true", help="rebuild outlines that already exist")
    args = ap.parse_args()
    states = [s for s in json.load(open(os.path.join(ROOT, "data", "states.json"))) if "error" not in s]
    only = {s.upper() for s in args.only.split(",")} if args.only else None
    out = os.path.join(ROOT, "web", "data")
    os.makedirs(out, exist_ok=True)
    failed = []
    for s in states:
        ST, st = s["state"], s["state"].lower()
        if only and ST not in only:
            continue
        shutil.copyfile(os.path.join(ROOT, "data", st, f"{st}.rdg"), os.path.join(out, f"{st}.rdg"))
        shapes = os.path.join(out, f"{st}.topo.json")
        if os.path.exists(shapes) and not args.force:
            continue
        r = subprocess.run(
            MAPSHAPER + [os.path.join(ROOT, "data", st, f"{ST}_2020_vtd.geojson"), "-filter-fields", "id",
                         "-simplify", KEEP, "keep-shapes", "-o", shapes, "format=topojson", "quantization=100000"],
            capture_output=True, text=True)
        if r.returncode != 0 or not os.path.exists(shapes):
            failed.append(ST)
            print(f"{ST}: FAILED {r.stderr.strip()[-300:]}", flush=True)
            continue
        drawn = len(next(iter(json.load(open(shapes))["objects"].values()))["geometries"])
        note = "" if drawn == s["units"] else f"  MISMATCH: graph has {s['units']} units"
        print(f"{ST}: {drawn} outlines, {os.path.getsize(shapes) / 1e6:.1f} MB{note}", flush=True)
    index = [
        {"code": s["state"], "name": NAMES[s["state"]], "level": s["level"], "units": s["units"],
         "population": s["population"], "seats": s["house_seats"], "contests": s["contests"]}
        for s in states
        if os.path.exists(os.path.join(out, f"{s['state'].lower()}.topo.json"))
    ]
    index.sort(key=lambda s: s["name"])
    with open(os.path.join(out, "states.json"), "w") as f:
        json.dump(index, f, separators=(",", ":"))
    print(f"{len(index)} states listed in web/data/states.json")
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()

#!/usr/bin/env python3
"""Write web/data/<st>.towns.json: which municipality each precinct is in.

The hover box on the map names every incorporated community a precinct
belongs to: its city, borough or village, and its town or township where
those are working governments too ("Granville Village, Granville Township").
A precinct is matched by a point inside it, so one that straddles a municipal
line gets a single answer. Precincts in no municipality get none and are
described by their county alone.

Source: the Census Bureau's 2020 TIGER/Line files, fetched into
data/census/towns/ on first use (about 100 files, a few MB each):

  places               kept where incorporated with an active government;
                       unincorporated "census designated places" are not
  county subdivisions  kept where they are towns or townships with an active
                       government, which leaves out the purely statistical
                       ones most southern and western states have

The file holds {"names": [...], "of": [...]}: for each precinct id, taken in
sorted order, the index of its description in `names`, or -1.
Needs npx (for mapshaper), like build_site.py.

    python3 scripts/build_towns.py [--only NJ,NY] [--force]
"""
import argparse, csv, io, json, os, subprocess, sys, tempfile, time, urllib.request, zipfile

from build_places import RENAME
from build_roads import FIPS

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
CACHE = os.path.join(ROOT, "data", "census", "towns")
OUT = os.path.join(ROOT, "web", "data")
URL = "https://www2.census.gov/geo/tiger/TIGER2020/{folder}/tl_2020_{fips}_{kind}.zip"
MAPSHAPER = ["npx", "-y", "mapshaper@0.8.23"]
# Kinds of municipality worth saying, since a same-named city or borough may sit next door.
KINDS_SHOWN = {"town", "township", "charter township", "borough", "village", "plantation"}
# Active governments, by the Census's own codes: class C is an incorporated
# place, class T a town or township; status A, B or C is a working government.
ACTIVE = '"ABC".includes(FUNCSTAT)'
PLACES = f'CLASSFP[0] == "C" && {ACTIVE}'
TOWNS = f'CLASSFP[0] == "T" && {ACTIVE}'


def fetch(code, kind):
    name = f"tl_2020_{FIPS[code]}_{kind}.zip"
    path = os.path.join(CACHE, name)
    if not os.path.exists(path):
        os.makedirs(CACHE, exist_ok=True)
        time.sleep(1)  # the server turns away clients that ask too fast
        with urllib.request.urlopen(URL.format(folder=kind.upper(), fips=FIPS[code], kind=kind), timeout=600) as r:
            data = r.read()
        if not zipfile.is_zipfile(io.BytesIO(data)):
            raise RuntimeError(f"the server would not hand over {name}")
        with open(path + ".part", "wb") as f:
            f.write(data)
        os.replace(path + ".part", path)
    return path


def unpack(path, work, into):
    """Extract a shapefile's own parts, by their expected names; return the .shp."""
    with zipfile.ZipFile(path) as z:
        wanted = [n for n in z.namelist() if os.path.basename(n) == n and n.endswith((".shp", ".dbf", ".prj", ".shx"))]
        z.extractall(os.path.join(work, into), wanted)
    return next(os.path.join(work, into, n) for n in wanted if n.endswith(".shp"))


def label(name, full):
    """
    'Cherry Hill', 'Cherry Hill township' -> 'Cherry Hill Township'. Cities
    keep the bare name, and so do merged city-counties, which the Census
    spells out ('Athens-Clarke County unified government (balance)' -> 'Athens').
    """
    kind = full[len(name):].strip() if full.startswith(name) else ""
    words = name.replace(" (balance)", "").split()
    while len(words) > 1 and words[-1].islower():
        words.pop()
    name = " ".join(words)
    name = RENAME.get(name, name)
    return (f"{name} {kind.title()}" if kind in KINDS_SHOWN else name), kind


def build(code):
    precincts = os.path.join(ROOT, "data", code.lower(), f"{code}_2020_vtd.geojson")
    with tempfile.TemporaryDirectory() as work:
        table = os.path.join(work, "units.csv")
        r = subprocess.run(
            MAPSHAPER + ["-i", unpack(fetch(code, "place"), work, "place"), "name=places", "-filter", PLACES,
                         "-i", unpack(fetch(code, "cousub"), work, "cousub"), "name=towns", "-filter", TOWNS,
                         "-rename-fields", "TNAME=NAME,TFULL=NAMELSAD,TCLASS=CLASSFP", "target=towns",
                         "-i", precincts, "name=units", "-filter-fields", "id", "-points", "inner",
                         "-join", "places", "fields=NAME,NAMELSAD", "-join", "towns", "fields=TNAME,TFULL,TCLASS",
                         "-o", "format=csv", table],
            capture_output=True, text=True, cwd=work)
        if r.returncode != 0:
            raise RuntimeError(r.stderr.strip()[-300:])
        with open(table, encoding="utf-8", newline="") as f:
            rows = list(csv.DictReader(f))
    names, index, of = [], {}, {}
    for r in rows:
        parts = []
        if r.get("NAME"):
            parts.append(label(r["NAME"], r["NAMELSAD"])[0])
        # Class T5 is a town that is one and the same as the place already named.
        if r.get("TNAME") and not (parts and r["TCLASS"] == "T5"):
            parts.append(label(r["TNAME"], r["TFULL"])[0])
        text = ", ".join(dict.fromkeys(parts))
        if not text:
            of[r["id"]] = -1
            continue
        if text not in index:
            index[text] = len(names)
            names.append(text)
        of[r["id"]] = index[text]
    with open(os.path.join(OUT, f"{code.lower()}.towns.json"), "w", encoding="utf-8") as f:
        json.dump({"names": names, "of": [of[i] for i in sorted(of)]}, f, ensure_ascii=False, separators=(",", ":"))
    return len(rows), sum(1 for v in of.values() if v >= 0), len(names)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--only", help="comma-separated state codes; default is every state the site has")
    ap.add_argument("--force", action="store_true", help="rebuild files that already exist")
    args = ap.parse_args()
    with open(os.path.join(OUT, "states.json")) as f:
        codes = [s["code"] for s in json.load(f)]
    if args.only:
        codes = [c for c in codes if c in args.only.upper().split(",")]
    failed = []
    for code in codes:
        if os.path.exists(os.path.join(OUT, f"{code.lower()}.towns.json")) and not args.force:
            continue
        try:
            units, inside, names = build(code)
            print(f"{code}: {inside} of {units} precincts in a municipality ({names} different descriptions)", flush=True)
        except Exception as e:  # keep going: the hover box falls back to the county
            failed.append(code)
            print(f"{code}: FAILED ({e})", file=sys.stderr, flush=True)
    if failed:
        print(f"failed: {', '.join(failed)}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())

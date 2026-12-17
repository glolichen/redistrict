#!/usr/bin/env python3
"""Write web/data/<st>.roads.json: the highways the map can draw.

Source: the Census Bureau's TIGER/Line "primary and secondary roads" file for
each state, fetched into data/census/roads/ on first use. Two classes are kept:

  0  primary roads: interstates and other limited-access highways
  1  U.S. and state routes

County routes and roads known only by a local name are left out. Lines are
simplified to about 100 m and written as TopoJSON, one feature per class.
Needs npx (for mapshaper), like build_site.py.

    python3 scripts/build_roads.py [--only NJ,NY]
"""
import argparse, json, os, subprocess, sys, tempfile, urllib.request, zipfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
CACHE = os.path.join(ROOT, "data", "census", "roads")
OUT = os.path.join(ROOT, "web", "data")
YEAR = 2023
URL = "https://www2.census.gov/geo/tiger/TIGER{y}/PRISECROADS/tl_{y}_{fips}_prisecroads.zip"
MAPSHAPER = "mapshaper@0.8.23"
FIPS = {
    "AL": "01", "AK": "02", "AZ": "04", "AR": "05", "CA": "06", "CO": "08", "CT": "09", "DE": "10", "DC": "11",
    "FL": "12", "GA": "13", "HI": "15", "ID": "16", "IL": "17", "IN": "18", "IA": "19", "KS": "20", "KY": "21",
    "LA": "22", "ME": "23", "MD": "24", "MA": "25", "MI": "26", "MN": "27", "MS": "28", "MO": "29", "MT": "30",
    "NE": "31", "NV": "32", "NH": "33", "NJ": "34", "NM": "35", "NY": "36", "NC": "37", "ND": "38", "OH": "39",
    "OK": "40", "OR": "41", "PA": "42", "RI": "44", "SC": "45", "SD": "46", "TN": "47", "TX": "48", "UT": "49",
    "VT": "50", "VA": "51", "WA": "53", "WV": "54", "WI": "55", "WY": "56", "PR": "72",
}
KEEP = 'MTFCC=="S1100" || RTTYP=="I" || RTTYP=="U" || RTTYP=="S"'


def fetch(code):
    name = f"tl_{YEAR}_{FIPS[code]}_prisecroads.zip"
    path = os.path.join(CACHE, name)
    if not os.path.exists(path):
        os.makedirs(CACHE, exist_ok=True)
        print(f"fetching {name}", flush=True)
        with urllib.request.urlopen(URL.format(y=YEAR, fips=FIPS[code]), timeout=300) as r:
            data = r.read()
        with open(path + ".part", "wb") as f:
            f.write(data)
        os.replace(path + ".part", path)
    return path


def build(code):
    out = os.path.join(OUT, f"{code.lower()}.roads.json")
    with tempfile.TemporaryDirectory() as work:
        with zipfile.ZipFile(fetch(code)) as z:
            # Only the shapefile's own parts, by their expected names.
            wanted = [n for n in z.namelist() if os.path.basename(n) == n and n.endswith((".shp", ".dbf", ".prj", ".shx"))]
            z.extractall(work, wanted)
        shp = next(os.path.join(work, n) for n in wanted if n.endswith(".shp"))
        subprocess.run(
            ["npx", "-y", MAPSHAPER, shp, "-filter", KEEP, "-each", 'c = MTFCC == "S1100" ? 0 : 1',
             "-dissolve", "c", "-simplify", "interval=100", "-o", "format=topojson", "quantization=100000", out],
            check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, cwd=work,
        )
    return os.path.getsize(out)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--only", help="comma-separated state codes; default is every state the site has")
    args = ap.parse_args()
    with open(os.path.join(OUT, "states.json")) as f:
        codes = [s["code"] for s in json.load(f)]
    if args.only:
        codes = [c for c in codes if c in args.only.upper().split(",")]
    total, failed = 0, []
    for code in codes:
        try:
            size = build(code)
            total += size
            print(f"{code}: {size / 1024:.0f} KB", flush=True)
        except Exception as e:  # keep going: the map works without roads
            failed.append(code)
            print(f"{code}: FAILED ({e})", file=sys.stderr, flush=True)
    print(f"{len(codes) - len(failed)} states, {total / 1e6:.1f} MB" + (f"; failed: {', '.join(failed)}" if failed else ""))
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())

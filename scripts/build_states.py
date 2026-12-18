#!/usr/bin/env python3
"""Build, check and pack a graph for every state under data/.

For each data/<st>/ folder written by fetch_dra.py:
  1. `redistrict prep` turns the shapes and tables into data/<st>/<st>.json.
     It is told where the land is (the Census Bureau's cartographic boundary
     file of states, which stops at the shore of the sea and the Great Lakes)
     and where the highways run, so that precincts which only meet in open
     water are not neighbors unless a road crosses there. Both are fetched
     into data/census/ on first use; converting them needs npx (mapshaper).
  2. the borders we derived are compared with DRA's own adjacency file, and
     the population with the demographic table
  3. `redistrict pack` writes data/<st>/<st>.rdg holding every two-party
     contest in the election table
A summary of all states goes to data/states.json and is printed as a table.

    python3 scripts/build_states.py            # every state not yet built
    python3 scripts/build_states.py --only NJ,AK --force
"""
import argparse, csv, glob, json, os, re, subprocess, sys, tempfile, urllib.request, zipfile

import build_roads

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
LAND_URL = "https://www2.census.gov/geo/tiger/GENZ2020/shp/cb_2020_us_state_500k.zip"
LAND = os.path.join(ROOT, "data", "census", "land")
ROAD_LINES = os.path.join(ROOT, "data", "census", "roads", "lines")
BIN = os.path.join(ROOT, "target", "release", "redistrict")
POP = "T_20_CENS_Total"
# U.S. House seats from the 2020 apportionment (DC and PR have none).
SEATS = dict(AL=7, AK=1, AZ=9, AR=4, CA=52, CO=8, CT=5, DE=1, FL=28, GA=14, HI=2, ID=2, IL=17, IN=9, IA=4,
             KS=4, KY=6, LA=6, ME=2, MD=8, MA=9, MI=13, MN=8, MS=4, MO=8, MT=2, NE=3, NV=4, NH=2, NJ=12,
             NM=3, NY=26, NC=14, ND=1, OH=15, OK=5, OR=6, PA=17, RI=2, SC=7, SD=1, TN=9, TX=38, UT=4,
             VT=1, VA=11, WA=10, WV=2, WI=8, WY=1, DC=0, PR=0)
assert sum(SEATS.values()) == 435


def contests(election_csv):
    """Two-party contests in a DRA election table, as (name, dem column, rep column)."""
    with open(election_csv, newline="") as f:
        header = next(csv.reader(f))
    out = []
    for col in header:
        m = re.fullmatch(r"E_([0-9-]+)_(.+)_Dem", col)
        if m and f"E_{m[1]}_{m[2]}_Rep" in header:
            out.append((f"{m[2]}{m[1]}", col, f"E_{m[1]}_{m[2]}_Rep"))
    return out


def shapefile_to_geojson(archive, out, *commands):
    """Convert the one shapefile in a zip archive to GeoJSON with mapshaper."""
    with tempfile.TemporaryDirectory() as work:
        with zipfile.ZipFile(archive) as z:
            # Only the shapefile's own parts, by their expected names.
            wanted = [n for n in z.namelist() if os.path.basename(n) == n and n.endswith((".shp", ".dbf", ".prj", ".shx"))]
            z.extractall(work, wanted)
        shp = next(os.path.join(work, n) for n in wanted if n.endswith(".shp"))
        os.makedirs(os.path.dirname(out), exist_ok=True)
        subprocess.run(["npx", "-y", build_roads.MAPSHAPER, shp, *commands, "-o", "format=geojson", "precision=0.000001", out + ".part"],
                       check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, cwd=work)
        os.replace(out + ".part", out)


def land():
    """The land of every state as GeoJSON, fetched and converted on first use."""
    out = os.path.join(LAND, "land.geojson")
    if not os.path.exists(out):
        archive = os.path.join(LAND, os.path.basename(LAND_URL))
        if not os.path.exists(archive):
            os.makedirs(LAND, exist_ok=True)
            print(f"fetching {os.path.basename(LAND_URL)}", flush=True)
            with urllib.request.urlopen(LAND_URL, timeout=300) as r:
                data = r.read()
            with open(archive + ".part", "wb") as f:
                f.write(data)
            # The server sometimes answers with a short refusal page instead of the file.
            if not zipfile.is_zipfile(archive + ".part"):
                os.remove(archive + ".part")
                sys.exit(f"{LAND_URL} did not return a zip file")
            os.replace(archive + ".part", archive)
        shapefile_to_geojson(archive, out, "-filter-fields", "STUSPS")
    return out


def roads(ST):
    """A state's highways as GeoJSON lines, or None if it has no roads file."""
    if ST not in build_roads.FIPS:
        return None
    out = os.path.join(ROAD_LINES, f"{ST.lower()}.geojson")
    if not os.path.exists(out):
        shapefile_to_geojson(build_roads.fetch(ST), out, "-filter-fields", "MTFCC")
    return out


def build(st, force):
    d = os.path.join(ROOT, "data", st)
    ST = st.upper()
    shapes_path = os.path.join(d, f"{ST}_2020_vtd.geojson")
    if not os.path.exists(shapes_path):
        return {"state": ST, "error": "no shapes file"}
    election = sorted(glob.glob(os.path.join(d, f"election_data_{ST}.*.csv")))[-1]
    demographic = sorted(glob.glob(os.path.join(d, f"demographic_data_{ST}.*.csv")))[-1]
    graph_path = os.path.join(d, f"{st}.json")
    packed_path = os.path.join(d, f"{st}.rdg")

    # The Census Bureau's own names for stretches of water: district ZZZZZZ of a county where the units
    # are precincts, and tracts numbered from 9900 where they are block groups (12 digits, tract from the 6th).
    with open(election, newline="") as f:
        some_ids = [row[0] for _, row in zip(range(200), csv.reader(f))][1:]
    block_groups = all(len(i) == 12 and i.isdigit() for i in some_ids)
    cmd = [BIN, "prep", "--shapes", shapes_path, "--data", election, "--data", demographic,
           "--county-from-id", "5", "--land", land(), "--pop-col", POP, "--out", graph_path,
           "--water-id", "?????99?????" if block_groups else "*ZZZZZZ"]
    try:
        lines = roads(ST)
    except Exception as e:  # borders are then judged without bridges
        return {"state": ST, "error": f"roads: {e}"}
    if lines:
        cmd += ["--roads", lines]
    prep = subprocess.run(cmd, capture_output=True, text=True)
    if prep.returncode != 0:
        return {"state": ST, "error": "prep: " + prep.stderr.strip()[:300]}
    islands = re.search(r"(\d+) island\(s\) attached", prep.stdout)
    parts = re.search(r"(\d+) precinct\(s\) in several parts; (\d+) part\(s\) with no border of their own .*?\((\d+) of them slivers"
                      r".*?, (\d+) rejoined", prep.stdout)
    wet = re.search(r"water: (\d+) border\(s\) through open water dropped \((\d+) pair\(s\) .*?\), (\d+) kept as narrow water, "
                    r"(\d+) kept for a road, (\d+) precinct\(s\) all water", prep.stdout)
    notes = [l[6:] for l in prep.stderr.splitlines() if l.startswith("note: ")]

    ours = json.load(open(graph_path))
    ids = [n["id"] for n in ours["nodes"]]
    mine, water = set(), set()
    for i, lst in enumerate(ours["adjacency"]):
        for e in lst:
            pair = tuple(sorted((ids[i], e["id"])))
            (water if e.get("water_link") else mine).add(pair)
    # Precincts that touch only in open water or through a sliver: borders to DRA, not to us.
    apart = {tuple(sorted((u, v))) for u, v, _ in ours.get("left_out_borders", [])}
    dra = json.load(open(os.path.join(d, f"{ST}_2020_dra_adjacency.json")))
    theirs = {tuple(sorted((a, b))) for a in dra if a != "OUT_OF_STATE" for b in dra[a] if b != "OUT_OF_STATE"}
    population = sum(n[POP] for n in ours["nodes"])
    with open(demographic, newline="") as f:
        table_population = sum(int(float(r[POP] or 0)) for r in csv.DictReader(f))
    level = "block group" if all(len(i) == 12 and i.isdigit() for i in ids) else "precinct"

    found = contests(election)
    cmd = [BIN, "pack", "--graph", graph_path, "--pop-col", POP, "--county-col", "county", "--out", packed_path]
    for name, a, b in found:
        cmd += ["--election", f"{name}:{a}:{b}"]
    pack = subprocess.run(cmd, capture_output=True, text=True)
    if pack.returncode != 0:
        return {"state": ST, "error": "pack: " + pack.stderr.strip()[:300]}
    return {
        "state": ST,
        "level": level,
        "units": len(ids),
        "borders": len(mine),
        "water_links": len(water),
        "islands": int(islands[1]) if islands else 0,
        "dra_borders": len(theirs),
        "borders_only_ours": len(mine - theirs),
        "borders_only_dra": len(theirs - mine - water - apart),
        "water_links_in_dra": len(water & theirs),
        "borders_left_out": len(apart),
        "water_borders_narrow": int(wet[3]),
        "water_borders_bridged": int(wet[4]),
        "water_units": int(wet[5]),
        "population": population,
        "population_matches_table": population == table_population,
        "counties": len({n["county"] for n in ours["nodes"]}),
        "multi_piece_units": int(parts[1]),
        "parts_absorbed": int(parts[2]),
        "slivers": int(parts[3]),
        "parts_rejoined": int(parts[4]),
        "contests": [c[0] for c in found],
        "graph_mb": round(os.path.getsize(packed_path) / 1e6, 2),
        "notes": notes,
    }


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--only", help="comma-separated state codes")
    ap.add_argument("--force", action="store_true", help="rebuild states already in data/states.json")
    args = ap.parse_args()
    index_path = os.path.join(ROOT, "data", "states.json")
    index = {}
    if os.path.exists(index_path):
        index = {r["state"]: r for r in json.load(open(index_path))}
    states = sorted(s for s in os.listdir(os.path.join(ROOT, "data"))
                    if s != "census" and os.path.isdir(os.path.join(ROOT, "data", s)))
    if args.only:
        states = [s.lower() for s in args.only.split(",")]
    for st in states:
        ST = st.upper()
        if ST in index and "error" not in index[ST] and not args.force:
            continue
        r = build(st, args.force)
        index[ST] = r
        if "error" in r:
            print(f"{ST}: FAILED {r['error']}", flush=True)
        else:
            print(f"{ST}: {r['units']} units, {r['borders']}+{r['water_links']} borders (DRA {r['dra_borders']}; "
                  f"only ours {r['borders_only_ours']}, only DRA {r['borders_only_dra']}), pop {r['population']} "
                  f"{'ok' if r['population_matches_table'] else 'MISMATCH'}; water and slivers: {r['borders_left_out']} borders left out, "
                  f"{r['water_borders_narrow']} narrow, {r['water_borders_bridged']} bridged, {r['water_units']} water units; "
                  f"{r['multi_piece_units']} in parts ({r['parts_absorbed']} absorbed, {r['slivers']} of them slivers, {r['parts_rejoined']} rejoined), "
                  f"{r['islands']} islands; {len(r['contests'])} contests, {r['graph_mb']} MB", flush=True)
        save(index, index_path)
    save(index, index_path)


def save(index, path):
    for code, r in index.items():
        r["house_seats"] = SEATS.get(code)
    with open(path, "w") as f:
        json.dump([index[k] for k in sorted(index)], f, indent=1)


if __name__ == "__main__":
    main()

#!/usr/bin/env python3
"""Build, check and pack a graph for every state under data/.

For each data/<st>/ folder written by fetch_dra.py:
  1. `redistrict prep` turns the shapes and tables into data/<st>/<st>.json
  2. the borders we derived are compared with DRA's own adjacency file, and
     the population with the demographic table
  3. `redistrict pack` writes data/<st>/<st>.rdg holding every two-party
     contest in the election table
A summary of all states goes to data/states.json and is printed as a table.

    python3 scripts/build_states.py            # every state not yet built
    python3 scripts/build_states.py --only NJ,AK --force
"""
import argparse, collections, csv, glob, json, os, re, subprocess, sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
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


def pieces(shapes):
    """How many precincts are made of several parts that do not touch each other."""
    owners = collections.defaultdict(set)
    count = {}
    for f in shapes["features"]:
        pid = str(f["properties"]["id"])
        geom = f["geometry"]
        polys = [geom["coordinates"]] if geom["type"] == "Polygon" else geom["coordinates"]
        count[pid] = len(polys)
        if len(polys) < 2:
            continue
        for k, poly in enumerate(polys):
            for ring in poly:
                for a, b in zip(ring, ring[1:]):
                    a, b = tuple(a[:2]), tuple(b[:2])
                    if a != b:
                        owners[(pid, min(a, b), max(a, b))].add(k)
    parent = {}

    def find(x):
        parent.setdefault(x, x)
        while parent[x] != x:
            parent[x] = parent[parent[x]]
            x = parent[x]
        return x

    for (pid, _, _), ks in owners.items():
        ks = list(ks)
        for k in ks[1:]:
            parent[find((pid, k))] = find((pid, ks[0]))
    multi = 0
    for pid, n in count.items():
        if n > 1 and len({find((pid, k)) for k in range(n)}) > 1:
            multi += 1
    return multi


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

    prep = subprocess.run(
        [BIN, "prep", "--shapes", shapes_path, "--data", election, "--data", demographic,
         "--county-from-id", "5", "--out", graph_path],
        capture_output=True, text=True)
    if prep.returncode != 0:
        return {"state": ST, "error": "prep: " + prep.stderr.strip()[:300]}
    islands = re.search(r"(\d+) island\(s\) attached", prep.stdout)
    notes = [l[6:] for l in prep.stderr.splitlines() if l.startswith("note: ")]

    ours = json.load(open(graph_path))
    ids = [n["id"] for n in ours["nodes"]]
    mine, water = set(), set()
    for i, lst in enumerate(ours["adjacency"]):
        for e in lst:
            pair = tuple(sorted((ids[i], e["id"])))
            (water if e.get("water_link") else mine).add(pair)
    dra = json.load(open(os.path.join(d, f"{ST}_2020_dra_adjacency.json")))
    theirs = {tuple(sorted((a, b))) for a in dra if a != "OUT_OF_STATE" for b in dra[a] if b != "OUT_OF_STATE"}
    population = sum(n[POP] for n in ours["nodes"])
    with open(demographic, newline="") as f:
        table_population = sum(int(float(r[POP] or 0)) for r in csv.DictReader(f))
    shapes = json.load(open(shapes_path))
    level = "block group" if all(len(i) == 12 and i.isdigit() for i in ids) else "precinct"
    multi = pieces(shapes)
    del shapes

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
        "borders_only_dra": len(theirs - mine - water),
        "water_links_in_dra": len(water & theirs),
        "population": population,
        "population_matches_table": population == table_population,
        "counties": len({n["county"] for n in ours["nodes"]}),
        "multi_piece_units": multi,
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
    states = sorted(s for s in os.listdir(os.path.join(ROOT, "data")) if os.path.isdir(os.path.join(ROOT, "data", s)))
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
                  f"{'ok' if r['population_matches_table'] else 'MISMATCH'}, {r['multi_piece_units']} multi-piece, "
                  f"{len(r['contests'])} contests, {r['graph_mb']} MB", flush=True)
        save(index, index_path)
    save(index, index_path)


def save(index, path):
    for code, r in index.items():
        r["house_seats"] = SEATS.get(code)
    with open(path, "w") as f:
        json.dump([index[k] for k in sorted(index)], f, indent=1)


if __name__ == "__main__":
    main()

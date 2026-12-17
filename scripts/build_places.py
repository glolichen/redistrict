#!/usr/bin/env python3
"""Write web/data/<st>.places.json: the place names the map can label, and
web/data/counties.json: every county's name by its five-digit code, which is
how each precinct's id begins.

Each file lists [name, longitude, latitude, population], most populous first.
The map labels as many as fit, in that order, so population only has to rank
places sensibly. Sources, all from the U.S. Census Bureau and fetched into
data/census/ on first use:

  2020 Gazetteer    where each place and town is
  sub-est2023.csv   April 2020 population of cities, towns and townships
  2010 Gazetteer    2010 population, used for unincorporated places (the
                    2020 figures for those need a Census API key)

In the twelve states where towns and townships are the local governments
(New England, NJ, NY, PA, MI, MN, WI) those are listed as well as cities.

    python3 scripts/build_places.py
"""
import csv, io, json, math, os, re, urllib.request, zipfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
CACHE = os.path.join(ROOT, "data", "census")
GAZ = "https://www2.census.gov/geo/docs/maps-data/data/gazetteer/"
SOURCES = {
    "2020_Gaz_place_national.zip": GAZ + "2020_Gazetteer/2020_Gaz_place_national.zip",
    "2020_Gaz_cousubs_national.zip": GAZ + "2020_Gazetteer/2020_Gaz_cousubs_national.zip",
    "2010_Gaz_places_national.zip": GAZ + "Gaz_places_national.zip",
    "2020_Gaz_counties_national.zip": GAZ + "2020_Gazetteer/2020_Gaz_counties_national.zip",
    "sub-est2023.csv": "https://www2.census.gov/programs-surveys/popest/datasets/2020-2023/cities/totals/sub-est2023.csv",
}
TOWN_STATES = {"CT", "ME", "MA", "MI", "MN", "NH", "NJ", "NY", "PA", "RI", "VT", "WI"}
# Census names that nobody uses in that form.
RENAME = {
    "Nashville-Davidson": "Nashville", "Louisville/Jefferson County": "Louisville", "Lexington-Fayette": "Lexington",
    "Augusta-Richmond County": "Augusta", "Athens-Clarke County": "Athens", "Macon-Bibb County": "Macon",
    "Urban Honolulu": "Honolulu", "Boise City": "Boise", "Butte-Silver Bow": "Butte",
    "Anaconda-Deer Lodge County": "Anaconda",
}
MAX_PLACES = 3000
MIN_PEOPLE = 200
SAME_PLACE_KM = 30


def fetch(name):
    path = os.path.join(CACHE, name)
    if not os.path.exists(path):
        os.makedirs(CACHE, exist_ok=True)
        print(f"fetching {name}")
        with urllib.request.urlopen(SOURCES[name], timeout=300) as r, open(path, "wb") as f:
            f.write(r.read())
    return path


def table(zip_name):
    """Rows of a tab-separated Gazetteer file, as dicts with trimmed keys and values."""
    with zipfile.ZipFile(fetch(zip_name)) as z:
        raw = z.read(z.namelist()[0])
    try:
        text = raw.decode("utf-8")  # the 2020 files
    except UnicodeDecodeError:
        text = raw.decode("latin-1")  # the 2010 file
    for row in csv.DictReader(io.StringIO(text), delimiter="\t"):
        yield {k.strip(): v.strip() for k, v in row.items() if k}


def plain(name):
    """'Cherry Hill township' -> 'Cherry Hill'; 'Indianapolis city (balance)' -> 'Indianapolis'."""
    name = re.sub(r"\s*\(balance\)$", "", name)
    words = name.split()
    while len(words) > 1 and (words[-1].islower() or words[-1] == "CDP"):
        words.pop()
    name = " ".join(words)
    alias = re.fullmatch(r".+ \((.+)\)", name)  # 'San Buenaventura (Ventura)' -> 'Ventura'
    if alias:
        name = alias[1]
    return RENAME.get(name, name)


def km(a, b):
    lat = math.radians((a["lat"] + b["lat"]) / 2)
    return 111.2 * math.hypot((a["lon"] - b["lon"]) * math.cos(lat), a["lat"] - b["lat"])


def counties():
    names = {r["GEOID"]: r["NAME"] for r in table("2020_Gaz_counties_national.zip")}
    with open(os.path.join(ROOT, "web", "data", "counties.json"), "w", encoding="utf-8") as f:
        json.dump(names, f, ensure_ascii=False, separators=(",", ":"), sort_keys=True)
    print(f"{len(names)} county names")


def main():
    counties()
    people, boroughs = {}, {}
    with open(fetch("sub-est2023.csv"), encoding="latin-1", newline="") as f:
        for r in csv.DictReader(f):
            if r["SUMLEV"] == "162":
                people[r["STATE"] + r["PLACE"]] = int(r["ESTIMATESBASE2020"])
            elif r["SUMLEV"] == "061":
                people[r["STATE"] + r["COUNTY"] + r["COUSUB"]] = int(r["ESTIMATESBASE2020"])
            elif r["SUMLEV"] == "157" and r["STATE"] + r["PLACE"] == "3651000":
                # New York City's share of each of its five counties: the boroughs.
                boroughs["36" + r["COUNTY"]] = int(r["ESTIMATESBASE2020"])
    older = {r["GEOID"]: int(r["POP10"]) for r in table("2010_Gaz_places_national.zip")}

    states = {}
    for r in table("2020_Gaz_place_national.zip"):
        pop = people.get(r["GEOID"], older.get(r["GEOID"]))
        if pop is not None:
            states.setdefault(r["USPS"], []).append(
                {"name": plain(r["NAME"]), "lon": float(r["INTPTLONG"]), "lat": float(r["INTPTLAT"]), "pop": pop})
    for r in table("2020_Gaz_cousubs_national.zip"):
        # Active governments only, plus New York City's boroughs, which people do go by.
        borough = r["USPS"] == "NY" and r["NAME"].endswith(" borough") and r["GEOID"][:5] in boroughs
        pop = boroughs[r["GEOID"][:5]] if borough else people.get(r["GEOID"])
        if r["USPS"] in TOWN_STATES and (r["FUNCSTAT"] == "A" or borough) and pop is not None:
            states.setdefault(r["USPS"], []).append(
                {"name": plain(r["NAME"]), "lon": float(r["INTPTLONG"]), "lat": float(r["INTPTLAT"]), "pop": pop})

    out = os.path.join(ROOT, "web", "data")
    wanted = {s["code"] for s in json.load(open(os.path.join(out, "states.json")))}
    for code in sorted(wanted):
        places = sorted(states.get(code, []), key=lambda p: (-p["pop"], p["name"]))
        # A city and the township around it, or a place listed both ways, is one name on the map.
        kept, by_name = [], {}
        for p in places:
            if p["pop"] < MIN_PEOPLE or any(km(p, q) < SAME_PLACE_KM for q in by_name.get(p["name"], [])):
                continue
            by_name.setdefault(p["name"], []).append(p)
            kept.append(p)
        kept = kept[:MAX_PLACES]
        with open(os.path.join(out, f"{code.lower()}.places.json"), "w", encoding="utf-8") as f:
            json.dump([[p["name"], round(p["lon"], 4), round(p["lat"], 4), p["pop"]] for p in kept], f,
                      ensure_ascii=False, separators=(",", ":"))
        print(f"{code}: {len(kept)} places; largest: " + ", ".join(p["name"] for p in kept[:6]))


if __name__ == "__main__":
    main()

#!/usr/bin/env python3
"""Rebuild crates/core/data/places.tsv.gz from GeoNames (CC BY 4.0, https://www.geonames.org).

Usage: download into an empty folder, then run this with that folder:
  curl -O https://download.geonames.org/export/dump/cities1000.zip && unzip cities1000.zip
  curl -O https://download.geonames.org/export/dump/admin1CodesASCII.txt
  curl -O https://download.geonames.org/export/dump/countryInfo.txt
  python3 scripts/make-places.py <folder>

Format: "C" line of CC=Country pairs, "R<TAB>region<TAB>CC" lines (numbered from 0),
then one town per line: name, region number, lat*1e4, lon*1e4.
"""
import gzip
import os
import sys

src = sys.argv[1]
out_path = os.path.join(os.path.dirname(__file__), "..", "crates", "core", "data", "places.tsv.gz")

countries = {}
for line in open(os.path.join(src, "countryInfo.txt"), encoding="utf-8"):
    if not line.startswith("#"):
        f = line.rstrip("\n").split("\t")
        if len(f) > 4:
            countries[f[0]] = f[4]
admin = {}
for line in open(os.path.join(src, "admin1CodesASCII.txt"), encoding="utf-8"):
    f = line.rstrip("\n").split("\t")
    admin[f[0]] = f[2]

regions, region_id, towns = [], {}, []
for line in open(os.path.join(src, "cities1000.txt"), encoding="utf-8"):
    f = line.rstrip("\n").split("\t")
    name, lat, lon, cc, a1 = f[1], float(f[4]), float(f[5]), f[8], f[10]
    key = (admin.get(f"{cc}.{a1}", ""), cc)
    if key not in region_id:
        region_id[key] = len(regions)
        regions.append(key)
    towns.append(f"{name}\t{region_id[key]}\t{round(lat * 1e4)}\t{round(lon * 1e4)}")

lines = ["# GeoNames cities1000 (CC BY 4.0, https://www.geonames.org), compacted for pj-photos"]
lines.append("C\t" + "\t".join(f"{k}={v}" for k, v in sorted(countries.items())))
lines += [f"R\t{r}\t{cc}" for r, cc in regions]
lines += towns
with gzip.open(out_path, "wb", 9) as f:
    f.write(("\n".join(lines) + "\n").encode())
print(f"{len(towns)} towns, {len(regions)} regions -> {out_path}")

#!/usr/bin/env python3
"""Writes the generated GeoPackage fixtures (stdlib sqlite3 only).

  gpkg_mixed.gpkg   300 points (EPSG:4326, interior B-tree pages) + one 3000-vertex LineString Z
                    (spans overflow pages), GPKG blobs with and without envelopes.
  poly_edited.gpkg  copy of poly_golden.gpkg with feature fid=3 removed, fid=5 AREA changed, one polygon added.
"""
import math, os, shutil, sqlite3, struct

here = os.path.dirname(os.path.abspath(__file__))

def blob(srs, wkb, env=None):
    flags = 0x01 | ((1 if env else 0) << 1)
    h = b"GP" + bytes([0, flags]) + struct.pack("<i", srs)
    if env:
        h += struct.pack("<4d", *env)
    return h + wkb

def pt(x, y):
    return struct.pack("<BIdd", 1, 1, x, y)

def line_z(pts):
    return struct.pack("<BII", 1, 1002, len(pts)) + b"".join(struct.pack("<3d", *p) for p in pts)

def base(path):
    if os.path.exists(path):
        os.remove(path)
    c = sqlite3.connect(path)
    c.execute("PRAGMA application_id = 1196444487")
    c.execute("PRAGMA user_version = 10300")
    c.executescript("""
    CREATE TABLE gpkg_spatial_ref_sys (srs_name TEXT NOT NULL, srs_id INTEGER PRIMARY KEY, organization TEXT NOT NULL,
      organization_coordsys_id INTEGER NOT NULL, definition TEXT NOT NULL, description TEXT);
    INSERT INTO gpkg_spatial_ref_sys VALUES ('Undefined cartesian SRS', -1, 'NONE', -1, 'undefined', NULL);
    INSERT INTO gpkg_spatial_ref_sys VALUES ('Undefined geographic SRS', 0, 'NONE', 0, 'undefined', NULL);
    INSERT INTO gpkg_spatial_ref_sys VALUES ('WGS 84 geodetic', 4326, 'EPSG', 4326,
      'GEOGCS["WGS 84",DATUM["WGS_1984",SPHEROID["WGS 84",6378137,298.257223563]],PRIMEM["Greenwich",0],UNIT["degree",0.0174532925199433]]', NULL);
    CREATE TABLE gpkg_contents (table_name TEXT NOT NULL PRIMARY KEY, data_type TEXT NOT NULL, identifier TEXT UNIQUE,
      description TEXT DEFAULT '', last_change DATETIME, min_x DOUBLE, min_y DOUBLE, max_x DOUBLE, max_y DOUBLE, srs_id INTEGER);
    CREATE TABLE gpkg_geometry_columns (table_name TEXT NOT NULL, column_name TEXT NOT NULL, geometry_type_name TEXT NOT NULL,
      srs_id INTEGER NOT NULL, z TINYINT NOT NULL, m TINYINT NOT NULL, CONSTRAINT pk_geom_cols PRIMARY KEY (table_name, column_name));
    """)
    return c

def mixed():
    c = base(os.path.join(here, "gpkg_mixed.gpkg"))
    c.execute('CREATE TABLE "places" ("fid" INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL, "geom" POINT, "name" TEXT, "rank" INTEGER, "score" REAL)')
    for i in range(300):
        lon, lat = -10 + (i % 30) * 1.0, 35 + (i // 30) * 2.0
        env = (lon, lon, lat, lat) if i % 2 else None
        c.execute("INSERT INTO places (geom, name, rank, score) VALUES (?,?,?,?)", (blob(4326, pt(lon, lat), env), f"place {i}", i % 7, i / 3.0))
    c.execute("INSERT INTO gpkg_contents VALUES ('places','features','places','',NULL,-10,35,19,53,4326)")
    c.execute("INSERT INTO gpkg_geometry_columns VALUES ('places','geom','POINT',4326,0,0)")
    c.execute('CREATE TABLE "track" ("fid" INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL, "geom" LINESTRING, "label" TEXT)')
    pts = [(-5 + 20 * k / 2999, 40 + 5 * math.sin(k / 300), 100 + k) for k in range(3000)]
    c.execute("INSERT INTO track (geom, label) VALUES (?,?)", (blob(4326, line_z(pts), (-5, 15, 35, 45)), "long track"))
    c.execute("INSERT INTO gpkg_contents VALUES ('track','features','track','',NULL,-5,35,15,45,4326)")
    c.execute("INSERT INTO gpkg_geometry_columns VALUES ('track','geom','LINESTRING',4326,1,0)")
    c.commit()
    c.close()

def poly_edited():
    dst = os.path.join(here, "poly_edited.gpkg")
    shutil.copy(os.path.join(here, "poly_golden.gpkg"), dst)
    c = sqlite3.connect(dst)
    for t in [r[0] for r in c.execute("SELECT name FROM sqlite_master WHERE type='trigger'")]:
        c.execute(f'DROP TRIGGER "{t}"')  # rtree triggers need GDAL's ST_ functions
    c.execute("DELETE FROM poly WHERE fid = 3")
    c.execute("UPDATE poly SET AREA = 999.5 WHERE fid = 5")
    g = c.execute("SELECT geom, EAS_ID, PRFEDEA FROM poly WHERE fid = 1").fetchone()
    c.execute("INSERT INTO poly (geom, AREA, EAS_ID, PRFEDEA) VALUES (?, 1.0, 999, 'NEW')", (g[0],))
    c.commit()
    c.execute("VACUUM")
    c.close()

mixed()
poly_edited()

# -*- coding: utf-8 -*-
"""Concurrency-safe DWG->DXF cache, LRU pruning, and persistent SQLite R*Tree spatial index."""

from __future__ import annotations

import contextlib
import fcntl
import hashlib
import json
import os
import re
import shutil
import sqlite3
import subprocess
import tempfile
import time
from pathlib import Path
from typing import Any, Iterator

from .config import find_oda_binary, get_cache_dir, get_cache_max_bytes
from .telemetry import trace_stage

_PRUNABLE_EXTS = {".dxf", ".sqlite", ".jpg", ".pdf"}
_RTREE_SCHEMA_VERSION = "4.0"


def file_sha256(path: Path) -> str:
    """Return full 64-char SHA-256 hex digest of a file."""
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


@contextlib.contextmanager
def file_lock(lock_path: Path) -> Iterator[None]:
    """Acquire an exclusive advisory lock via fcntl.flock across threads and processes."""
    lock_path = Path(lock_path)
    lock_path.parent.mkdir(parents=True, exist_ok=True)
    f = open(lock_path, "a+", encoding="utf-8")
    try:
        fcntl.flock(f.fileno(), fcntl.LOCK_EX)
        try:
            os.utime(lock_path, None)
        except OSError:
            pass
        yield
    finally:
        try:
            fcntl.flock(f.fileno(), fcntl.LOCK_UN)
        finally:
            f.close()


def _try_unlink_stale_lock(lock_path: Path, now: float, max_age_sec: float) -> bool:
    """Unlink a stale .lock file only if older than ``max_age_sec`` and unlocked via LOCK_NB."""
    try:
        st = lock_path.stat()
    except OSError:
        return False
    if (now - st.st_mtime) < max_age_sec:
        return False
    fd = -1
    try:
        fd = os.open(lock_path, os.O_RDONLY)
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError:
        if fd >= 0:
            os.close(fd)
        return False
    try:
        try:
            st2 = lock_path.stat()
            if st2.st_ino != st.st_ino or (now - st2.st_mtime) < max_age_sec:
                return False
        except OSError:
            return False
        lock_path.unlink(missing_ok=True)
        return True
    except OSError:
        return False
    finally:
        try:
            fcntl.flock(fd, fcntl.LOCK_UN)
        except OSError:
            pass
        os.close(fd)


def prune_cache(
    cache_dir: Path,
    max_bytes: int,
    *,
    lock_max_age_sec: float = 3600.0,
) -> list[Path]:
    """Evict oldest cached files by mtime until <= max_bytes, and reap unlocked stale .lock files."""
    cache_dir = Path(cache_dir)
    if max_bytes <= 0 or not cache_dir.is_dir():
        return []

    entries: list[tuple[float, int, Path]] = []
    lock_candidates: list[Path] = []
    total = 0
    for item in cache_dir.iterdir():
        try:
            if not item.is_file():
                continue
            name_lower = item.name.lower()
            if name_lower.endswith(".lock"):
                lock_candidates.append(item)
                continue
            if item.suffix.lower() not in _PRUNABLE_EXTS:
                continue
            st = item.stat()
            total += st.st_size
            entries.append((st.st_mtime, st.st_size, item))
        except OSError:
            continue

    removed: list[Path] = []
    if total > max_bytes:
        entries.sort(key=lambda t: t[0])
        for _, size, path in entries:
            if total <= max_bytes:
                break
            try:
                path.unlink(missing_ok=True)
                total -= size
                removed.append(path)
            except OSError:
                continue

    if lock_candidates and lock_max_age_sec >= 0:
        now = time.time()
        for lp in lock_candidates:
            if _try_unlink_stale_lock(lp, now, lock_max_age_sec):
                removed.append(lp)

    return removed


def ensure_dxf(src: Path, cache_dir: Path | None = None) -> tuple[Path, str]:
    """Return (dxf_path, sha256_sig), converting .dwg via ODAFileConverter under file_lock."""
    src = Path(src).expanduser().resolve()
    if not src.exists():
        raise FileNotFoundError(f"File not found: {src}")
    if src.stat().st_size == 0:
        raise ValueError(f"Empty / corrupted 0-byte CAD file: {src}")

    cdir = Path(cache_dir) if cache_dir is not None else get_cache_dir()
    cdir.mkdir(parents=True, exist_ok=True)
    sig = file_sha256(src)
    ext = src.suffix.lower()
    src_mb = round(src.stat().st_size / (1024.0 * 1024.0), 2)
    with trace_stage("cache.ensure_dxf", file=src.name, ext=ext, src_mb=src_mb) as tf:
        if ext == ".dxf":
            tf["disk_cache_hit"] = True
            tf["dxf_mb"] = src_mb
            return src, sig
        if ext != ".dwg":
            raise ValueError(f"Unsupported file extension: {ext} (expected .dwg or .dxf)")

        cached_dxf = cdir / f"{sig}.dxf"
        with file_lock(cdir / f"{sig}.lock"):
            if cached_dxf.exists() and cached_dxf.stat().st_size > 0:
                try:
                    os.utime(cached_dxf, None)
                except OSError:
                    pass
                tf["disk_cache_hit"] = True
                tf["dxf_mb"] = round(cached_dxf.stat().st_size / (1024.0 * 1024.0), 2)
                return cached_dxf, sig

            tf["disk_cache_hit"] = False
            oda_bin = find_oda_binary()
            if oda_bin is None:
                raise RuntimeError(
                    "ODAFileConverter not found. Install ODA or set CADPEEK_ODA_BIN=/path/to/ODAFileConverter "
                    "(run `cadpeek doctor` for diagnostics)."
                )
            xvfb = shutil.which("xvfb-run")
            if not xvfb:
                raise RuntimeError("xvfb-run not found. Install `xvfb` (e.g. `sudo apt install xvfb`).")

            oda_dir = oda_bin.parent
            from .text import convert_dxf_m5_streaming

            with tempfile.TemporaryDirectory(prefix="cadpeek_") as td:
                in_dir = Path(td) / "in"
                out_dir = Path(td) / "out"
                in_dir.mkdir()
                out_dir.mkdir()
                from .config import get_t3_conv_url

                t3_url = get_t3_conv_url()
                input_dwg = in_dir / "input.dwg"
                used_bridge = False
                if t3_url:
                    try:
                        from .xrefs import convert_tianzheng_via_bridge, probe_dwg_header

                        if probe_dwg_header(src).get("tianzheng_suspected"):
                            t_br = time.perf_counter()
                            used_bridge = convert_tianzheng_via_bridge(src, input_dwg, bridge_url=t3_url) is not None
                            tf["t3_conv_ms"] = round((time.perf_counter() - t_br) * 1000.0, 1)
                    except Exception:
                        used_bridge = False
                tf["t3_conv_used"] = used_bridge
                if not used_bridge:
                    shutil.copy2(src, input_dwg)

                env = os.environ.copy()
                env["LD_LIBRARY_PATH"] = f"{oda_dir}:{env.get('LD_LIBRARY_PATH', '')}"
                env.pop("WAYLAND_DISPLAY", None)
                cmd = [
                    xvfb, "-a",
                    str(oda_bin),
                    str(in_dir), str(out_dir),
                    "ACAD2018", "DXF", "0", "1", "*.dwg",
                ]
                t_oda = time.perf_counter()
                res = subprocess.run(cmd, env=env, capture_output=True, text=True, timeout=240)
                tf["oda_ms"] = round((time.perf_counter() - t_oda) * 1000.0, 1)
                dxf_out = out_dir / "input.dxf"
                if res.returncode != 0 or not dxf_out.exists():
                    raise RuntimeError(
                        f"ODAFileConverter failed (rc={res.returncode}): {res.stderr or res.stdout}"
                    )
                t_m5 = time.perf_counter()
                convert_dxf_m5_streaming(dxf_out, cached_dxf)
                tf["m5_stream_ms"] = round((time.perf_counter() - t_m5) * 1000.0, 1)
                tf["dxf_mb"] = round(cached_dxf.stat().st_size / (1024.0 * 1024.0), 2)

        prune_cache(cdir, get_cache_max_bytes())
        return cached_dxf, sig


def _sanitize_layout_slug(layout_name: str) -> str:
    slug = re.sub(r"[^A-Za-z0-9._-]+", "_", layout_name).strip("_") or "layout"
    if slug != layout_name:
        digest = hashlib.sha1(layout_name.encode("utf-8")).hexdigest()[:6]
        return f"{slug}_{digest}"
    return slug


def _normalize_entity_row(row: Any) -> tuple[str, str, str, int, float, float, float, float]:
    if isinstance(row, dict):
        handle = str(row["handle"])
        dxftype = str(row["dxftype"])
        layer = str(row.get("layer", "0"))
        aci = int(row.get("aci", 7))
        if "bbox" in row:
            x0, y0, x1, y1 = row["bbox"]
        else:
            x0 = row.get("minx", row.get("xmin", 0.0))
            y0 = row.get("miny", row.get("ymin", 0.0))
            x1 = row.get("maxx", row.get("xmax", x0))
            y1 = row.get("maxy", row.get("ymax", y0))
    else:
        handle, dxftype, layer, aci, x0, y0, x1, y1 = row
    minx, maxx = min(float(x0), float(x1)), max(float(x0), float(x1))
    miny, maxy = min(float(y0), float(y1)), max(float(y0), float(y1))
    return str(handle), str(dxftype), str(layer), int(aci), minx, maxx, miny, maxy


def _normalize_text_row(row: Any) -> tuple[float, float, str, int, float, str, str]:
    if isinstance(row, dict):
        return (
            float(row.get("x", 0.0)),
            float(row.get("y", 0.0)),
            str(row.get("layer", "0")),
            int(row.get("aci", 7)),
            float(row.get("height", 0.0)),
            str(row.get("etype", row.get("type", "TEXT"))),
            str(row.get("text", "")),
        )
    x, y, layer, aci, height, etype, text = row
    return float(x), float(y), str(layer), int(aci), float(height), str(etype), str(text)


class SpatialIndexCache:
    """Persistent .v4.sqlite cache backed by SQLite R*Tree for bbox & regex queries."""

    SCHEMA_VERSION = _RTREE_SCHEMA_VERSION

    @staticmethod
    def db_path(cache_dir: Path, sig: str, layout_name: str) -> Path:
        """Return deterministic .v4.sqlite path for a drawing signature and layout."""
        slug = _sanitize_layout_slug(layout_name)
        return Path(cache_dir) / f"{sig}_{slug}.v4.sqlite"

    @classmethod
    def load_valid(cls, db_path: Path, sig: str, layout_name: str) -> dict[str, Any] | None:
        """Load cached payload dict iff schema_version, file_sig, and layout match."""
        db_path = Path(db_path)
        if not db_path.is_file() or db_path.stat().st_size == 0:
            return None
        try:
            con = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True)
        except sqlite3.Error:
            return None
        try:
            rows = dict(con.execute("SELECT key, value FROM meta").fetchall())
            if json.loads(rows.get("schema_version", "null")) != cls.SCHEMA_VERSION:
                return None
            if json.loads(rows.get("file_sig", "null")) != sig:
                return None
            if json.loads(rows.get("layout", "null")) != layout_name:
                return None
            payload = json.loads(rows["payload"])
        except (sqlite3.Error, KeyError, json.JSONDecodeError, TypeError):
            return None
        finally:
            con.close()

        try:
            os.utime(db_path, None)
        except OSError:
            pass
        return payload

    @classmethod
    def write_atomic(
        cls,
        db_path: Path,
        sig: str,
        layout_name: str,
        entity_rows: list[Any],
        text_rows: list[Any],
        payload_dict: dict[str, Any],
    ) -> Path:
        """Build R*Tree + entity/text/meta tables in a temp SQLite file and os.replace atomically."""
        db_path = Path(db_path)
        db_path.parent.mkdir(parents=True, exist_ok=True)
        lock_file = db_path.with_name(db_path.name + ".lock")

        with file_lock(lock_file):
            fd, tmp_name = tempfile.mkstemp(
                prefix=f".tmp_{db_path.stem}_",
                suffix=".sqlite",
                dir=str(db_path.parent),
            )
            os.close(fd)
            tmp_path = Path(tmp_name)
            try:
                con = sqlite3.connect(str(tmp_path))
                try:
                    con.execute("PRAGMA journal_mode=DELETE")
                    con.execute("PRAGMA synchronous=NORMAL")
                    con.execute(
                        "CREATE VIRTUAL TABLE rtree_entities USING rtree(id, minx, maxx, miny, maxy)"
                    )
                    con.execute(
                        """
                        CREATE TABLE entities (
                            id INTEGER PRIMARY KEY,
                            handle TEXT NOT NULL,
                            dxftype TEXT NOT NULL,
                            layer TEXT NOT NULL,
                            aci INTEGER NOT NULL
                        )
                        """
                    )
                    con.execute("CREATE INDEX idx_entities_handle ON entities(handle)")
                    con.execute(
                        """
                        CREATE TABLE texts (
                            id INTEGER PRIMARY KEY,
                            x REAL NOT NULL,
                            y REAL NOT NULL,
                            layer TEXT NOT NULL,
                            aci INTEGER NOT NULL,
                            height REAL NOT NULL,
                            etype TEXT NOT NULL,
                            text TEXT NOT NULL
                        )
                        """
                    )
                    con.execute(
                        "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL)"
                    )

                    ent_records: list[tuple[int, str, str, str, int]] = []
                    rtree_records: list[tuple[int, float, float, float, float]] = []
                    for idx, raw in enumerate(entity_rows, start=1):
                        handle, dxftype, layer, aci, minx, maxx, miny, maxy = _normalize_entity_row(raw)
                        ent_records.append((idx, handle, dxftype, layer, aci))
                        rtree_records.append((idx, minx, maxx, miny, maxy))

                    if ent_records:
                        con.executemany(
                            "INSERT INTO entities(id, handle, dxftype, layer, aci) VALUES (?, ?, ?, ?, ?)",
                            ent_records,
                        )
                        con.executemany(
                            "INSERT INTO rtree_entities(id, minx, maxx, miny, maxy) VALUES (?, ?, ?, ?, ?)",
                            rtree_records,
                        )

                    txt_records = [_normalize_text_row(r) for r in text_rows]
                    if txt_records:
                        con.executemany(
                            "INSERT INTO texts(x, y, layer, aci, height, etype, text) VALUES (?, ?, ?, ?, ?, ?, ?)",
                            txt_records,
                        )

                    meta_rows = [
                        ("schema_version", json.dumps(cls.SCHEMA_VERSION)),
                        ("file_sig", json.dumps(sig)),
                        ("layout", json.dumps(layout_name)),
                        ("payload", json.dumps(payload_dict, ensure_ascii=False)),
                    ]
                    con.executemany("INSERT INTO meta(key, value) VALUES (?, ?)", meta_rows)
                    con.commit()
                finally:
                    con.close()
                os.replace(tmp_path, db_path)
            except BaseException:
                tmp_path.unlink(missing_ok=True)
                raise
        return db_path

    @staticmethod
    def query_handles_in_bbox(
        db_path: Path,
        xmin: float,
        ymin: float,
        xmax: float,
        ymax: float,
    ) -> set[str]:
        """Return handles whose R*Tree bounding box intersects [xmin..xmax, ymin..ymax]."""
        db_path = Path(db_path)
        if not db_path.is_file():
            return set()
        lo_x, hi_x = min(float(xmin), float(xmax)), max(float(xmin), float(xmax))
        lo_y, hi_y = min(float(ymin), float(ymax)), max(float(ymin), float(ymax))
        con = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True)
        try:
            cur = con.execute(
                """
                SELECT e.handle
                FROM rtree_entities AS r
                JOIN entities AS e ON e.id = r.id
                WHERE r.maxx >= ? AND r.minx <= ? AND r.maxy >= ? AND r.miny <= ?
                """,
                (lo_x, hi_x, lo_y, hi_y),
            )
            return {row[0] for row in cur.fetchall()}
        finally:
            con.close()

    @staticmethod
    def query_overview_handles(
        db_path: Path,
        min_span: float,
        keep_types: tuple[str, ...] = (
            "TEXT",
            "MTEXT",
            "ATTRIB",
            "ATTDEF",
            "INSERT",
            "DIMENSION",
            "MULTILEADER",
            "ACAD_TABLE",
            "LINE",
            "ARC",
            "CIRCLE",
            "ELLIPSE",
            "SOLID",
        ),
        bbox: tuple[float, float, float, float] | None = None,
    ) -> set[str]:
        """Return annotation/block/primitive handles plus sub-pixel-culled large geometry handles."""
        db_path = Path(db_path)
        if not db_path.is_file():
            return set()
        types = tuple(str(t) for t in keep_types if t)
        span = float(min_span)
        con = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True)
        try:
            if types:
                placeholders = ",".join("?" for _ in types)
                lod_clause = (
                    f"(e.dxftype IN ({placeholders})"
                    " OR (r.maxx - r.minx) >= ?"
                    " OR (r.maxy - r.miny) >= ?)"
                )
                lod_params: tuple[Any, ...] = (*types, span, span)
            else:
                lod_clause = "((r.maxx - r.minx) >= ? OR (r.maxy - r.miny) >= ?)"
                lod_params = (span, span)
            if bbox is not None:
                lo_x, hi_x = min(float(bbox[0]), float(bbox[2])), max(float(bbox[0]), float(bbox[2]))
                lo_y, hi_y = min(float(bbox[1]), float(bbox[3])), max(float(bbox[1]), float(bbox[3]))
                where_sql = f"(r.minx <= ? AND r.maxx >= ? AND r.miny <= ? AND r.maxy >= ?) AND {lod_clause}"
                params: tuple[Any, ...] = (hi_x, lo_x, hi_y, lo_y, *lod_params)
            else:
                where_sql = lod_clause
                params = lod_params
            sql = f"""
                SELECT e.handle
                FROM rtree_entities AS r
                JOIN entities AS e ON e.id = r.id
                WHERE {where_sql}
            """
            cur = con.execute(sql, params)
            return {row[0] for row in cur.fetchall()}
        finally:
            con.close()

    @classmethod
    def try_load_cached_inspect(
        cls,
        cdir: Path,
        sig: str,
        layout: str,
        auto_rotate: bool,
        y_tol: float,
    ) -> tuple[dict[str, Any] | None, Path | None]:
        """Resolve auto-layout pointer if needed and load valid cached inspect payload."""
        target = layout
        if layout.lower() == "auto":
            ptr_path = Path(cdir) / f"{sig}_auto_layout.json"
            if not ptr_path.is_file():
                return None, None
            try:
                target = json.loads(ptr_path.read_text(encoding="utf-8"))["layout"]
            except (OSError, KeyError, json.JSONDecodeError, TypeError):
                return None, None
        db_path = cls.db_path(cdir, sig, target)
        cached = cls.load_valid(db_path, sig, target)
        if cached is None:
            return None, None
        opts = cached.get("_cache_opts", {})
        if opts.get("auto_rotate") != bool(auto_rotate) or abs(float(opts.get("y_tol", y_tol)) - float(y_tol)) > 1e-6:
            return None, None
        return cached, db_path

    @staticmethod
    def search_texts(db_path: Path, regex_pattern: str) -> list[dict[str, Any]]:
        """Search indexed texts using a case-insensitive Python regex."""
        db_path = Path(db_path)
        if not db_path.is_file():
            return []
        pat = re.compile(regex_pattern, re.IGNORECASE)
        con = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True)
        try:
            con.create_function("MATCH_PAT", 1, lambda val: 1 if pat.search(val or "") else 0)
            cur = con.execute(
                """
                SELECT x, y, layer, aci, height, etype, text
                FROM texts
                WHERE MATCH_PAT(text) = 1
                """
            )
            return [
                {
                    "x": row[0],
                    "y": row[1],
                    "layer": row[2],
                    "aci": row[3],
                    "height": row[4],
                    "etype": row[5],
                    "text": row[6],
                }
                for row in cur.fetchall()
            ]
        finally:
            con.close()

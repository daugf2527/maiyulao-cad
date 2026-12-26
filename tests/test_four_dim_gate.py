"""Unit tests (including negative/falsification cases) for the 4-dimension referee metrics & sampler."""
from __future__ import annotations

import sys
import tempfile
import unittest
from pathlib import Path

from PIL import Image, ImageDraw

REPO_ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(REPO_ROOT / "scripts" / "eval"))

from four_dim_metrics import (
    classify_cad_file,
    discover_tiered_corpus,
    line_art_similarity,
)


class TestFourDimMetricsAndSampler(unittest.TestCase):
    def test_line_art_similarity_tolerates_1px_antialias_shift(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            p1 = Path(td) / "a.png"
            p2 = Path(td) / "b.png"
            im1 = Image.new("L", (400, 400), color=255)
            d1 = ImageDraw.Draw(im1)
            d1.rectangle([60, 60, 320, 280], outline=0, width=2)
            d1.ellipse([150, 120, 250, 220], outline=0, width=2)
            im1.save(p1)

            # Shift every stroke by 1px (simulating different PDF rasterizer anti-aliasing)
            im2 = Image.new("L", (400, 400), color=255)
            d2 = ImageDraw.Draw(im2)
            d2.rectangle([61, 61, 321, 281], outline=0, width=2)
            d2.ellipse([151, 121, 251, 221], outline=0, width=2)
            im2.save(p2)

            sim = line_art_similarity(p1, p2, tol_px=2.5, canvas_px=400)
            self.assertGreaterEqual(sim["f1_tol"], 0.98)
            self.assertAlmostEqual(sim["ink_ratio"], 1.0, delta=0.08)

    def test_negative_missing_geometry_and_thick_overdraw_caught(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            ref = Path(td) / "ref.png"
            missing = Path(td) / "missing.png"
            overdraw = Path(td) / "overdraw.png"

            im_ref = Image.new("L", (400, 400), color=255)
            dr = ImageDraw.Draw(im_ref)
            dr.rectangle([40, 40, 360, 360], outline=0, width=2)
            dr.ellipse([120, 120, 280, 280], outline=0, width=2)
            im_ref.save(ref)

            # Missing inner circle -> recall drops sharply
            im_miss = Image.new("L", (400, 400), color=255)
            ImageDraw.Draw(im_miss).rectangle([40, 40, 360, 360], outline=0, width=2)
            im_miss.save(missing)
            sim_miss = line_art_similarity(missing, ref, tol_px=2.5, canvas_px=400)
            self.assertLess(sim_miss["recall_tol"], 0.80)

            # Bloated/ghosted triple-thick duplicate overdraw -> ink_ratio catches > 2.2x bloat!
            im_over = Image.new("L", (400, 400), color=255)
            do = ImageDraw.Draw(im_over)
            do.rectangle([40, 40, 360, 360], outline=0, width=8)
            do.ellipse([120, 120, 280, 280], outline=0, width=8)
            im_over.save(overdraw)
            sim_over = line_art_similarity(overdraw, ref, tol_px=4.0, canvas_px=400)
            self.assertGreater(sim_over["ink_ratio"], 2.5)

    def test_sampler_excludes_libredwg_tokens_and_assigns_tiers(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            (root / "clean").mkdir()
            (root / "libredwg").mkdir()
            (root / "clean" / "a2018.dwg").write_bytes(b"AC1032" + b"\x00" * 64)
            (root / "clean" / "b2010.dwg").write_bytes(b"AC1024" + b"\x00" * 64)
            (root / "clean" / "c2000.dwg").write_bytes(b"AC1015" + b"\x00" * 64)
            (root / "libredwg" / "gpl.dwg").write_bytes(b"AC1032" + b"\x00" * 64)

            self.assertIsNone(classify_cad_file(root / "libredwg" / "gpl.dwg", root))
            items = discover_tiered_corpus([root], mode="full")
            tiers = {it.rel_id: it.tier for it in items}
            self.assertEqual(
                tiers,
                {
                    "clean/a2018.dwg": "tier1_core",
                    "clean/b2010.dwg": "tier2_compat",
                    "clean/c2000.dwg": "tier3_legacy_import",
                },
            )


if __name__ == "__main__":
    unittest.main()

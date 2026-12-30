"""Unit tests for scripts/eval/ratchet_propose.py and four_dim_gate run envelope."""
from __future__ import annotations

import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts" / "eval"))

import ratchet_propose


def _sample_baseline() -> dict:
    return {
        "schema": 2,
        "mode": "full",
        "corpus_sha": "abc1234",
        "env": {"profile": "release", "runner_class": "8c16g"},
        "ratchet_floors": {"draw": 20, "render": 15},
        "ratchet_ceilings": {
            "draw": {"diff": 3, "refused": 1},
            "render": {"diff": 2, "refused": 0},
        },
        "perf_budgets": {"wall_s": 100.0, "peak_rss_mb": 1000.0},
    }


def _sample_report(
    *,
    corpus_sha: str = "abc1234",
    profile: str = "release",
    runner_class: str = "8c16g",
    draw_pass: int = 21,
    draw_diff: int = 2,
    draw_refused: int = 1,
    draw_fail: int = 0,
    wall_s: float = 85.0,
    peak_rss_mb: float = 950.0,
    draw_non_pass: list[dict] | None = None,
) -> dict:
    tally = {
        "strict_pass": draw_pass,
        "diff": draw_diff,
        "refused": draw_refused,
        "fail": draw_fail,
    }
    if draw_non_pass is not None:
        tally["non_pass_samples"] = draw_non_pass
    return {
        "env": {
            "commit": "deadbeef",
            "corpus_sha": corpus_sha,
            "profile": profile,
            "runner_class": runner_class,
            "wall_s": wall_s,
            "peak_rss_mb": peak_rss_mb,
        },
        "dimensions": {
            "draw": {"tally": tally},
            "render": {"tally": {"strict_pass": 15, "diff": 2, "refused": 0, "fail": 0}},
        },
    }


class TestRatchetPropose(unittest.TestCase):
    def test_tightens_floors_ceilings_and_perf_on_matching_release_8c16g(self) -> None:
        res = ratchet_propose.propose_update(_sample_report(), _sample_baseline())
        self.assertEqual(res["status"], "propose")
        cand = res["candidate_baseline"]
        self.assertEqual(cand["ratchet_floors"]["draw"], 21)
        self.assertEqual(cand["ratchet_ceilings"]["draw"]["diff"], 2)
        # wall_s dropped 15% (>=10%) -> tightened; peak_rss_mb dropped 5% (<10%) -> untouched
        self.assertEqual(cand["perf_budgets"]["wall_s"], 85.0)
        self.assertEqual(cand["perf_budgets"]["peak_rss_mb"], 1000.0)

    def test_refuses_corpus_sha_mismatch(self) -> None:
        res = ratchet_propose.propose_update(
            _sample_report(corpus_sha="different_sha"), _sample_baseline()
        )
        self.assertEqual(res["status"], "incompatible")
        self.assertFalse(res["changed"])

    def test_refuses_regression_and_fail(self) -> None:
        res = ratchet_propose.propose_update(
            _sample_report(draw_pass=19, draw_fail=1), _sample_baseline()
        )
        self.assertEqual(res["status"], "regressed")
        self.assertFalse(res["changed"])
        self.assertTrue(any("fail=1" in r for r in res["regressions"]))
        self.assertTrue(any("strict_pass=19" in r for r in res["regressions"]))

    def test_skips_perf_budget_across_profiles_or_runners(self) -> None:
        res = ratchet_propose.propose_update(
            _sample_report(profile="ci", runner_class="github-hosted", wall_s=50.0),
            _sample_baseline(),
        )
        self.assertEqual(res["status"], "propose")
        self.assertEqual(res["candidate_baseline"]["perf_budgets"]["wall_s"], 100.0)
        self.assertIn("perf budget skipped", res["env_note"])

    def test_backlog_add_and_graduate_after_three_clean_runs(self) -> None:
        backlog = {
            "schema": 1,
            "items": [
                {"dim": "draw", "id": "case_a.dwg", "status": "diff", "streak_pass": 2},
                {"dim": "draw", "id": "case_b.dwg", "status": "diff", "streak_pass": 1},
            ],
        }
        report = _sample_report(
            draw_non_pass=[
                {"id": "case_b.dwg", "status": "diff"},
                {"id": "case_c.dwg", "status": "refused"},
            ]
        )
        res = ratchet_propose.propose_update(report, _sample_baseline(), backlog, graduate_streak=3)
        self.assertEqual(res["status"], "propose")
        self.assertEqual(res["backlog_graduated"], ["draw/case_a.dwg (streak=3)"])
        self.assertEqual(res["backlog_added"], ["draw/case_c.dwg (refused)"])
        remaining = {item["id"]: item for item in res["candidate_backlog"]["items"]}
        self.assertEqual(set(remaining), {"case_b.dwg", "case_c.dwg"})
        self.assertEqual(remaining["case_b.dwg"]["streak_pass"], 0)

    def test_run_envelope_detects_profile_and_rss(self) -> None:
        env = ratchet_propose.build_run_envelope(
            bin_path="/tmp/target/release/maiyulao-cad",
            roots=[ROOT],
            repo_root=ROOT,
            jobs=4,
            elapsed_s=12.345,
            dimensions={"perf": {"records": [{"peak_rss_mb": 120.5}, {"peak_rss_mb": 240.0}]}},
            runner_class="8c16g",
            corpus_sha="sha-pin-1",
        )
        self.assertEqual(env["profile"], "release")
        self.assertEqual(env["runner_class"], "8c16g")
        self.assertEqual(env["corpus_sha"], "sha-pin-1")
        self.assertEqual(env["wall_s"], 12.35)
        self.assertEqual(env["peak_rss_mb"], 240.0)


if __name__ == "__main__":
    unittest.main()

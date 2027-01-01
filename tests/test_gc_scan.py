"""scripts/audit/gc_scan.py 的离线回归测试（只依赖标准库 + 本地 git）。

覆盖：

* Rust 源码掩码与 ``#[cfg(test)]`` 剔除：字面量里的 ``{``/``fn``、原始字符串、字符与生命周期、
  嵌套块注释；测试路径识别；非测试 LOC 与 fn 区间。
* Signal A：``git log`` 解析、热度×体量排序与并列时的确定性键；临时仓库里锚定 HEAD 时间的窗口。
* Signal B：jscpd JSON 解析（路径归一、``startLoc``/``start`` 两种形态、确定性排序），
  工具缺失/关闭/报告损坏/子进程失败时的结构化 ``skipped`` 降级。
* Signal C：分词与停用词、Jaccard/包含阈值、
  ``block_child_layer_effect`` / ``child_layer_effect`` / ``block_child_shown`` 聚成一簇，
  普通文件内部不比、巨型文件内部可比、只共享泛词不连边、星形聚类不链式串联。
* Top-3 候选 4 字段 schema 与反膨胀校验，回归命令生成，端到端 JSON 逐字节确定与只读保证。
* ``.github/workflows/gc-audit.yml``：周期 + 手动触发、只读权限、Action 钉 40 位 SHA、不提交不推送。

可用 ``python3 -m unittest tests/test_gc_scan.py`` 直接运行。
"""

from __future__ import annotations

import contextlib
import io
import json
import os
import re
import subprocess
import sys
import tempfile
import textwrap
import unittest
from pathlib import Path
from unittest import mock

REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(REPO / "scripts" / "audit"))
import gc_scan as gs  # noqa: E402


def _fn(name: str, path: str, line: int = 1, loc: int = 10) -> gs.FnDecl:
    return gs.FnDecl(name=name, path=path, line=line, end_line=line + loc - 1, is_pub=True)


def _git(root: Path, *args: str, date: str | None = None) -> str:
    env = dict(os.environ)
    env.update(
        GIT_AUTHOR_NAME="t", GIT_AUTHOR_EMAIL="t@example.invalid",
        GIT_COMMITTER_NAME="t", GIT_COMMITTER_EMAIL="t@example.invalid",
        GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1",
    )
    if date:
        env["GIT_AUTHOR_DATE"] = env["GIT_COMMITTER_DATE"] = date
    return subprocess.run(["git", "-C", str(root), *args], check=True, capture_output=True, text=True,
                          env=env).stdout


def _write(root: Path, rel: str, text: str) -> None:
    p = root / rel
    p.parent.mkdir(parents=True, exist_ok=True)
    p.write_text(textwrap.dedent(text), encoding="utf-8")


def _commit(root: Path, msg: str, date: str) -> None:
    _git(root, "add", "-A")
    _git(root, "commit", "-q", "--no-gpg-sign", "-m", msg, date=date)


FIXTURE_FILES = {
    "rust/crates/cad-scene-ir/src/geometry_core.rs": """
        pub fn block_child_shown(layer_on: bool, frozen: bool) -> bool {
            layer_on && !frozen
        }

        pub fn unrelated_area_sum(xs: &[f64]) -> f64 {
            xs.iter().sum()
        }

        #[cfg(test)]
        mod tests {
            use super::*;
            #[test]
            fn block_child_shown_follows_inheritance() {
                assert!(block_child_shown(true, false));
            }
            fn block_child_layer_effect_in_test_only() {}
        }
        """,
    "rust/cadpeek_rs/src/drawing/session.rs": """
        /// fn fake_in_doc_comment() {}
        pub(crate) fn block_child_layer_effect(raw: &str, depth: usize) -> (bool, bool) {
            let s = "fn not_a_fn() { {";
            let c = '{';
            (raw.is_empty() && s.len() > depth, c == '{')
        }
        """,
    "rust/cadpeek_rs/src/drawing/xref_overlay.rs": """
        fn child_layer_effect<'a>(raw: &'a str) -> &'a str {
            let r = r#"fn nope() { "#;
            if r.is_empty() { raw } else { raw }
        }
        """,
    "rust/cadpeek_rs/tests/cli_layers.rs": """
        #[test]
        fn nested_off_layers_keep_children() {
            let _ = maiyulao_cad::child_layer_effect("0");
        }
        """,
}


def _fixture_repo(root: Path) -> None:
    _git(root, "init", "-q", "-b", "main")
    _write(root, "README.md", "fixture\n")
    _commit(root, "root", "2026-10-01T00:00:00+00:00")  # 无父提交：不计入热度
    _write(root, "rust/cadpeek_rs/src/lib.rs", "pub fn lib_entry_point() {}\n")
    _commit(root, "old", "2026-11-01T00:00:00+00:00")
    for rel, text in FIXTURE_FILES.items():
        _write(root, rel, text)
    _commit(root, "feat: helpers", "2026-12-30T00:00:00+00:00")
    _write(root, "rust/cadpeek_rs/src/drawing/session.rs",
           FIXTURE_FILES["rust/cadpeek_rs/src/drawing/session.rs"] + "\npub fn session_tail_marker() {}\n")
    _commit(root, "fix: session", "2026-12-31T00:00:00+00:00")


class TestMaskingAndLoc(unittest.TestCase):
    def test_mask_preserves_length_and_newlines(self) -> None:
        src = 'let a = "x{\\"y"; // fn c() {\n/* /* fn d() */ { */ let b = r##"}"#"##; let ch = \'}\';\n'
        masked = gs.mask_rust(src)
        self.assertEqual(len(masked), len(src))
        self.assertEqual([i for i, c in enumerate(src) if c == "\n"], [i for i, c in enumerate(masked) if c == "\n"])
        self.assertNotIn("fn", masked)
        self.assertNotIn("{", masked)
        self.assertNotIn("}", masked)

    def test_lifetimes_are_not_char_literals(self) -> None:
        masked = gs.mask_rust("fn f<'a>(x: &'a str) -> &'a str { 'outer: loop { break 'outer; } x }")
        self.assertIn("fn f<'a>", masked)
        self.assertEqual(masked.count("{"), 2)

    def test_cfg_test_items_are_stripped_from_fns_and_loc(self) -> None:
        text = textwrap.dedent(FIXTURE_FILES["rust/crates/cad-scene-ir/src/geometry_core.rs"])
        sf = gs.analyze_source("rust/crates/cad-scene-ir/src/geometry_core.rs", text, with_tests=True)
        self.assertEqual([f.name for f in sf.fns], ["block_child_shown", "unrelated_area_sum"])
        self.assertEqual(sf.loc, 6)
        self.assertEqual((sf.fns[0].line, sf.fns[0].end_line), (2, 4))
        self.assertEqual([t.name for t in sf.tests], ["block_child_shown_follows_inheritance"])
        self.assertIn("block_child_shown", sf.tests[0].idents)

    def test_cfg_test_on_single_fn_and_use(self) -> None:
        text = "#[cfg(test)]\nuse std::fmt;\n#[cfg(test)]\n#[allow(dead_code)]\nfn only_test() { }\nfn kept_fn() {}\n"
        sf = gs.analyze_source("rust/x/src/a.rs", text)
        self.assertEqual([f.name for f in sf.fns], ["kept_fn"])
        self.assertEqual(sf.loc, 1)

    def test_literal_braces_and_doc_comments_do_not_create_fns(self) -> None:
        text = textwrap.dedent(FIXTURE_FILES["rust/cadpeek_rs/src/drawing/session.rs"])
        sf = gs.analyze_source("rust/cadpeek_rs/src/drawing/session.rs", text)
        self.assertEqual([(f.name, f.line, f.end_line) for f in sf.fns], [("block_child_layer_effect", 3, 7)])

    def test_test_paths(self) -> None:
        for p in ("rust/cadpeek_rs/tests/a.rs", "rust/crates/x/src/scene_ir/tests.rs",
                  "rust/crates/x/src/foo_tests.rs", "rust/crates/x/src/foo_test.rs", "rust/crates/x/benches/b.rs"):
            self.assertTrue(gs.is_test_path(p), p)
        for p in ("rust/cadpeek_rs/src/tests_support.rs", "rust/crates/x/src/contest.rs", "rust/crates/x/src/lib.rs"):
            self.assertFalse(gs.is_test_path(p), p)


class TestHeatScoring(unittest.TestCase):
    def test_parse_heat_log_counts_each_commit_once_per_file(self) -> None:
        log = "\0aaa p1\n\nrust/a.rs\nrust/b.rs\nrust/a.rs\n\0bbb p2\n\nrust/a.rs\n\0\n"
        self.assertEqual(gs.parse_heat_log(log), {"rust/a.rs": 2, "rust/b.rs": 1})

    def test_parentless_commits_are_not_heat(self) -> None:
        # 根提交 / 浅克隆嫁接边界相对空树 diff，会把所有文件记一次，必须跳过。
        log = "\0root\n\nrust/a.rs\nrust/b.rs\n\0child root\n\nrust/a.rs\n"
        self.assertEqual(gs.parse_heat_log(log), {"rust/a.rs": 1})

    def test_score_is_commits_times_loc_with_deterministic_ties(self) -> None:
        files = [gs.SourceFile("rust/b.rs", 100, []), gs.SourceFile("rust/a.rs", 100, []),
                 gs.SourceFile("rust/big.rs", 1000, []), gs.SourceFile("rust/cold.rs", 9000, []),
                 gs.SourceFile("rust/z.rs", 50, [])]
        heat = {"rust/a.rs": 3, "rust/b.rs": 3, "rust/big.rs": 1, "rust/z.rs": 6}
        rows = gs.score_hotspots(files, heat, top=3)
        self.assertEqual([(r["path"], r["score"], r["rank"]) for r in rows],
                         [("rust/big.rs", 1000, 1), ("rust/a.rs", 300, 2), ("rust/b.rs", 300, 3)])
        self.assertNotIn("rust/cold.rs", [r["path"] for r in gs.score_hotspots(files, heat, top=10)])

    def test_window_is_anchored_at_head_commit_time(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            _fixture_repo(root)
            head = gs.head_info(root)
            heat = gs.commit_heat(root, 14, head["commit_time"])
            self.assertEqual(heat["rust/cadpeek_rs/src/drawing/session.rs"], 2)
            self.assertEqual(heat["rust/crates/cad-scene-ir/src/geometry_core.rs"], 1)
            self.assertNotIn("rust/cadpeek_rs/src/lib.rs", heat)  # 2026-11-01 在 14 天窗口外
            self.assertIn("rust/cadpeek_rs/src/lib.rs", gs.commit_heat(root, 90, head["commit_time"]))


class TestJscpd(unittest.TestCase):
    REPORT = {
        "statistics": {"total": {"duplicatedLines": 70, "percentage": 0.11}},
        "duplicates": [
            {"format": "rust", "lines": 20, "tokens": 130,
             "firstFile": {"name": "./rust/b.rs", "start": 5, "end": 24},
             "secondFile": {"name": "rust/a.rs", "start": 50, "end": 69}},
            {"format": "rust", "lines": 30, "tokens": 200,
             "firstFile": {"name": "/ROOT/rust/c.rs", "startLoc": {"line": 1}, "endLoc": {"line": 30}},
             "secondFile": {"name": "/ROOT/rust/c.rs", "startLoc": {"line": 100}, "endLoc": {"line": 129}}},
            {"format": "rust", "lines": 20, "tokens": 130,
             "firstFile": {"name": "rust/a.rs", "start": 1, "end": 20},
             "secondFile": {"name": "rust/d.rs", "start": 1, "end": 20}},
        ],
    }

    def test_parse_normalizes_and_sorts_deterministically(self) -> None:
        report = json.loads(json.dumps(self.REPORT).replace("/ROOT", str(Path("/tmp/repo").resolve())))
        out = gs.parse_jscpd_report(report, Path("/tmp/repo"))
        self.assertEqual(out["status"], "ok")
        self.assertEqual(out["clone_count"], 3)
        self.assertEqual(out["percentage"], 0.11)
        got = [(d["lines"], d["a"]["path"], d["a"]["start"], d["b"]["path"], d["b"]["start"]) for d in out["top"]]
        self.assertEqual(got, [(30, "rust/c.rs", 1, "rust/c.rs", 100), (20, "rust/a.rs", 1, "rust/d.rs", 1),
                               (20, "rust/a.rs", 50, "rust/b.rs", 5)])
        shuffled = dict(report, duplicates=list(reversed(report["duplicates"])))
        self.assertEqual(gs.parse_jscpd_report(shuffled, Path("/tmp/repo")), out)

    def test_missing_tool_is_structured_skip(self) -> None:
        with mock.patch.object(gs.shutil, "which", return_value=None):
            out = gs.run_jscpd(REPO, "auto", None, 5)
        self.assertEqual(out, {"status": "skipped", "reason": "jscpd not found on PATH", "clone_count": 0, "top": []})

    def test_off_broken_report_and_failing_binary_are_skips(self) -> None:
        self.assertEqual(gs.run_jscpd(REPO, "off", None, 5)["status"], "skipped")
        with tempfile.TemporaryDirectory() as td:
            bad = Path(td) / "r.json"
            bad.write_text("{not json", encoding="utf-8")
            self.assertIn("unreadable", gs.run_jscpd(REPO, "auto", str(bad), 5)["reason"])
            self.assertIn("unreadable", gs.run_jscpd(REPO, "auto", str(Path(td) / "missing.json"), 5)["reason"])
            fake = Path(td) / "jscpd"
            fake.write_text("#!/bin/sh\nexit 3\n", encoding="utf-8")
            fake.chmod(0o755)
            with mock.patch.object(gs.shutil, "which", return_value=str(fake)):
                out = gs.run_jscpd(Path(td), "auto", None, 5)
        self.assertEqual(out["status"], "skipped")
        self.assertIn("no report", out["reason"])

    def test_report_ingest(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            p = Path(td) / "r.json"
            p.write_text(json.dumps(self.REPORT), encoding="utf-8")
            self.assertEqual(gs.run_jscpd(REPO, "off", str(p), 2)["clone_count"], 3)
            self.assertEqual(len(gs.run_jscpd(REPO, "off", str(p), 2)["top"]), 2)


class TestSemanticClusters(unittest.TestCase):
    def test_tokens_drop_stop_words_digits_and_split_camel(self) -> None:
        self.assertEqual(gs.name_tokens("get_block_child_layer_effect_for_2"), {"block", "child", "layer", "effect"})
        self.assertEqual(gs.name_tokens("isBlockShown"), {"block", "shown"})

    def test_thresholds(self) -> None:
        a, b, c = (gs.name_tokens(n) for n in ("block_child_layer_effect", "child_layer_effect", "block_child_shown"))
        self.assertTrue(gs.is_near_duplicate(a, b))      # Jaccard 3/4
        self.assertTrue(gs.is_near_duplicate(a, c))      # 共享 2 个，覆盖较短名字 2/3
        self.assertFalse(gs.is_near_duplicate(b, c))     # 只共享 child
        self.assertFalse(gs.is_near_duplicate(gs.name_tokens("parse_layer_name"), gs.name_tokens("layer_color_table")))

    def test_block_child_helpers_cluster_together(self) -> None:
        fns = [
            _fn("block_child_layer_effect", "rust/cadpeek_rs/src/drawing/session.rs", 3, 30),
            _fn("child_layer_effect", "rust/cadpeek_rs/src/drawing/xref_overlay.rs", 10, 25),
            _fn("block_child_shown", "rust/crates/cad-scene-ir/src/geometry_core.rs", 1636, 20),
            _fn("unrelated_area_sum", "rust/crates/cad-scene-ir/src/area.rs", 1, 5),
            _fn("render_sheet_grid", "rust/cadpeek_rs/src/render.rs", 1, 5),
        ]
        clusters = gs.cluster_near_duplicates(fns, giant_files=set())
        self.assertEqual(len(clusters), 1)
        c = clusters[0]
        self.assertEqual({m["name"] for m in c["members"]},
                         {"block_child_layer_effect", "child_layer_effect", "block_child_shown"})
        self.assertEqual(c["hub"]["name"], "block_child_layer_effect")
        self.assertTrue(c["cross_file"])
        self.assertEqual(c["est_removable_loc"], 25 + 20)
        self.assertIn("rust/crates/cad-scene-ir/src/geometry_core.rs:1636", [m["evidence"] for m in c["members"]])

    def test_same_file_pairs_only_in_giant_files(self) -> None:
        fns = [_fn("block_child_layer_effect", "rust/x/src/big.rs", 1), _fn("child_layer_effect", "rust/x/src/big.rs", 50)]
        self.assertEqual(gs.cluster_near_duplicates(fns, giant_files=set()), [])
        self.assertEqual(len(gs.cluster_near_duplicates(fns, giant_files={"rust/x/src/big.rs"})), 1)
        same_name = [_fn("fmt_layer_row", "rust/x/src/big.rs", 1), _fn("fmt_layer_row", "rust/x/src/big.rs", 90)]
        self.assertEqual(gs.cluster_near_duplicates(same_name, giant_files={"rust/x/src/big.rs"}), [])

    def test_sharing_only_common_tokens_is_not_an_edge(self) -> None:
        fns = [_fn(f"parse_entity_{i}_kind{i}", f"rust/x/src/f{i}.rs") for i in range(30)]
        fns += [_fn("parse_entity_alpha", "rust/x/src/a.rs"), _fn("parse_entity_beta", "rust/x/src/b.rs")]
        self.assertEqual(gs.cluster_near_duplicates(fns, giant_files=set()), [])

    def test_star_clustering_does_not_chain(self) -> None:
        # a-b 与 b-c 相似，但 a 与 c 不相似：中心 b 把两者收进同一簇，而 d-e 的链不会被拼进来。
        fns = [
            _fn("alpha_beta_gamma", "rust/x/src/1.rs"), _fn("beta_gamma_delta", "rust/x/src/2.rs"),
            _fn("gamma_delta_eps", "rust/x/src/3.rs"), _fn("delta_eps_zeta", "rust/x/src/4.rs"),
            _fn("eps_zeta_eta", "rust/x/src/5.rs"),
        ]
        clusters = gs.cluster_near_duplicates(fns, giant_files=set())
        for c in clusters:
            hub = set(c["hub"]["tokens"])
            for m in c["members"]:
                self.assertGreaterEqual(len(hub & set(m["tokens"])), 2, c)
        self.assertEqual(sum(c["size"] for c in clusters), len({m["evidence"] for c in clusters for m in c["members"]}))


def _good_candidate() -> dict:
    return {
        "title": "合并近重复 helper：block_child_layer_effect / child_layer_effect",
        "evidence": ["rust/cadpeek_rs/src/drawing/session.rs:133", "rust/crates/cad-scene-ir/src/geometry_core.rs:1636-1660"],
        "est_net_deleted_lines": -42,
        "behavior_invariant_check": "inspect/render JSON 哈希在 tests/fixtures 全量样本上逐字节相等",
        "regression_test_commands": ["cargo test --manifest-path rust/cadpeek_rs/Cargo.toml --lib layer"],
    }


class TestCandidateSchema(unittest.TestCase):
    def test_good_candidate_passes(self) -> None:
        self.assertEqual(gs.validate_candidate(_good_candidate(), allow_placeholders=False), [])

    def test_each_required_field_is_enforced(self) -> None:
        for key in gs.REQUIRED_CANDIDATE_FIELDS:
            cand = _good_candidate()
            del cand[key]
            self.assertIn(f"missing required field: {key}", gs.validate_candidate(cand))

    def test_net_lines_must_be_non_positive_int(self) -> None:
        for bad in (1, 250, True, 1.5, "-3"):
            errs = gs.validate_candidate(dict(_good_candidate(), est_net_deleted_lines=bad))
            self.assertTrue(errs, bad)
        self.assertEqual(gs.validate_candidate(dict(_good_candidate(), est_net_deleted_lines=0)), [])

    def test_evidence_must_be_exact_file_line(self) -> None:
        for bad in (["rust/a.rs"], ["rust/a.rs:0"], ["see normalize.rs"], [], "rust/a.rs:1"):
            self.assertTrue(gs.validate_candidate(dict(_good_candidate(), evidence=bad)), bad)

    def test_regression_commands_must_be_non_empty_strings(self) -> None:
        for bad in ([], [""], "cargo test", [1]):
            self.assertTrue(gs.validate_candidate(dict(_good_candidate(), regression_test_commands=bad)), bad)

    def test_bloat_approaches_are_forbidden(self) -> None:
        for plan in ("introduce a new trait LayerEffect", "build a visibility framework",
                     "generalize all helpers", "新增抽象层统一可见性", "用泛化的 visitor"):
            errs = gs.validate_candidate(dict(_good_candidate(), plan=plan))
            self.assertTrue(any("forbidden bloat" in e for e in errs), plan)

    def test_placeholder_invariant_rejected_in_strict_mode(self) -> None:
        cand = dict(_good_candidate(), behavior_invariant_check=gs.INVARIANT_TEMPLATE)
        self.assertEqual(gs.validate_candidate(cand), [])
        self.assertTrue(gs.validate_candidate(cand, allow_placeholders=False))

    def test_build_candidates_caps_at_three_and_validates(self) -> None:
        clusters = [
            {"est_removable_loc": n, "score": float(n), "files": [f"rust/x/src/{n}.rs", "rust/y/src/y.rs"],
             "members": [{"name": f"alpha_{n}_beta", "evidence": f"rust/x/src/{n}.rs:{n}"},
                         {"name": f"alpha_beta_{n}", "evidence": "rust/y/src/y.rs:7"}]}
            for n in (5, 40, 0, 12, 30)
        ]
        clones = {"top": [{"lines": 25, "tokens": 150, "a": {"path": "rust/a.rs", "start": 1, "end": 25},
                           "b": {"path": "rust/b.rs", "start": 3, "end": 27}}]}
        cands = gs.build_candidates(clusters, clones, [{"path": "rust/a.rs", "score": 10}], [])
        self.assertEqual(len(cands), gs.MAX_CANDIDATES)
        self.assertEqual([c["rank"] for c in cands], [1, 2, 3])
        self.assertEqual(cands[0]["source"], "exact_clone")  # 触达热点文件的候选优先
        for c in cands:
            self.assertEqual(gs.validate_candidate(c), [])
            self.assertLessEqual(c["est_net_deleted_lines"], 0)
            for key in gs.REQUIRED_CANDIDATE_FIELDS:
                self.assertIn(key, c)
            self.assertIn("trait", c["forbidden"])


class TestRegressionCommands(unittest.TestCase):
    def test_prefers_real_tests_that_reference_members(self) -> None:
        tests = [
            gs.TestFn("block_child_shown_follows_inheritance", "rust/crates/cad-scene-ir/src/geometry_core.rs", 9,
                      frozenset({"block_child_shown", "assert"})),
            gs.TestFn("nested_off_layers_keep_children", "rust/cadpeek_rs/tests/cli_layers.rs", 2,
                      frozenset({"child_layer_effect"})),
            gs.TestFn("noise", "rust/cadpeek_rs/src/a.rs", 1, frozenset({"other"})),
        ]
        cmds = gs.regression_commands(tests, [("block_child_shown", "rust/crates/cad-scene-ir/src/geometry_core.rs"),
                                              ("child_layer_effect", "rust/cadpeek_rs/src/drawing/xref_overlay.rs")])
        self.assertIn("cargo test --manifest-path rust/crates/cad-scene-ir/Cargo.toml --lib "
                      "block_child_shown_follows_inheritance", cmds)
        self.assertIn("cargo test --manifest-path rust/cadpeek_rs/Cargo.toml --no-default-features --features cli "
                      "--test cli_layers nested_off_layers_keep_children", cmds)
        self.assertFalse(any("noise" in c for c in cmds))
        self.assertEqual(cmds[-1], "python3 scripts/ci/verify_architecture_gates.py --phase p2")

    def test_module_filter_fallback(self) -> None:
        cmds = gs.regression_commands([], [("x", "rust/cadpeek_rs/src/rich_ir/normalize.rs"),
                                           ("y", "rust/plugins/domains/aec_rooms.rs")])
        self.assertEqual(cmds, [
            "cargo test --manifest-path rust/cadpeek_rs/Cargo.toml --no-default-features --features cli "
            "--lib rich_ir::normalize::",
            "python3 scripts/ci/verify_architecture_gates.py --phase p2",
        ])
        only_plugin = gs.regression_commands([], [("y", "rust/plugins/domains/aec_rooms.rs")])
        self.assertEqual(only_plugin[0], "cargo test --manifest-path rust/cadpeek_rs/Cargo.toml "
                                         "--no-default-features --features cli --lib")
        several = gs.regression_commands([], [(f"f{i}", f"rust/crates/c/src/m{i}.rs") for i in range(9)])
        self.assertEqual(len(several), gs.MAX_TEST_CMDS + 2 + 1)
        self.assertEqual(gs.module_filter("rust/crates/cad-kernel/src/lib.rs"), None)
        self.assertEqual(gs.module_filter("rust/crates/c/src/scene_ir/mod.rs"), "scene_ir")
        self.assertEqual(gs.module_filter("rust/cadpeek_rs/src/bin/cadpeek_rs.rs"), None)


class TestEndToEnd(unittest.TestCase):
    def test_scan_is_deterministic_read_only_and_schema_valid(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td) / "repo"
            root.mkdir()
            _fixture_repo(root)
            before = _git(root, "status", "--porcelain", "--untracked-files=all")
            with mock.patch.object(gs.shutil, "which", return_value=None):
                r1 = gs.scan(root, giant_loc=3)
                r2 = gs.scan(root, giant_loc=3)
            self.assertEqual(gs.to_json(r1), gs.to_json(r2))
            self.assertEqual(_git(root, "status", "--porcelain", "--untracked-files=all"), before)
            data = json.loads(gs.to_json(r1))
            self.assertEqual(list(data), sorted(data))
            self.assertTrue(data["read_only"])
            self.assertEqual(data["signal_b_exact_clones"]["status"], "skipped")
            self.assertEqual(data["signal_a_hotspots"][0]["path"], "rust/cadpeek_rs/src/drawing/session.rs")
            names = [{m["name"] for m in c["members"]} for c in data["signal_c_semantic_clusters"]]
            self.assertIn({"block_child_layer_effect", "child_layer_effect", "block_child_shown"}, names)
            self.assertNotIn("block_child_layer_effect_in_test_only", json.dumps(data))
            self.assertTrue(data["top_candidates"])
            for c in data["top_candidates"]:
                self.assertEqual(gs.validate_candidate(c), [])
            self.assertTrue(any("nested_off_layers_keep_children" in cmd
                                for c in data["top_candidates"] for cmd in c["regression_test_commands"]))

    def test_main_writes_outputs_and_appends_summary(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td) / "repo"
            root.mkdir()
            _fixture_repo(root)
            out = Path(td) / "out"
            out.mkdir()
            summary = out / "summary.md"
            summary.write_text("# existing\n", encoding="utf-8")
            argv = ["--repo", str(root), "--jscpd", "off", "--giant-loc", "3", "--json-out", str(out / "gc.json"),
                    "--md-out", str(out / "gc.md"), "--summary-out", str(summary)]
            self.assertEqual(gs.main(argv), 0)
            md = (out / "gc.md").read_text(encoding="utf-8")
            for needle in ("## Signal A", "## Signal B", "## Signal C", "## Top-3 GC Candidates",
                           "**evidence**", "**est_net_deleted_lines**", "**behavior_invariant_check**",
                           "**regression_test_commands**", "_skipped: jscpd disabled (--jscpd off)_"):
                self.assertIn(needle, md)
            s = summary.read_text(encoding="utf-8")
            self.assertTrue(s.startswith("# existing\n## Top-3 GC Candidates"))
            first = (out / "gc.json").read_bytes()
            self.assertEqual(gs.main(argv), 0)
            self.assertEqual((out / "gc.json").read_bytes(), first)

    def test_main_prints_markdown_without_outputs_and_rejects_bad_args(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            _fixture_repo(root)
            buf = io.StringIO()
            with contextlib.redirect_stdout(buf):
                self.assertEqual(gs.main(["--repo", str(root), "--jscpd", "off"]), 0)
            self.assertIn("# Architecture GC Scan", buf.getvalue())
            with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
                gs.main(["--repo", str(root), "--days", "0"])


WORKFLOW = REPO / ".github" / "workflows" / "gc-audit.yml"


class TestGcAuditWorkflow(unittest.TestCase):
    def setUp(self) -> None:
        try:
            import yaml
        except ImportError:  # pragma: no cover - CI 的 pytest 环境装有 PyYAML
            self.skipTest("PyYAML not installed")
        self.raw = WORKFLOW.read_text(encoding="utf-8")
        self.data = yaml.safe_load(self.raw)

    def test_triggers_and_read_only_permissions(self) -> None:
        on = self.data.get("on", self.data.get(True))
        self.assertIn("schedule", on)
        self.assertIn("workflow_dispatch", on)
        self.assertEqual(self.data["permissions"], {"contents": "read"})
        for job in self.data["jobs"].values():
            self.assertEqual(job.get("permissions"), {"contents": "read"})

    def test_every_action_is_pinned_to_a_full_sha_with_tag_comment(self) -> None:
        uses = re.findall(r"uses:\s*(\S+)([^\n]*)", self.raw)
        self.assertTrue(uses)
        for ref, comment in uses:
            self.assertRegex(ref, r"^[\w.-]+/[\w.-]+@[0-9a-f]{40}$")
            self.assertRegex(comment, r"#\s*v\d+\.\d+\.\d+")

    def test_never_edits_commits_or_pushes(self) -> None:
        runs = "\n".join(st.get("run", "") for job in self.data["jobs"].values() for st in job["steps"])
        for forbidden in ("git commit", "git push", "git add", "create-pull-request", "gh pr", "sed -i"):
            self.assertNotIn(forbidden, runs + self.raw.split("jobs:", 1)[1])
        self.assertIn("scripts/audit/gc_scan.py", runs)
        self.assertIn("GITHUB_STEP_SUMMARY", runs)
        checkout = next(st for st in self.data["jobs"]["gc-audit"]["steps"] if "checkout" in st.get("uses", ""))
        self.assertEqual(checkout["with"]["fetch-depth"], 0)
        self.assertFalse(checkout["with"]["persist-credentials"])


if __name__ == "__main__":
    unittest.main()

"""scripts/ci/install_ci_deps.py 的复现与回归测试（#915）。

覆盖三组验收场景：正常安装、模拟停顿（含嵌套子进程）、可选包缺失；并校验工作流
的步骤级超时、方案选择与缓存键与脚本保持一致。只依赖标准库，可用
``python3 -m unittest tests/test_ci_install_deps.py`` 直接运行。
"""

from __future__ import annotations

import io
import json
import math
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest import mock

REPO = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(REPO / "scripts" / "ci"))
import install_ci_deps as deps  # noqa: E402

PY = sys.executable
POSIX = os.name == "posix"


def _log() -> tuple[deps.Log, io.StringIO]:
    buf = io.StringIO()
    return deps.Log(stream=buf, annotations=True), buf


def _py(code: str) -> tuple[str, ...]:
    return (PY, "-c", code)


def _pid_alive(pid: int) -> bool:
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    # 已退出但尚未被回收的僵尸进程视为已终止。
    try:
        with open(f"/proc/{pid}/stat", encoding="utf-8") as fh:
            return fh.read().rsplit(")", 1)[1].split()[0] != "Z"
    except OSError:
        return True


def _wait_for_file(path: Path, timeout_s: float = 10.0) -> str:
    end = time.monotonic() + timeout_s
    while time.monotonic() < end:
        if path.exists() and path.read_text(encoding="utf-8").strip():
            return path.read_text(encoding="utf-8").strip()
        time.sleep(0.05)
    raise AssertionError(f"{path} 未在 {timeout_s}s 内写出")


FAST = dict(heartbeat_s=30.0, grace_s=2.0, backoff_s=0.0, min_attempt_s=0.2)


@unittest.skipUnless(POSIX, "阶段运行器依赖 POSIX 进程组，仅在 Linux runner 上使用")
class PlanExecutionTests(unittest.TestCase):
    # ---- 正常安装 --------------------------------------------------------
    def test_normal_plan_records_start_end_duration_and_exit_code_per_phase(self) -> None:
        log, buf = _log()
        phases = [
            deps.Phase(name="first", argv=_py("print('hello-915')"), timeout_s=30),
            deps.Phase(name="second", argv=_py("print('world-915')"), timeout_s=30),
        ]
        report = deps.run_plan("unit", phases, log, budget_s=60, **FAST)
        self.assertTrue(report.ok)
        self.assertEqual([p.status for p in report.phases], [deps.STATUS_OK, deps.STATUS_OK])
        text = buf.getvalue()
        for p in report.phases:
            self.assertEqual(len(p.attempts), 1)
            self.assertEqual(p.exit_code, 0)
            a = p.attempts[0]
            self.assertRegex(a.started_at, r"^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ$")
            self.assertRegex(a.ended_at, r"^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ$")
            self.assertGreaterEqual(a.duration_s, 0.0)
            self.assertIn(f"▶ 阶段 {p.name}", text)
            self.assertIn(f"■ 阶段 {p.name} 第 1/1 次尝试结束：ok", text)
        self.assertIn("hello-915", text)  # 子命令输出实时透传
        self.assertNotIn("::error", text)
        self.assertNotIn("::warning", text)

    # ---- 模拟停顿 --------------------------------------------------------
    def test_stall_times_out_with_process_snapshot_retries_then_blocks_later_phases(self) -> None:
        log, buf = _log()
        phases = [
            deps.Phase(name="stall", argv=_py("import time; print('begin', flush=True); time.sleep(120)"),
                       timeout_s=1.5, retries=1),
            deps.Phase(name="after", argv=_py("print('must-not-run')"), timeout_s=30),
        ]
        t0 = time.monotonic()
        report = deps.run_plan("unit", phases, log, budget_s=120, **FAST)
        elapsed = time.monotonic() - t0
        self.assertLess(elapsed, 20.0, "停顿必须被阶段超时终止，而不是等子命令自己结束")
        self.assertFalse(report.ok)
        stall, after = report.phases
        self.assertEqual(stall.status, deps.STATUS_TIMEOUT)
        self.assertEqual([a.status for a in stall.attempts], [deps.STATUS_TIMEOUT, deps.STATUS_TIMEOUT])
        first = stall.attempts[0]
        # 首次失败证据被保留：进程树快照 + 末尾输出。
        self.assertIsNotNone(first.process_snapshot)
        self.assertIn("time.sleep(120)", first.process_snapshot or "")
        self.assertIn("begin", first.output_tail)
        self.assertEqual(after.status, deps.STATUS_SKIPPED)
        self.assertEqual(after.attempts, [])
        text = buf.getvalue()
        self.assertNotIn("must-not-run", text)
        self.assertIn("::warning title=CI 依赖阶段 stall 第 1 次尝试失败", text)
        self.assertIn("::error title=必需依赖阶段 stall 失败", text)
        self.assertIn("--only stall", text, "失败信息必须给出单独重跑该阶段的命令")
        self.assertEqual([p.name for p in report.failed_required], ["stall"])

    def test_silent_phase_emits_heartbeat_naming_phase_and_silence(self) -> None:
        log, buf = _log()
        phase = deps.Phase(name="quiet", argv=_py("import time; time.sleep(1.2)"), timeout_s=30)
        report = deps.run_plan("unit", [phase], log, budget_s=60,
                               heartbeat_s=0.3, grace_s=2.0, backoff_s=0.0, min_attempt_s=0.2)
        self.assertTrue(report.ok)
        beats = [ln for ln in buf.getvalue().splitlines() if "阶段 quiet 仍在运行" in ln]
        self.assertGreaterEqual(len(beats), 2, buf.getvalue())
        self.assertIn("距上次输出", beats[-1])

    def test_nested_grandchild_in_stalled_phase_is_captured_and_killed(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            pid_file = Path(td) / "grandchild.pid"
            code = (
                "import subprocess, sys, time\n"
                f"p = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(120)'])\n"
                f"open({str(pid_file)!r}, 'w').write(str(p.pid))\n"
                "time.sleep(120)\n"
            )
            log, _ = _log()
            phase = deps.Phase(name="nested", argv=_py(code), timeout_s=2.0)
            report = deps.run_plan("unit", [phase], log, budget_s=60, **FAST)
            grandchild = int(_wait_for_file(pid_file))
            attempt = report.phases[0].attempts[0]
            self.assertEqual(attempt.status, deps.STATUS_TIMEOUT)
            self.assertIn(str(grandchild), attempt.process_snapshot or "")
            deadline = time.monotonic() + 5
            while _pid_alive(grandchild) and time.monotonic() < deadline:
                time.sleep(0.05)
            self.assertFalse(_pid_alive(grandchild), "超时后孙进程必须一并终止")

    def test_background_grandchild_holding_pipe_does_not_hang_successful_phase(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            pid_file = Path(td) / "bg.pid"
            code = (
                "import subprocess, sys\n"
                "p = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(60)'], start_new_session=True)\n"
                f"open({str(pid_file)!r}, 'w').write(str(p.pid))\n"
                "print('parent-done', flush=True)\n"
            )
            log, _ = _log()
            t0 = time.monotonic()
            report = deps.run_plan("unit", [deps.Phase(name="bg", argv=_py(code), timeout_s=30)], log,
                                   budget_s=60, heartbeat_s=30.0, grace_s=1.0, backoff_s=0.0, min_attempt_s=0.2)
            elapsed = time.monotonic() - t0
            bg = int(_wait_for_file(pid_file))
            try:
                os.kill(bg, signal.SIGKILL)
            except ProcessLookupError:
                pass
            self.assertTrue(report.ok)
            self.assertLess(elapsed, 10.0, "后台进程持有管道时读线程不得无限阻塞")

    # ---- 重试与证据保留 ---------------------------------------------------
    def test_flaky_phase_succeeds_on_retry_and_keeps_first_failure_evidence(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            marker = Path(td) / "seen"
            code = (
                "import pathlib, sys\n"
                f"m = pathlib.Path({str(marker)!r})\n"
                "if not m.exists():\n"
                "    m.write_text('1'); print('first failure 915', flush=True); sys.exit(100)\n"
                "print('second ok')\n"
            )
            log, buf = _log()
            report = deps.run_plan("unit", [deps.Phase(name="flaky", argv=_py(code), timeout_s=30, retries=2)],
                                   log, budget_s=60, **FAST)
        phase = report.phases[0]
        self.assertTrue(report.ok)
        self.assertEqual(phase.status, deps.STATUS_OK)
        self.assertEqual([a.status for a in phase.attempts], [deps.STATUS_FAILED, deps.STATUS_OK])
        self.assertEqual(phase.attempts[0].exit_code, 100)
        self.assertIn("first failure 915", phase.attempts[0].output_tail)
        self.assertEqual(phase.attempts[1].output_tail, [], "成功尝试不必保存输出")
        self.assertIn("::warning", buf.getvalue())
        self.assertNotIn("::error", buf.getvalue())

    def test_before_retry_hook_runs_only_between_attempts(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            hook_log = Path(td) / "hook"
            hook = _py(f"open({str(hook_log)!r}, 'a').write('x')")
            log, _ = _log()
            report = deps.run_plan(
                "unit",
                [deps.Phase(name="fails", argv=_py("raise SystemExit(2)"), timeout_s=30, retries=2, before_retry=hook)],
                log, budget_s=60, **FAST,
            )
            self.assertEqual(report.phases[0].status, deps.STATUS_FAILED)
            self.assertEqual(len(report.phases[0].attempts), 3)
            self.assertEqual(hook_log.read_text(encoding="utf-8"), "xx")

    # ---- 可选包缺失 -------------------------------------------------------
    def test_optional_failure_degrades_with_named_checks_and_does_not_block(self) -> None:
        log, buf = _log()
        phases = [
            deps.Phase(name="opt", argv=_py("raise SystemExit(100)"), required=False, timeout_s=30,
                       degrades=("dwgread 结构比对跳过", "LibreDWG 裁判不参与")),
            deps.Phase(name="req", argv=_py("print('still-runs')"), timeout_s=30),
        ]
        report = deps.run_plan("unit", phases, log, budget_s=60, **FAST)
        self.assertTrue(report.ok, "可选依赖缺失不得让必需流程失败")
        opt, req = report.phases
        self.assertEqual(opt.status, deps.STATUS_DEGRADED)
        self.assertEqual(opt.degrades, ["dwgread 结构比对跳过", "LibreDWG 裁判不参与"])
        self.assertEqual(req.status, deps.STATUS_OK)
        text = buf.getvalue()
        self.assertIn("::warning title=可选依赖阶段 opt 未成功，相关检查降级", text)
        self.assertIn("dwgread 结构比对跳过；LibreDWG 裁判不参与", text)
        self.assertIn("still-runs", text)

    def test_optional_install_ok_but_command_missing_is_still_degraded(self) -> None:
        log, _ = _log()
        phase = deps.Phase(
            name="opt", argv=_py("pass"), required=False, timeout_s=30,
            verify=lambda: deps.commands_missing(["definitely-not-a-command-915"]),
            degrades=("检查 X 降级",),
        )
        report = deps.run_plan("unit", [phase], log, budget_s=60, **FAST)
        self.assertTrue(report.ok)
        p = report.phases[0]
        self.assertEqual(p.status, deps.STATUS_DEGRADED)
        self.assertEqual(p.attempts[0].status, deps.STATUS_VERIFY_FAILED)
        self.assertEqual(p.attempts[0].missing, ["definitely-not-a-command-915"])

    def test_required_verify_failure_and_missing_binary_fail_explicitly(self) -> None:
        log, buf = _log()
        report = deps.run_plan(
            "unit",
            [deps.Phase(name="verify", argv=_py("pass"), timeout_s=30, verify=lambda: ["pkg-x"])],
            log, budget_s=60, **FAST,
        )
        self.assertFalse(report.ok)
        self.assertEqual(report.phases[0].status, deps.STATUS_VERIFY_FAILED)
        self.assertIn("pkg-x", buf.getvalue())

        log, _ = _log()
        report = deps.run_plan(
            "unit",
            [deps.Phase(name="nobin", argv=("/nonexistent/915/binary",), timeout_s=30)],
            log, budget_s=60, **FAST,
        )
        self.assertFalse(report.ok)
        self.assertEqual(report.phases[0].status, deps.STATUS_ERROR)
        self.assertEqual(report.phases[0].exit_code, 127)

    def test_stdin_is_closed_so_prompts_fail_instead_of_waiting(self) -> None:
        log, _ = _log()
        report = deps.run_plan(
            "unit", [deps.Phase(name="prompt", argv=_py("input('password: ')"), timeout_s=30)],
            log, budget_s=60, **FAST,
        )
        self.assertEqual(report.phases[0].status, deps.STATUS_FAILED)
        self.assertLess(report.phases[0].duration_s, 10.0)

    # ---- 预算（极小/极大尺度） -------------------------------------------
    def test_total_budget_caps_each_attempt_and_stops_retries(self) -> None:
        log, _ = _log()
        phases = [
            deps.Phase(name="slow", argv=_py("import time; time.sleep(120)"), timeout_s=1e9, retries=50),
            deps.Phase(name="later", argv=_py("pass"), timeout_s=30),
        ]
        t0 = time.monotonic()
        report = deps.run_plan("unit", phases, log, budget_s=2.0,
                               heartbeat_s=30.0, grace_s=1.0, backoff_s=0.0, min_attempt_s=0.5)
        elapsed = time.monotonic() - t0
        self.assertLess(elapsed, 2.0 + 3 * 1.0 + 5.0)
        slow = report.phases[0]
        self.assertFalse(report.ok)
        self.assertLess(len(slow.attempts), 51, "预算耗尽后不得继续重试")
        self.assertGreaterEqual(len(slow.attempts), 1)
        self.assertTrue(all(a.timeout_s <= 2.0 for a in slow.attempts))
        # 保留最后一次真实尝试的状态（超时），预算耗尽作为附注而不是伪造的尝试。
        self.assertTrue(all(a.status == deps.STATUS_TIMEOUT for a in slow.attempts))
        self.assertEqual(slow.status, deps.STATUS_TIMEOUT)
        self.assertIn("整步预算剩余", slow.note)
        self.assertEqual(report.phases[1].status, deps.STATUS_SKIPPED)

    def test_budget_smaller_than_min_attempt_never_starts_phase(self) -> None:
        log, buf = _log()
        report = deps.run_plan("unit", [deps.Phase(name="never", argv=_py("pass"), timeout_s=30)], log,
                               budget_s=0.1, heartbeat_s=30.0, grace_s=1.0, backoff_s=0.0, min_attempt_s=0.5)
        self.assertFalse(report.ok)
        self.assertEqual(report.phases[0].status, deps.STATUS_BUDGET_EXHAUSTED)
        self.assertEqual(report.phases[0].attempts, [])
        self.assertIn("::error title=必需依赖阶段 never 失败", buf.getvalue())

    def test_huge_timeout_and_budget_complete_instantly(self) -> None:
        log, _ = _log()
        report = deps.run_plan("unit", [deps.Phase(name="instant", argv=("true",), timeout_s=1e12, retries=1000)],
                               log, budget_s=1e12, **FAST)
        self.assertTrue(report.ok)
        self.assertEqual(len(report.phases[0].attempts), 1)

    # ---- 报告 ---------------------------------------------------------------
    def test_json_report_and_step_summary_carry_failure_evidence(self) -> None:
        log, _ = _log()
        phases = [
            deps.Phase(name="opt", argv=_py("raise SystemExit(1)"), required=False, timeout_s=30, degrades=("D1",)),
            deps.Phase(name="stall", argv=_py("import time; print('tick', flush=True); time.sleep(60)"), timeout_s=1.0),
        ]
        report = deps.run_plan("unit", phases, log, budget_s=60, **FAST)
        with tempfile.TemporaryDirectory() as td:
            rp, sp = Path(td) / "r" / "report.json", Path(td) / "summary.md"
            deps._write_outputs(report, rp, sp, log)
            data = json.loads(rp.read_text(encoding="utf-8"))
            summary = sp.read_text(encoding="utf-8")
        self.assertFalse(data["ok"])
        self.assertEqual([p["status"] for p in data["phases"]], ["degraded", "timeout"])
        self.assertEqual(data["phases"][0]["exit_code"], 1)
        self.assertIn("process_snapshot", data["phases"][1]["attempts"][0])
        self.assertIn("| `stall` | 必需 | timeout |", summary)
        self.assertIn("- D1", summary)
        self.assertIn("进程树快照", summary)
        self.assertIn("tick", summary)


def _snapshot_row(snapshot: str, pid: int) -> str:
    for line in snapshot.splitlines()[1:]:
        if line.split(None, 1)[0] == str(pid):
            return line
    raise AssertionError(f"快照中没有 pid {pid}：\n{snapshot[:2000]}")


def _procps_ps() -> bool:
    ps = shutil.which("ps")
    if not ps or not sys.platform.startswith("linux"):
        return False
    try:
        out = subprocess.run([ps, "--version"], capture_output=True, text=True, timeout=10, check=False).stdout
    except (OSError, subprocess.SubprocessError):
        return False
    return "procps" in out


PROCPS = _procps_ps()
# 远超任何终端宽度、但低于 procps 内部 128 KiB 行缓冲的“极大”参数长度。
HUGE_ARG = 100_000


@unittest.skipUnless(PROCPS, "进程树快照依赖 Linux procps-ng ps")
class ProcessSnapshotWidthTests(unittest.TestCase):
    """回归 #916：CI 中 COLUMNS/终端宽度让 ps 把 ARGS 截在约 80 列，快照丢掉了停顿命令本身。"""

    def _spawn(self, *extra: str) -> subprocess.Popen:
        proc = subprocess.Popen([PY, "-c", "import time; time.sleep(60)", *extra])
        self.addCleanup(lambda: (proc.kill(), proc.wait()))
        return proc

    def test_full_command_line_regardless_of_columns_and_argument_scale(self) -> None:
        marker = "END-OF-ARGV-MARKER"
        for pad in (0, 1, 200, 4096, HUGE_ARG):  # 极小 → 极大参数长度
            proc = self._spawn("x" * pad, marker)
            for columns in (None, "1", "20", "80", "200", "1000000"):  # 未设置/极小/典型/极大宽度
                with self.subTest(pad=pad, columns=columns):
                    env = {k: v for k, v in os.environ.items() if k not in ("COLUMNS", "LINES")}
                    if columns is not None:
                        env["COLUMNS"] = columns
                    with mock.patch.dict(os.environ, env, clear=True):
                        snapshot, pids = deps.process_snapshot(proc.pid)
                    self.assertEqual(pids, [proc.pid])
                    row = _snapshot_row(snapshot, proc.pid)
                    self.assertTrue(row.endswith(marker), row[-200:])
                    self.assertIn("time.sleep(60)", row)
                    self.assertIn("x" * pad + " " + marker, row)

    def test_control_plain_ps_truncates_under_columns_which_snapshot_must_not(self) -> None:
        # 对照组：不带 -ww 的原写法在 COLUMNS=80 下确实截断，证明上一测试能捕获回归。
        proc = self._spawn("y" * 300, "CONTROL-MARKER")
        env = dict(os.environ, COLUMNS="80")
        plain = subprocess.run(["ps", "-e", "-o", "pid=,ppid=,etimes=,stat=,wchan:32=,args="],
                               capture_output=True, text=True, env=env, timeout=10, check=False).stdout
        self.assertNotIn("CONTROL-MARKER", _snapshot_row("HEADER\n" + plain, proc.pid))
        with mock.patch.dict(os.environ, {"COLUMNS": "80"}):
            snapshot, _ = deps.process_snapshot(proc.pid)
        self.assertIn("CONTROL-MARKER", _snapshot_row(snapshot, proc.pid))

    def test_snapshot_command_is_width_independent_and_non_interactive(self) -> None:
        argv = deps.PS_SNAPSHOT_ARGV
        self.assertEqual(argv[0], "ps")
        self.assertIn("-ww", argv)
        self.assertTrue(argv[-1].endswith("args="), "ARGS 必须是最后一列，长命令行才不会挤压其他列")
        with mock.patch.dict(os.environ, {"COLUMNS": "1", "LINES": "1"}):
            env = deps._aux_env()
        self.assertNotIn("COLUMNS", env)
        self.assertNotIn("LINES", env)
        self.assertIn("PATH", env)

    def test_nested_long_command_lines_survive_stall_snapshot_under_narrow_columns(self) -> None:
        # 嵌套：阶段进程 → 子进程，两层都带超长参数，阶段停顿超时后快照须完整保留两层命令行。
        with tempfile.TemporaryDirectory() as td:
            pid_file = Path(td) / "child.pid"
            code = (
                "import subprocess, sys, time\n"
                "p = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(120)', "
                f"'c' * {HUGE_ARG}, 'CHILD-TAIL'])\n"
                f"open({str(pid_file)!r}, 'w').write(str(p.pid))\n"
                "time.sleep(120)\n"
            )
            log, _ = _log()
            phase = deps.Phase(name="nested-long", argv=(*_py(code), "p" * 5000, "PARENT-TAIL"), timeout_s=2.0)
            with mock.patch.dict(os.environ, {"COLUMNS": "80"}):
                report = deps.run_plan("unit", [phase], log, budget_s=60, **FAST)
            child = int(_wait_for_file(pid_file))
            attempt = report.phases[0].attempts[0]
            self.assertEqual(attempt.status, deps.STATUS_TIMEOUT)
            snapshot = attempt.process_snapshot or ""
            self.assertTrue(_snapshot_row(snapshot, child).endswith("CHILD-TAIL"))
            parent_rows = [ln for ln in snapshot.splitlines() if ln.endswith("PARENT-TAIL")]
            self.assertEqual(len(parent_rows), 1, snapshot[:500])
            deadline = time.monotonic() + 5
            while _pid_alive(child) and time.monotonic() < deadline:
                time.sleep(0.05)
            self.assertFalse(_pid_alive(child), "超时后子进程必须一并终止")

    def test_missing_ps_degrades_to_root_pid_only(self) -> None:
        proc = self._spawn()
        with mock.patch.object(deps, "PS_SNAPSHOT_ARGV", ("ps-definitely-not-installed-916", "-ww")):
            snapshot, pids = deps.process_snapshot(proc.pid)
        self.assertEqual(pids, [proc.pid])
        self.assertIn("ps 不可用", snapshot)


def _grow_file_code(path: Path, seconds: float, step_s: float = 0.15) -> str:
    # 不产生任何输出、只让文件持续变大：模拟 apt 在 -q 下静默下载大包。
    return (
        "import time\n"
        f"end = time.monotonic() + {seconds}\n"
        f"with open({str(path)!r}, 'ab', buffering=0) as fh:\n"
        "    while time.monotonic() < end:\n"
        "        fh.write(b'x' * 4096)\n"
        f"        time.sleep({step_s})\n"
    )


def _file_size(path: Path):
    return lambda: path.stat().st_size if path.exists() else None


@unittest.skipUnless(POSIX, "阶段运行器依赖 POSIX 进程组，仅在 Linux runner 上使用")
class StallWindowTests(unittest.TestCase):
    """#4109：区分"慢但在推进"与"真正停顿"。"""

    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="deps-stall-"))
        self.addCleanup(shutil.rmtree, self.tmp, True)

    def test_silent_but_progressing_download_outlives_stall_window(self) -> None:
        log, buf = _log()
        target = self.tmp / "archive.partial"
        phase = deps.Phase(
            name="download", argv=_py(_grow_file_code(target, 2.5)),
            timeout_s=30, stall_timeout_s=0.8, progress=_file_size(target),
        )
        report = deps.run_plan("unit", [phase], log, budget_s=60,
                               heartbeat_s=0.5, grace_s=2.0, backoff_s=0.0, min_attempt_s=0.2)
        self.assertTrue(report.ok, buf.getvalue())
        attempt = report.phases[0].attempts[0]
        self.assertEqual(attempt.status, deps.STATUS_OK)
        self.assertGreater(attempt.duration_s, 0.8 * 2, "静默时长必须远超停顿窗口才构成回归")
        self.assertEqual(attempt.progress, target.stat().st_size)
        beats = [ln for ln in buf.getvalue().splitlines() if "阶段 download 仍在运行" in ln]
        self.assertTrue(beats, buf.getvalue())
        self.assertIn("MB", beats[-1])
        self.assertIn("停顿窗口", beats[-1])

    def test_control_same_silent_download_dies_under_fixed_timeout(self) -> None:
        # 对照：旧行为（只有固定墙钟超时）会把同一个正在推进的下载杀掉。
        log, _ = _log()
        target = self.tmp / "archive.partial"
        phase = deps.Phase(name="download", argv=_py(_grow_file_code(target, 5.0)), timeout_s=0.8)
        report = deps.run_plan("unit", [phase], log, budget_s=60, **FAST)
        self.assertEqual(report.phases[0].status, deps.STATUS_TIMEOUT)

    def test_no_output_and_no_progress_is_killed_at_stall_window_not_hard_timeout(self) -> None:
        log, buf = _log()
        target = self.tmp / "archive.partial"
        target.write_bytes(b"x" * 10)
        phase = deps.Phase(
            name="hung", argv=_py("import time; print('Get:1 big.deb', flush=True); time.sleep(120)"),
            timeout_s=60, stall_timeout_s=0.8, progress=_file_size(target),
        )
        t0 = time.monotonic()
        report = deps.run_plan("unit", [phase], log, budget_s=120, **FAST)
        self.assertLess(time.monotonic() - t0, 15.0, "真正停顿必须在停顿窗口后终止，而不是等硬上限")
        attempt = report.phases[0].attempts[0]
        self.assertEqual(attempt.status, deps.STATUS_TIMEOUT)
        self.assertIn("判定停顿", attempt.message)
        self.assertIn("time.sleep(120)", attempt.process_snapshot or "")
        self.assertIn("Get:1 big.deb", attempt.output_tail)
        self.assertEqual(attempt.progress, 10)
        self.assertIn("既无输出也无进度", buf.getvalue())

    def test_progress_growth_resets_window_but_hard_timeout_still_caps(self) -> None:
        log, _ = _log()
        target = self.tmp / "archive.partial"
        phase = deps.Phase(
            name="endless", argv=_py(_grow_file_code(target, 120.0)),
            timeout_s=2.0, stall_timeout_s=0.8, progress=_file_size(target),
        )
        t0 = time.monotonic()
        report = deps.run_plan("unit", [phase], log, budget_s=60, **FAST)
        self.assertLess(time.monotonic() - t0, 15.0)
        attempt = report.phases[0].attempts[0]
        self.assertEqual(attempt.status, deps.STATUS_TIMEOUT)
        self.assertNotIn("判定停顿", attempt.message)
        self.assertIn("超过 2s 超时", attempt.message)

    def test_broken_progress_probe_falls_back_to_output_only(self) -> None:
        def boom() -> int:
            raise RuntimeError("probe exploded")

        log, buf = _log()
        chatty = _py("import time\nfor i in range(12):\n    print('tick', i, flush=True); time.sleep(0.15)")
        ok = deps.run_plan("unit", [deps.Phase(name="chatty", argv=chatty, timeout_s=30,
                                               stall_timeout_s=0.8, progress=boom)],
                           log, budget_s=60, heartbeat_s=0.5, grace_s=2.0, backoff_s=0.0, min_attempt_s=0.2)
        self.assertTrue(ok.ok, buf.getvalue())
        self.assertIsNone(ok.phases[0].attempts[0].progress)
        silent = deps.run_plan("unit", [deps.Phase(name="silent", argv=_py("import time; time.sleep(120)"),
                                                   timeout_s=60, stall_timeout_s=0.8, progress=boom)],
                               log, budget_s=120, **FAST)
        self.assertEqual(silent.phases[0].attempts[0].status, deps.STATUS_TIMEOUT)
        self.assertIn("判定停顿", silent.phases[0].attempts[0].message)


class AptArchiveBytesTests(unittest.TestCase):
    def test_prefers_privileged_du_then_falls_back_to_readable_files(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "partial").mkdir()
            (root / "a.deb").write_bytes(b"x" * 100)
            (root / "partial" / "b.deb").write_bytes(b"y" * 23)
            ok = subprocess.CompletedProcess(args=[], returncode=0, stdout=f"4242\t{root}\n", stderr="")
            with mock.patch.object(deps.subprocess, "run", return_value=ok) as run:
                self.assertEqual(deps.apt_archive_bytes(root), 4242)
            argv = run.call_args.args[0]
            self.assertIn("du", argv)
            self.assertEqual(argv[-1], str(root))
            if argv[0] == "sudo":
                self.assertEqual(argv[1], "-n", "进度探测的 sudo 必须非交互")
            self.assertIs(run.call_args.kwargs.get("stdin"), subprocess.DEVNULL)
            denied = subprocess.CompletedProcess(args=[], returncode=1, stdout="", stderr="sudo: a password is required")
            with mock.patch.object(deps.subprocess, "run", return_value=denied):
                self.assertEqual(deps.apt_archive_bytes(root), 123)
            with mock.patch.object(deps.subprocess, "run", side_effect=OSError("no sudo")):
                self.assertEqual(deps.apt_archive_bytes(root), 123)

    def test_missing_directory_is_unavailable_not_zero(self) -> None:
        with mock.patch.object(deps.subprocess, "run", side_effect=OSError("no du")):
            self.assertIsNone(deps.apt_archive_bytes(Path(tempfile.gettempdir()) / "definitely-missing-4109"))


class ValidationTests(unittest.TestCase):
    def test_phase_rejects_degenerate_parameters(self) -> None:
        bad = [
            dict(name="", argv=("true",)),
            dict(name="has space", argv=("true",)),
            dict(name="x", argv=()),
            dict(name="x", argv=("true",), timeout_s=0),
            dict(name="x", argv=("true",), timeout_s=-1),
            dict(name="x", argv=("true",), timeout_s=math.nan),
            dict(name="x", argv=("true",), retries=-1),
            dict(name="x", argv=("true",), required=True, degrades=("y",)),
            dict(name="x", argv=("true",), timeout_s=10, stall_timeout_s=0),
            dict(name="x", argv=("true",), timeout_s=10, stall_timeout_s=-1),
            dict(name="x", argv=("true",), timeout_s=10, stall_timeout_s=math.nan),
            dict(name="x", argv=("true",), timeout_s=10, stall_timeout_s=11),
            dict(name="x", argv=("true",), timeout_s=10, progress=lambda: 0),
        ]
        for kwargs in bad:
            with self.subTest(kwargs=kwargs), self.assertRaises(ValueError):
                deps.Phase(**kwargs)

    def test_plan_rejects_bad_budget_and_duplicate_names(self) -> None:
        log, _ = _log()
        for budget in (0, -5, math.nan):
            with self.subTest(budget=budget), self.assertRaises(ValueError):
                deps.run_plan("unit", [deps.Phase(name="a", argv=("true",))], log, budget_s=budget)
        with self.assertRaises(ValueError):
            deps.run_plan("unit", [deps.Phase(name="a", argv=("true",)), deps.Phase(name="a", argv=("true",))], log)

    def test_annotation_escape_keeps_messages_single_line(self) -> None:
        self.assertEqual(deps._annotation_escape("50%\r\nnext"), "50%25%0D%0Anext")


class ProfileTests(unittest.TestCase):
    def test_every_profile_builds_well_formed_phases(self) -> None:
        for name, profile in deps.PROFILES.items():
            with self.subTest(profile=name):
                phases = deps.build_phases(profile, Path(".venv"), python="python3")
                names = [p.name for p in phases]
                self.assertEqual(len(names), len(set(names)))
                self.assertEqual(names[:3], ["apt-update", "apt-download", "apt-required"])
                self.assertEqual(names[-4:], ["venv", "pip-upgrade", "pip-install", "import-check"])
                for p in phases:
                    self.assertLessEqual(p.timeout_s, deps.TOTAL_BUDGET_S)
                    if p.name.startswith("apt-"):
                        joined = " ".join(p.argv)
                        self.assertNotIn("-qq", p.argv, "apt 必须保留逐行进度")
                        self.assertIn("DPkg::Lock::Timeout=", joined)
                        self.assertIn("Acquire::Retries=", joined)
                        self.assertIn("DEBIAN_FRONTEND=noninteractive", joined)
                        if p.argv[0] == "sudo":
                            self.assertEqual(p.argv[1], "-n", "sudo 必须非交互，避免等待密码")
                    if p.name.startswith("apt-optional-"):
                        self.assertFalse(p.required)
                        self.assertTrue(p.degrades, "可选包必须声明会降级的检查")
                    else:
                        self.assertTrue(p.required, p.name)
                self.assertIn("--progress-bar", next(p for p in phases if p.name == "pip-install").argv)

    def test_required_packages_download_first_with_stall_window_not_fixed_timeout(self) -> None:
        # #4109 回归：61 MB 的 fonts-noto-cjk 在慢镜像上持续下载，却两次撞上 apt-required
        # 的 240s 固定超时。下载必须独立成阶段，按"停顿窗口 + 下载进度"判失败，硬上限
        # 足以覆盖 ~150 kB/s 下载 65 MB，且重试次数允许续传。
        for name, profile in deps.PROFILES.items():
            with self.subTest(profile=name):
                phases = {p.name: p for p in deps.build_phases(profile, Path(".venv"), python="python3")}
                dl, inst = phases["apt-download"], phases["apt-required"]
                self.assertIn("--download-only", dl.argv)
                self.assertNotIn("--download-only", inst.argv)
                self.assertEqual(dl.argv[dl.argv.index("install") + 1:], profile.apt_required)
                self.assertTrue(dl.required)
                self.assertIs(dl.progress, deps.apt_archive_bytes)
                self.assertIsNotNone(dl.stall_timeout_s)
                self.assertLess(dl.stall_timeout_s, dl.timeout_s)
                self.assertGreaterEqual(dl.timeout_s, 65e6 / 150e3)
                self.assertLessEqual(dl.timeout_s, deps.TOTAL_BUDGET_S)
                self.assertGreaterEqual(dl.retries, 1)
                # 停顿窗口必须明显大于 apt 单连接超时，真正的网络停顿先由 apt 自己重试。
                self.assertGreater(dl.stall_timeout_s, 30 * 3)

    def test_profiles_preserve_original_dependency_sets(self) -> None:
        def pip(name: str) -> set[str]:
            return {p.spec for p in deps.PROFILES[name].pip}

        common = {"ezdxf", "pikepdf", "pymupdf", "Pillow", "numpy", "scipy", "shapely>=2"}
        self.assertEqual(pip("pytest-parallel"), common | {"pytest", "pytest-xdist", "networkx>=3", "pyyaml"})
        self.assertEqual(pip("pytest"), common | {"pytest", "networkx>=3", "pyyaml"})
        self.assertEqual(pip("eval"), common | {"pyyaml"})
        self.assertEqual(pip("nightly"), common | {"maturin", "pytest", "networkx>=3"})
        self.assertIn("ghostscript", deps.PROFILES["eval"].apt_required)
        self.assertIn("xvfb", deps.PROFILES["nightly"].apt_required)
        for name in ("eval", "nightly"):
            self.assertEqual([o.package for o in deps.PROFILES[name].apt_optional], ["libredwg-tools"])
        self.assertIn("dwgread", deps.LIBREDWG.commands)

    def test_cli_list_and_unknown_phase(self) -> None:
        out = io.StringIO()
        with redirect_stdout(out):
            self.assertEqual(deps.main(["--profile", "eval", "--list"]), 0)
        self.assertIn("apt-optional-libredwg-tools\t可选", out.getvalue())
        with redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()), self.assertRaises(SystemExit) as cm:
            deps.main(["--profile", "eval", "--only", "no-such-phase", "--list"])
        self.assertEqual(cm.exception.code, 2)


def _jobs(workflow: Path) -> dict[str, list[str]]:
    jobs: dict[str, list[str]] = {}
    current = None
    in_jobs = False
    for line in workflow.read_text(encoding="utf-8").splitlines():
        if line.startswith("jobs:"):
            in_jobs = True
            continue
        if in_jobs and re.match(r"^[A-Za-z]", line):
            in_jobs = False
        m = re.match(r"^  ([A-Za-z0-9_-]+):\s*$", line) if in_jobs else None
        if m:
            current = m.group(1)
            jobs[current] = []
        elif current is not None and in_jobs:
            jobs[current].append(line)
    return jobs


def _steps(job_lines: list[str]) -> list[list[str]]:
    steps: list[list[str]] = []
    for line in job_lines:
        if re.match(r"^      - ", line):
            steps.append([line])
        elif steps:
            steps[-1].append(line)
    return steps


class WorkflowConsistencyTests(unittest.TestCase):
    EXPECTED = {
        ("ci.yml", "python-pytest-parallel"): "pytest-parallel",
        ("ci.yml", "python-pytest-serial"): "pytest",
        ("ci.yml", "python-verify-layers"): "pytest",
        ("ci.yml", "python-eval-gates"): "eval",
        ("nightly.yml", "l4-public-oracle"): "nightly",
    }

    def test_install_steps_use_staged_installer_with_step_timeout_above_budget(self) -> None:
        # 步骤超时必须给脚本留出：整步预算 + 超时终止宽限（TERM 与 KILL 各一次）+ 快照等辅助命令。
        floor_s = deps.TOTAL_BUDGET_S + 2 * deps.KILL_GRACE_S + 2 * deps.AUX_CMD_TIMEOUT_S
        seen = {}
        for wf in ("ci.yml", "nightly.yml"):
            for job, lines in _jobs(REPO / ".github" / "workflows" / wf).items():
                for step in _steps(lines):
                    blob = "\n".join(step)
                    m = re.search(r"scripts/ci/install_ci_deps\.py --profile ([a-z-]+)", blob)
                    if not m:
                        continue
                    seen[(wf, job)] = m.group(1)
                    t = re.search(r"^        timeout-minutes:\s*(\d+)\s*$", blob, re.M)
                    self.assertIsNotNone(t, f"{wf}:{job} 安装步骤缺少步骤级 timeout-minutes")
                    minutes = int(t.group(1))
                    self.assertGreaterEqual(minutes * 60, floor_s, f"{wf}:{job} 步骤超时会抢在脚本之前触发")
                    self.assertLessEqual(minutes * 60, floor_s + 5 * 60, f"{wf}:{job} 步骤超时过宽，停顿发现过慢")
        self.assertEqual(seen, self.EXPECTED)

    def test_no_monolithic_install_commands_remain(self) -> None:
        for wf in ("ci.yml", "nightly.yml"):
            text = (REPO / ".github" / "workflows" / wf).read_text(encoding="utf-8")
            with self.subTest(workflow=wf):
                self.assertNotRegex(text, r"apt-get (-\S+ )*install")
                self.assertNotRegex(text, r"apt-get update")
                self.assertNotIn("libredwg-tools || true", text)
                self.assertNotRegex(text, r"\.venv/bin/pip install --upgrade")

    def test_pip_cache_keys_track_installer(self) -> None:
        for (wf, job) in self.EXPECTED:
            lines = _jobs(REPO / ".github" / "workflows" / wf)[job]
            for line in lines:
                if "key: pip-" in line:
                    with self.subTest(workflow=wf, job=job):
                        self.assertIn("scripts/ci/install_ci_deps.py", line)

    def test_python_changes_keep_pr_artifacts_and_pytest_lane(self) -> None:
        jobs = _jobs(REPO / ".github" / "workflows" / "ci.yml")
        for job in ("rust-cli-ci", "python-wheel-ci"):
            with self.subTest(job=job):
                self.assertIn("needs.changes.outputs.python == 'true'", "\n".join(jobs[job]))
                self.assertIn("github.event.pull_request.draft == false", "\n".join(jobs[job]))
        pytest_if = "\n".join(jobs["python-pytest-parallel"])
        self.assertIn("github.event_name == 'pull_request'", pytest_if)
        self.assertIn("needs.changes.outputs.python == 'true'", pytest_if)
        self.assertIn("github.event.pull_request.draft == false", pytest_if)

    def test_eval_stages_share_one_runner_and_cancelled_runs_do_not_red_fail(self) -> None:
        jobs = _jobs(REPO / ".github" / "workflows" / "ci.yml")
        self.assertIn("python-eval-gates", jobs)
        self.assertNotIn("python-eval-core", jobs)
        self.assertNotIn("python-eval-corpus", jobs)
        workflow = (REPO / ".github" / "workflows" / "ci.yml").read_text(encoding="utf-8")
        self.assertIn("if: ${{ !cancelled() }}", workflow)
        self.assertIn("verify_layers.py --parallel --jobs 2", workflow)


if __name__ == "__main__":
    unittest.main()

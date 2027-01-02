#!/usr/bin/env python3
"""分阶段安装 CI 所需系统包与 Python 依赖，逐阶段记录起止、耗时与退出状态（#915）。

背景：此前各 Linux 作业把 ``apt-get update``、必需系统包、可选 ``libredwg-tools``、
venv 与 pip 串成一条 ``run`` 命令，``apt`` 使用 ``-qq``、可选包错误被 ``|| true``
吞掉、步骤也没有独立超时。一旦某条子命令停顿（网络、镜像、dpkg 锁、交互提示等），
日志里只有一片空白，既分辨不出停在哪一条命令，也只能等作业级超时或人工取消。

本脚本把安装拆成显式阶段，每个阶段：

* 打印开始/结束时间（UTC）、耗时、退出码与第几次尝试；
* 无输出时按固定间隔打印心跳，停顿多久、停在哪个阶段一目了然；
* 有独立超时，超时先抓取该阶段的完整进程树快照（包括 ``sudo`` 下的子进程），
  再按进程组终止，首次失败的证据写入日志、JSON 报告与 Step Summary；
* 大体积下载阶段（``apt-download``）区分"停顿"与"慢但在推进"：以输出或下载字节
  增长作为活动信号，只在超过停顿窗口毫无进展时终止；硬上限更宽，且重试会续传
  ``/var/cache/apt/archives/partial`` 中已下载的部分，而不是从零再来；
* 网络类阶段有限次重试，且所有尝试共享一个整步预算，保证脚本总会先于
  工作流 ``timeout-minutes`` 结束并留下证据；
* 必需阶段失败立即以 ``::error`` 明确报错并以非零退出；可选阶段失败只降级，
  并以 ``::warning`` 列出哪些检查因此降级。

用法::

    python scripts/ci/install_ci_deps.py --profile eval
    python scripts/ci/install_ci_deps.py --profile eval --list
    python scripts/ci/install_ci_deps.py --profile eval --only pip-install import-check

只依赖标准库，可在 venv 创建之前用 ``actions/setup-python`` 的解释器运行。
"""

from __future__ import annotations

import argparse
import collections
import json
import os
import shutil
import signal
import subprocess
import sys
import threading
import time
from dataclasses import asdict, dataclass, field
from pathlib import Path
from typing import Callable, Deque, Dict, List, Mapping, Optional, Sequence, TextIO, Tuple

# ---------------------------------------------------------------------------
# 时间预算
#
# 历史基线：python-eval-core / python-eval-corpus 的安装步骤正常为 26–29 s（#882 为 26 s，#914 同一提交
# 重跑为 29 s），其余 Linux 作业同类步骤同量级。整步预算取 15 分钟，约为正常耗时的
# 30 倍，足够覆盖冷缓存、镜像慢与一次完整重试；而 #914 那次无记录停顿持续了 17 分
# 32 秒，新预算保证在那之前就带着证据失败。工作流 ``timeout-minutes`` 必须严格大于
# 本预算加终止宽限（由 tests/test_ci_install_deps.py 校验），因此超时总由本脚本而非
# Actions 触发，日志与报告不会丢。
# ---------------------------------------------------------------------------
TOTAL_BUDGET_S = 900.0
HEARTBEAT_S = 30.0
# SIGTERM 之后等待进程自行退出的时间，之后升级为 SIGKILL。
KILL_GRACE_S = 10.0
# 剩余预算不足以完成一次有意义的尝试时不再启动新尝试，直接判定预算耗尽。
MIN_ATTEMPT_S = 5.0
# 重试前的退避（第 n 次重试等待 n * RETRY_BACKOFF_S，受剩余预算约束）。
RETRY_BACKOFF_S = 10.0
# 停顿判定阶段探测进度（如下载字节数）的最长间隔；实际取 min(本值, 停顿窗口/4)。
PROGRESS_PROBE_S = 15.0
# apt 下载缓存目录（Dir::Cache::archives 的默认值），含未下载完的 partial/。
APT_ARCHIVES_DIR = Path("/var/cache/apt/archives")
# 失败或超时时随报告保留的末尾输出行数。
TAIL_LINES = 40
# 进程快照、sudo kill 等辅助命令自身的超时。
AUX_CMD_TIMEOUT_S = 10.0
# 进程树快照命令。procps-ng ps(1) 的输出宽度随环境而变：stdout 是终端时取终端列数，
# 设置了 COLUMNS 时按其截断（CI 下即在约 80 列处把 ARGS 截成 "/home/runner/work/"）。
# 快照的价值就在完整命令行，因此按 ps(1) 的规定用 ``-ww``（"Use this option twice for
# unlimited width"）取消宽度限制；ps 只在 procps 内部行缓冲（128 KiB）处才截断。
PS_SNAPSHOT_ARGV: Tuple[str, ...] = ("ps", "-ww", "-e", "-o", "pid=,ppid=,etimes=,stat=,wchan:32=,args=")
# 影响终端尺寸判定的环境变量。``-ww`` 已与之无关，但过小的值（如 COLUMNS=1）仍会让 ps
# 在 stderr 报 "screen size is bogus"，故快照命令不继承它们。
TERMINAL_SIZE_ENV = ("COLUMNS", "LINES")

# apt 官方配置项：
# * Acquire::Retries / Acquire::http(s)::Timeout —— 单个下载的重试次数与连接超时；
# * DPkg::Lock::Timeout —— 等待 dpkg 前端锁（托管 runner 上可能被开机时的
#   unattended-upgrades 持有）的上限，到点明确失败而不是无限等待或立即失败；
# * Dpkg::Use-Pty=0 —— 关闭 dpkg 进度条，日志保持逐行可读。
APT_OPTIONS: Tuple[str, ...] = (
    "-o", "Acquire::Retries=3",
    "-o", "Acquire::http::Timeout=30",
    "-o", "Acquire::https::Timeout=30",
    "-o", "DPkg::Lock::Timeout=60",
    "-o", "Dpkg::Use-Pty=0",
)
# pip：关闭进度条与版本检查；单个 socket 读写 30 s 超时（默认 15 s 在慢镜像下易误判）。
PIP_OPTIONS: Tuple[str, ...] = (
    "--disable-pip-version-check",
    "--progress-bar", "off",
    "--timeout", "30",
)

STATUS_OK = "ok"
STATUS_FAILED = "failed"
STATUS_TIMEOUT = "timeout"
STATUS_ERROR = "error"  # 无法启动（命令不存在等）
STATUS_VERIFY_FAILED = "verify_failed"
STATUS_DEGRADED = "degraded"
STATUS_SKIPPED = "skipped"
STATUS_BUDGET_EXHAUSTED = "budget_exhausted"

PHASE_SUCCESS = frozenset({STATUS_OK})


# ---------------------------------------------------------------------------
# 数据模型
# ---------------------------------------------------------------------------
@dataclass(frozen=True)
class Phase:
    """一个可独立计时、超时、重试与验证的安装阶段。"""

    name: str
    argv: Tuple[str, ...]
    required: bool = True
    timeout_s: float = 120.0
    retries: int = 0
    description: str = ""
    env: Optional[Mapping[str, str]] = None
    # 重试前执行的修复命令（例如被中断的 dpkg 需要 ``dpkg --configure -a``）。
    before_retry: Optional[Tuple[str, ...]] = None
    # 安装后的验证：返回缺失项列表，空列表表示通过。
    verify: Optional[Callable[[], List[str]]] = None
    # 可选阶段失败时会降级的检查，用于明确告知影响面。
    degrades: Tuple[str, ...] = ()
    # 停顿窗口：设置后，超过该时长既无输出、``progress`` 探测值也无变化才判定停顿并
    # 终止；``timeout_s`` 仍是单次尝试的硬上限。用于"慢但持续推进"的大下载，避免把
    # 正在推进的下载按固定墙钟超时杀掉（#4109：61 MB 的 fonts-noto-cjk 在慢镜像上
    # 两次撞 240s 固定超时）。
    stall_timeout_s: Optional[float] = None
    # 进度探测：返回单调增长的计数（如已下载字节数），不可用时返回 None。
    progress: Optional[Callable[[], Optional[int]]] = None

    def __post_init__(self) -> None:
        if not self.name or any(c.isspace() for c in self.name):
            raise ValueError(f"阶段名必须是非空且不含空白的标识：{self.name!r}")
        if not self.argv:
            raise ValueError(f"阶段 {self.name} 的命令为空")
        if not (self.timeout_s > 0):  # 同时拒绝 NaN
            raise ValueError(f"阶段 {self.name} 的超时必须为正数：{self.timeout_s!r}")
        if self.retries < 0:
            raise ValueError(f"阶段 {self.name} 的重试次数不能为负：{self.retries!r}")
        if self.degrades and self.required:
            raise ValueError(f"必需阶段 {self.name} 失败即终止，不应声明降级项")
        if self.stall_timeout_s is not None and not (0 < self.stall_timeout_s <= self.timeout_s):
            raise ValueError(
                f"阶段 {self.name} 的停顿窗口必须为正数且不超过超时 {self.timeout_s!r}：{self.stall_timeout_s!r}"
            )
        if self.progress is not None and self.stall_timeout_s is None:
            raise ValueError(f"阶段 {self.name} 声明了进度探测却没有停顿窗口，探测结果不会被使用")


@dataclass
class Attempt:
    index: int
    started_at: str
    ended_at: str
    duration_s: float
    status: str
    exit_code: Optional[int]
    timeout_s: float
    output_tail: List[str] = field(default_factory=list)
    missing: List[str] = field(default_factory=list)
    process_snapshot: Optional[str] = None
    message: str = ""
    # 停顿判定阶段最后一次探测到的进度值（如已下载字节数）。
    progress: Optional[int] = None


@dataclass
class PhaseResult:
    name: str
    required: bool
    description: str
    status: str
    attempts: List[Attempt] = field(default_factory=list)
    degrades: List[str] = field(default_factory=list)
    duration_s: float = 0.0
    note: str = ""

    @property
    def exit_code(self) -> Optional[int]:
        return self.attempts[-1].exit_code if self.attempts else None


@dataclass
class Report:
    profile: str
    budget_s: float
    started_at: str
    ended_at: str = ""
    duration_s: float = 0.0
    phases: List[PhaseResult] = field(default_factory=list)

    @property
    def failed_required(self) -> List[PhaseResult]:
        return [p for p in self.phases if p.required and p.status not in PHASE_SUCCESS | {STATUS_SKIPPED}]

    @property
    def degraded(self) -> List[PhaseResult]:
        return [p for p in self.phases if p.status == STATUS_DEGRADED]

    @property
    def ok(self) -> bool:
        return not self.failed_required

    def to_json(self) -> Dict[str, object]:
        data = asdict(self)
        data["ok"] = self.ok
        for raw, phase in zip(data["phases"], self.phases):
            raw["exit_code"] = phase.exit_code
        return data


# ---------------------------------------------------------------------------
# 工具函数
# ---------------------------------------------------------------------------
def _utc_now() -> str:
    return time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())


def _annotation_escape(text: str) -> str:
    """GitHub 工作流命令的消息转义（%、CR、LF）。"""
    return text.replace("%", "%25").replace("\r", "%0D").replace("\n", "%0A")


class Log:
    """统一的带前缀日志，所有行立即刷新，保证实时可见。"""

    def __init__(self, stream: TextIO = sys.stdout, annotations: bool = True) -> None:
        self.stream = stream
        self.annotations = annotations
        self._lock = threading.Lock()

    def raw(self, line: str) -> None:
        with self._lock:
            self.stream.write(line if line.endswith("\n") else line + "\n")
            self.stream.flush()

    def info(self, msg: str) -> None:
        self.raw(f"[deps {_utc_now()}] {msg}")

    def _annotate(self, kind: str, title: str, msg: str) -> None:
        if self.annotations:
            self.raw(f"::{kind} title={_annotation_escape(title)}::{_annotation_escape(msg)}")
        else:
            self.info(f"{kind.upper()}: {title}: {msg}")

    def warning(self, title: str, msg: str) -> None:
        self._annotate("warning", title, msg)

    def error(self, title: str, msg: str) -> None:
        self._annotate("error", title, msg)


def _aux_env() -> Dict[str, str]:
    """辅助命令（ps 快照、sudo kill、dpkg-query）的环境：去掉终端尺寸变量，
    使其输出不随调用者的终端/COLUMNS 变化；这些命令同时以 stdin=DEVNULL 运行。"""
    return {k: v for k, v in os.environ.items() if k not in TERMINAL_SIZE_ENV}


def _ps_table() -> Optional[List[Tuple[int, int, str]]]:
    """返回 (pid, ppid, 描述行)；ps 不可用时返回 None。

    描述行保留完整命令行（不受终端宽度或 COLUMNS 截断），作为停顿现场证据。
    """
    try:
        out = subprocess.run(
            list(PS_SNAPSHOT_ARGV),
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            env=_aux_env(),
            timeout=AUX_CMD_TIMEOUT_S,
            check=False,
        ).stdout
    except (OSError, subprocess.SubprocessError):
        return None
    rows: List[Tuple[int, int, str]] = []
    for line in out.splitlines():
        parts = line.split(None, 2)
        if len(parts) < 3:
            continue
        try:
            rows.append((int(parts[0]), int(parts[1]), line.strip()))
        except ValueError:
            continue
    return rows


def _descendants(root_pid: int, table: Optional[List[Tuple[int, int, str]]]) -> List[Tuple[int, str]]:
    """按父子关系遍历进程树（不依赖进程组/会话：sudo use_pty 会另开会话）。"""
    if table is None:
        return [(root_pid, f"{root_pid} （ps 不可用，无法展开子进程）")]
    children: Dict[int, List[int]] = collections.defaultdict(list)
    desc: Dict[int, str] = {}
    for pid, ppid, line in table:
        children[ppid].append(pid)
        desc[pid] = line
    order: List[Tuple[int, str]] = []
    stack = [root_pid]
    seen = set()
    while stack:
        pid = stack.pop()
        if pid in seen:
            continue
        seen.add(pid)
        if pid in desc:
            order.append((pid, desc[pid]))
        stack.extend(sorted(children.get(pid, ()), reverse=True))
    return order


def process_snapshot(root_pid: int) -> Tuple[str, List[int]]:
    """抓取阶段进程树的快照文本与 pid 列表，作为停顿现场证据。"""
    tree = _descendants(root_pid, _ps_table())
    header = "PID PPID ELAPSED_S STAT WCHAN ARGS"
    lines = [header] + [line for _, line in tree]
    return "\n".join(lines), [pid for pid, _ in tree]


def _pid_alive(pid: int) -> bool:
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    return True


def _signal_pids(pids: Sequence[int], sig: int, log: Log) -> None:
    denied: List[int] = []
    for pid in pids:
        try:
            os.kill(pid, sig)
        except ProcessLookupError:
            continue
        except PermissionError:
            denied.append(pid)
    if denied and shutil.which("sudo"):
        # sudo 下的 apt/dpkg 属于 root，普通用户无权直接发信号；用非交互 sudo 代发。
        name = signal.Signals(sig).name.replace("SIG", "")
        try:
            subprocess.run(
                ["sudo", "-n", "kill", "-s", name, *[str(p) for p in denied]],
                stdin=subprocess.DEVNULL,
                capture_output=True,
                env=_aux_env(),
                timeout=AUX_CMD_TIMEOUT_S,
                check=False,
            )
        except (OSError, subprocess.SubprocessError) as exc:
            log.info(f"通过 sudo 终止进程 {denied} 失败：{exc}")
    elif denied:
        log.info(f"无权终止进程 {denied}，且没有 sudo 可用")


def _killpg(pgid: int, sig: int) -> None:
    killpg = getattr(os, "killpg", None)  # 仅 POSIX；本脚本面向 Linux runner
    if killpg is None:
        return
    try:
        killpg(pgid, sig)
    except (ProcessLookupError, PermissionError):
        pass


def terminate_tree(proc: subprocess.Popen, pids: Sequence[int], log: Log, grace_s: float = KILL_GRACE_S) -> None:
    """先 SIGTERM 整棵进程树与进程组，宽限后对仍存活者 SIGKILL。"""
    targets = list(dict.fromkeys([proc.pid, *pids]))
    _killpg(proc.pid, signal.SIGTERM)
    _signal_pids(targets, signal.SIGTERM, log)
    try:
        proc.wait(timeout=grace_s)
    except subprocess.TimeoutExpired:
        pass
    survivors = [p for p in targets if p != proc.pid and _pid_alive(p)]
    if proc.poll() is None or survivors:
        _killpg(proc.pid, signal.SIGKILL)
        _signal_pids([p for p in targets if _pid_alive(p)], signal.SIGKILL, log)
    try:
        proc.wait(timeout=grace_s)
    except subprocess.TimeoutExpired:
        log.info(f"进程 {proc.pid} 在 SIGKILL 后仍未退出")


# ---------------------------------------------------------------------------
# 执行
# ---------------------------------------------------------------------------
def run_attempt(
    phase: Phase,
    index: int,
    timeout_s: float,
    log: Log,
    heartbeat_s: float = HEARTBEAT_S,
    grace_s: float = KILL_GRACE_S,
) -> Attempt:
    started_wall = _utc_now()
    started = time.monotonic()
    tail: Deque[str] = collections.deque(maxlen=TAIL_LINES)
    tail_lock = threading.Lock()
    last_output = [started]
    env = dict(os.environ)
    if phase.env:
        env.update(phase.env)
    try:
        proc = subprocess.Popen(
            list(phase.argv),
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            stdin=subprocess.DEVNULL,  # 任何交互提示都立即失败，而不是无限等待输入
            text=True,
            errors="replace",
            bufsize=1,
            env=env,
            start_new_session=True,
        )
    except OSError as exc:
        return Attempt(
            index=index,
            started_at=started_wall,
            ended_at=_utc_now(),
            duration_s=round(time.monotonic() - started, 3),
            status=STATUS_ERROR,
            exit_code=127,
            timeout_s=timeout_s,
            message=f"无法启动 {phase.argv[0]}：{exc}",
        )

    def _pump() -> None:
        assert proc.stdout is not None
        for line in proc.stdout:
            last_output[0] = time.monotonic()
            with tail_lock:
                tail.append(line.rstrip("\n"))
            log.raw(line)

    reader = threading.Thread(target=_pump, name=f"pump-{phase.name}", daemon=True)
    reader.start()

    deadline = started + timeout_s
    next_heartbeat = started + heartbeat_s
    timed_out = False
    stalled = False
    snapshot: Optional[str] = None
    stall_s = phase.stall_timeout_s
    probe_every = min(PROGRESS_PROBE_S, stall_s / 4.0) if stall_s is not None else None
    progress_value = _probe(phase)
    progress_start = progress_value
    last_progress = started
    next_probe = started + probe_every if probe_every is not None else float("inf")
    while True:
        now = time.monotonic()
        if proc.poll() is not None:
            break
        if now >= next_probe:
            value = _probe(phase)
            if value is not None and value != progress_value:
                last_progress = now
            if value is not None:
                progress_value = value
            next_probe = now + (probe_every or 0.0)
        idle = now - max(last_output[0], last_progress)
        if stall_s is not None and idle >= stall_s:
            stalled = True
        if now >= deadline or stalled:
            timed_out = True
            snapshot, pids = process_snapshot(proc.pid)
            if stalled:
                log.info(f"阶段 {phase.name} 已 {idle:.0f}s 既无输出也无进度（停顿窗口 {stall_s:.0f}s），进程树快照：")
            else:
                log.info(f"阶段 {phase.name} 超过 {timeout_s:.0f}s 未完成，进程树快照：")
            log.raw(snapshot)
            terminate_tree(proc, pids, log, grace_s)
            break
        if now >= next_heartbeat:
            log.info(
                f"阶段 {phase.name} 仍在运行：已 {now - started:.0f}s，"
                f"距上次输出 {now - last_output[0]:.0f}s，超时上限 {timeout_s:.0f}s"
                + _progress_note(progress_value, progress_start, now - last_progress, stall_s)
            )
            next_heartbeat = now + heartbeat_s
        try:
            proc.wait(timeout=max(0.05, min(0.5, deadline - now, next_heartbeat - now, next_probe - now)))
        except subprocess.TimeoutExpired:
            pass

    # 遗留的后台子进程可能仍持有管道，读线程最多再等一个宽限期。
    reader.join(timeout=grace_s)
    if not reader.is_alive() and proc.stdout is not None:
        proc.stdout.close()
    duration = round(time.monotonic() - started, 3)
    exit_code = proc.returncode
    if timed_out and stalled:
        status = STATUS_TIMEOUT
        message = f"超过 {stall_s:.0f}s 既无输出也无进度，判定停顿，已终止（退出码 {exit_code}）"
    elif timed_out:
        status = STATUS_TIMEOUT
        message = f"超过 {timeout_s:.0f}s 超时，已终止（退出码 {exit_code}）"
    elif exit_code == 0:
        status = STATUS_OK
        message = ""
    else:
        status = STATUS_FAILED
        message = "非零退出"

    with tail_lock:
        tail_snapshot = list(tail)
    missing: List[str] = []
    if status == STATUS_OK and phase.verify is not None:
        missing = list(phase.verify())
        if missing:
            status = STATUS_VERIFY_FAILED
            message = "安装后验证未通过，缺少：" + "、".join(missing)

    return Attempt(
        index=index,
        started_at=started_wall,
        ended_at=_utc_now(),
        duration_s=duration,
        status=status,
        exit_code=exit_code,
        timeout_s=timeout_s,
        output_tail=tail_snapshot if status != STATUS_OK else [],
        missing=missing,
        process_snapshot=snapshot,
        message=message,
        progress=progress_value,
    )


def _probe(phase: Phase) -> Optional[int]:
    """调用阶段的进度探测；探测自身出错按"不可用"处理，绝不让安装因此失败。"""
    if phase.progress is None:
        return None
    try:
        value = phase.progress()
    except Exception:  # noqa: BLE001 - 探测只是辅助信号
        return None
    return value if isinstance(value, int) and not isinstance(value, bool) else None


def _progress_note(value: Optional[int], start: Optional[int], since_s: float, stall_s: Optional[float]) -> str:
    if stall_s is None:
        return ""
    if value is None:
        return f"，进度不可探测（停顿窗口 {stall_s:.0f}s 仅看输出）"
    gained = value - start if start is not None else value
    return (
        f"，进度 {value / 1e6:.1f} MB（本次尝试 +{gained / 1e6:.1f} MB，"
        f"距上次增长 {since_s:.0f}s，停顿窗口 {stall_s:.0f}s）"
    )


def _run_aux(argv: Sequence[str], log: Log, timeout_s: float) -> None:
    log.info(f"重试前修复：{' '.join(argv)}")
    try:
        res = subprocess.run(
            list(argv), capture_output=True, text=True, timeout=timeout_s,
            stdin=subprocess.DEVNULL, check=False,
        )
        for line in (res.stdout + res.stderr).splitlines()[-TAIL_LINES:]:
            log.raw(line)
        log.info(f"修复命令退出码 {res.returncode}")
    except (OSError, subprocess.SubprocessError) as exc:
        log.info(f"修复命令未能执行：{exc}")


def run_phase(
    phase: Phase,
    deadline: float,
    log: Log,
    heartbeat_s: float = HEARTBEAT_S,
    grace_s: float = KILL_GRACE_S,
    backoff_s: float = RETRY_BACKOFF_S,
    min_attempt_s: float = MIN_ATTEMPT_S,
) -> PhaseResult:
    kind = "必需" if phase.required else "可选"
    result = PhaseResult(name=phase.name, required=phase.required, description=phase.description, status=STATUS_SKIPPED)
    total_attempts = phase.retries + 1
    phase_started = time.monotonic()
    for index in range(1, total_attempts + 1):
        if index > 1:
            wait = min(backoff_s * (index - 1), max(0.0, deadline - time.monotonic() - min_attempt_s))
            if wait > 0:
                log.info(f"阶段 {phase.name} 第 {index} 次尝试前退避 {wait:.0f}s")
                time.sleep(wait)
            if phase.before_retry:
                _run_aux(phase.before_retry, log, min(phase.timeout_s, max(min_attempt_s, deadline - time.monotonic())))
        remaining = deadline - time.monotonic()
        if remaining < min_attempt_s:
            msg = f"整步预算剩余 {max(0.0, remaining):.0f}s，不足以启动第 {index}/{total_attempts} 次尝试"
            log.info(f"阶段 {phase.name}：{msg}")
            result.note = msg
            if not result.attempts:
                # 从未启动：阶段状态即预算耗尽；已有尝试时保留最后一次真实失败的状态与退出码。
                result.status = STATUS_BUDGET_EXHAUSTED
            break
        timeout_s = min(phase.timeout_s, remaining)
        log.info(
            f"▶ 阶段 {phase.name}（{kind}）第 {index}/{total_attempts} 次尝试开始，超时 {timeout_s:.0f}s："
            f"{' '.join(phase.argv)}"
        )
        attempt = run_attempt(phase, index, timeout_s, log, heartbeat_s, grace_s)
        result.attempts.append(attempt)
        log.info(
            f"■ 阶段 {phase.name} 第 {index}/{total_attempts} 次尝试结束：{attempt.status}，"
            f"耗时 {attempt.duration_s:.1f}s，退出码 {attempt.exit_code}"
            + (f"，{attempt.message}" if attempt.message else "")
        )
        result.status = attempt.status
        if attempt.status == STATUS_OK:
            break
        if index < total_attempts:
            log.warning(
                f"CI 依赖阶段 {phase.name} 第 {index} 次尝试失败",
                f"{attempt.status}：{attempt.message}。将重试，首次失败证据已保留在报告中。",
            )
    result.duration_s = round(time.monotonic() - phase_started, 3)
    if not phase.required and result.status != STATUS_OK:
        result.status = STATUS_DEGRADED
        result.degrades = list(phase.degrades)
    return result


def run_plan(
    profile: str,
    phases: Sequence[Phase],
    log: Log,
    budget_s: float = TOTAL_BUDGET_S,
    heartbeat_s: float = HEARTBEAT_S,
    grace_s: float = KILL_GRACE_S,
    backoff_s: float = RETRY_BACKOFF_S,
    min_attempt_s: float = MIN_ATTEMPT_S,
) -> Report:
    if not (budget_s > 0):
        raise ValueError(f"整步预算必须为正数：{budget_s!r}")
    names = [p.name for p in phases]
    if len(set(names)) != len(names):
        raise ValueError(f"阶段名重复：{names}")
    started = time.monotonic()
    deadline = started + budget_s
    report = Report(profile=profile, budget_s=budget_s, started_at=_utc_now())
    log.info(f"安装方案 {profile}：{len(phases)} 个阶段，整步预算 {budget_s:.0f}s")
    blocked_by: Optional[str] = None
    for phase in phases:
        if blocked_by is not None:
            skipped = PhaseResult(
                name=phase.name, required=phase.required, description=phase.description, status=STATUS_SKIPPED,
                degrades=list(phase.degrades),
            )
            log.info(f"阶段 {phase.name} 跳过：前置必需阶段 {blocked_by} 未成功")
            report.phases.append(skipped)
            continue
        result = run_phase(phase, deadline, log, heartbeat_s, grace_s, backoff_s, min_attempt_s)
        report.phases.append(result)
        if phase.required and result.status != STATUS_OK:
            blocked_by = phase.name
    report.ended_at = _utc_now()
    report.duration_s = round(time.monotonic() - started, 3)
    _announce(report, log)
    return report


def _announce(report: Report, log: Log) -> None:
    for phase in report.degraded:
        affected = "；".join(phase.degrades) if phase.degrades else "未声明"
        log.warning(
            f"可选依赖阶段 {phase.name} 未成功，相关检查降级",
            f"{phase.description or phase.name} 状态 {phase.status}。降级的检查：{affected}",
        )
    for phase in report.failed_required:
        last = phase.attempts[-1] if phase.attempts else None
        detail = "；".join(x for x in ((f"{last.status} {last.message}（退出码 {last.exit_code}）" if last else ""), phase.note) if x) or phase.status
        log.error(
            f"必需依赖阶段 {phase.name} 失败",
            f"{phase.description or phase.name}：{detail}（共 {len(phase.attempts)} 次尝试，"
            f"阶段耗时 {phase.duration_s:.1f}s）。可单独重跑：python scripts/ci/install_ci_deps.py "
            f"--profile {report.profile} --only {phase.name}",
        )
    log.info(
        f"安装方案 {report.profile} 结束：{'成功' if report.ok else '失败'}，总耗时 {report.duration_s:.1f}s"
    )
    for phase in report.phases:
        log.info(
            f"  {phase.name:<16} {('必需' if phase.required else '可选')} {phase.status:<16} "
            f"尝试 {len(phase.attempts)} 次 耗时 {phase.duration_s:.1f}s 退出码 {phase.exit_code}"
        )


def render_summary(report: Report) -> str:
    lines = [
        f"### CI 依赖安装：`{report.profile}` — {'✅ 成功' if report.ok else '❌ 失败'}",
        "",
        f"总耗时 {report.duration_s:.1f}s / 预算 {report.budget_s:.0f}s，开始 {report.started_at}，结束 {report.ended_at}",
        "",
        "| 阶段 | 类别 | 状态 | 尝试 | 耗时 (s) | 退出码 |",
        "| --- | --- | --- | --- | --- | --- |",
    ]
    for p in report.phases:
        lines.append(
            f"| `{p.name}` | {'必需' if p.required else '可选'} | {p.status} | {len(p.attempts)} | "
            f"{p.duration_s:.1f} | {p.exit_code if p.exit_code is not None else '—'} |"
        )
    for p in report.degraded:
        lines += ["", f"**`{p.name}` 降级的检查：**"] + [f"- {d}" for d in p.degrades]
    for p in report.phases:
        for a in p.attempts:
            if a.status == STATUS_OK or not (a.process_snapshot or a.output_tail):
                continue
            lines += ["", f"<details><summary><code>{p.name}</code> 第 {a.index} 次尝试：{a.status} {a.message}</summary>", ""]
            if a.process_snapshot:
                lines += ["进程树快照：", "", "```", a.process_snapshot, "```"]
            if a.output_tail:
                lines += ["末尾输出：", "", "```", *a.output_tail, "```"]
            lines += ["</details>"]
    return "\n".join(lines) + "\n"


# ---------------------------------------------------------------------------
# 方案（profile）
# ---------------------------------------------------------------------------
@dataclass(frozen=True)
class OptionalAptPackage:
    package: str
    commands: Tuple[str, ...]
    degrades: Tuple[str, ...]


LIBREDWG = OptionalAptPackage(
    package="libredwg-tools",
    commands=("dwgread",),
    degrades=(
        "four_dim_gate.py 的 LibreDWG 裁判不参与（referees 中缺少 LibreDWG）",
        "four_dim_takeoff_pdf_suite.py 的 PDF↔DWG 往返 dwgread 结构错误比对被跳过（按未检出处理）",
    ),
)


@dataclass(frozen=True)
class PipPackage:
    spec: str
    module: Optional[str] = None  # 安装后要能 import 的模块
    executable: Optional[str] = None  # 安装后 venv/bin 下必须存在的可执行文件


PIP = {
    "pytest": PipPackage("pytest", module="pytest"),
    "pytest-xdist": PipPackage("pytest-xdist", module="xdist"),
    "maturin": PipPackage("maturin", executable="maturin"),
    "ezdxf": PipPackage("ezdxf", module="ezdxf"),
    "pikepdf": PipPackage("pikepdf", module="pikepdf"),
    "pymupdf": PipPackage("pymupdf", module="fitz"),
    "Pillow": PipPackage("Pillow", module="PIL"),
    "numpy": PipPackage("numpy", module="numpy"),
    "scipy": PipPackage("scipy", module="scipy"),
    "shapely": PipPackage("shapely>=2", module="shapely"),
    "networkx": PipPackage("networkx>=3", module="networkx"),
    "pyyaml": PipPackage("pyyaml", module="yaml"),
}


@dataclass(frozen=True)
class Profile:
    description: str
    apt_required: Tuple[str, ...]
    apt_optional: Tuple[OptionalAptPackage, ...]
    pip: Tuple[PipPackage, ...]


_BASE_APT = ("fonts-noto-cjk", "poppler-utils", "time", "util-linux")
_PYTEST_PIP = tuple(PIP[k] for k in ("pytest", "ezdxf", "pikepdf", "pymupdf", "Pillow", "numpy", "shapely", "networkx", "scipy", "pyyaml"))

PROFILES: Dict[str, Profile] = {
    "pytest-parallel": Profile(
        description="python-pytest-parallel：并行 pytest",
        apt_required=_BASE_APT,
        apt_optional=(),
        pip=(PIP["pytest"], PIP["pytest-xdist"]) + _PYTEST_PIP[1:],
    ),
    "pytest": Profile(
        description="python-pytest-serial / python-verify-layers：串行 pytest 与分层校验",
        apt_required=_BASE_APT,
        apt_optional=(),
        pip=_PYTEST_PIP,
    ),
    "eval": Profile(
        description="python-eval-gates：L1–L3、四维与 DXF 规范评测门禁",
        apt_required=("fonts-noto-cjk", "poppler-utils", "ghostscript", "time", "util-linux"),
        apt_optional=(LIBREDWG,),
        pip=tuple(PIP[k] for k in ("ezdxf", "pikepdf", "pymupdf", "Pillow", "numpy", "scipy", "shapely", "pyyaml")),
    ),
    "nightly": Profile(
        description="nightly l4-public-oracle：L4 公共 DWG 门禁",
        apt_required=("fonts-noto-cjk", "xvfb", "poppler-utils", "ghostscript", "time", "util-linux"),
        apt_optional=(LIBREDWG,),
        pip=tuple(PIP[k] for k in ("maturin", "pytest", "ezdxf", "pikepdf", "pymupdf", "Pillow", "numpy", "shapely", "networkx", "scipy")),
    ),
}


def _privileged(argv: Sequence[str]) -> Tuple[str, ...]:
    """root 直接执行；否则用非交互 sudo（需要密码时立即失败而不是等待输入）。"""
    base = ("env", "DEBIAN_FRONTEND=noninteractive", *argv)
    geteuid = getattr(os, "geteuid", None)
    if geteuid is not None and geteuid() == 0:
        return tuple(base)
    return ("sudo", "-n", *base)


def dpkg_missing(packages: Sequence[str]) -> List[str]:
    """返回未处于 installed 状态的 dpkg 包。"""
    missing: List[str] = []
    for pkg in packages:
        try:
            res = subprocess.run(
                ["dpkg-query", "-W", "-f=${db:Status-Status}", pkg],
                stdin=subprocess.DEVNULL, capture_output=True, text=True, env=_aux_env(),
                timeout=AUX_CMD_TIMEOUT_S, check=False,
            )
            if res.returncode != 0 or res.stdout.strip() != "installed":
                missing.append(pkg)
        except (OSError, subprocess.SubprocessError):
            missing.append(pkg)
    return missing


def _dir_bytes(root: Path) -> Optional[int]:
    total = 0
    found = False
    for dirpath, _dirs, files in os.walk(root, onerror=lambda _e: None):
        found = True
        for name in files:
            try:
                total += os.lstat(os.path.join(dirpath, name)).st_size
            except OSError:
                continue
    return total if found else None


def apt_archive_bytes(root: Path = APT_ARCHIVES_DIR) -> Optional[int]:
    """apt 下载缓存（含 ``partial/`` 中未完成的文件）的总字节数，作为下载进度信号。

    ``partial/`` 通常属 ``_apt`` 且权限 0700，普通用户读不到正在下载的文件，因此先用
    非交互 sudo 的 ``du`` 统计；不可用时退回只统计可读部分（已完成的 .deb）。
    """
    try:
        res = subprocess.run(
            list(_privileged(("du", "-s", "-b", "--", str(root)))),
            stdin=subprocess.DEVNULL, capture_output=True, text=True, env=_aux_env(),
            timeout=AUX_CMD_TIMEOUT_S, check=False,
        )
        if res.returncode == 0 and res.stdout.split():
            return int(res.stdout.split()[0])
    except (OSError, subprocess.SubprocessError, ValueError):
        pass
    return _dir_bytes(root)


def commands_missing(commands: Sequence[str]) -> List[str]:
    return [c for c in commands if shutil.which(c) is None]


def _venv_bin(venv: Path, name: str) -> Path:
    sub = "Scripts" if os.name == "nt" else "bin"
    exe = f"{name}.exe" if os.name == "nt" else name
    return venv / sub / exe


def build_phases(profile: Profile, venv: Path, python: str = sys.executable) -> List[Phase]:
    """把方案展开为阶段列表。各阶段超时均远高于正常耗时（秒级），又都在整步预算内。"""
    phases: List[Phase] = []
    if profile.apt_required or profile.apt_optional:
        phases.append(Phase(
            name="apt-update",
            description="刷新 apt 软件源索引",
            argv=_privileged(("apt-get", *APT_OPTIONS, "-q", "update")),
            timeout_s=120.0,
            retries=2,
        ))
    if profile.apt_required:
        pkgs = profile.apt_required
        # 先只下载、后安装：必需包里 fonts-noto-cjk 单包约 61 MB，慢镜像上下载可能远超
        # 正常耗时。下载阶段按"停顿窗口"而非固定墙钟判失败，重试时 apt 会续传
        # partial/ 中已下载的部分；随后的 apt-required 只从本地缓存安装，耗时稳定。
        phases.append(Phase(
            name="apt-download",
            description="下载必需系统包（仅下载，可续传）：" + " ".join(pkgs),
            argv=_privileged(("apt-get", *APT_OPTIONS, "-q", "-y", "--download-only", "install", *pkgs)),
            timeout_s=600.0,
            stall_timeout_s=120.0,
            progress=apt_archive_bytes,
            retries=2,
        ))
        phases.append(Phase(
            name="apt-required",
            description="安装必需系统包：" + " ".join(pkgs),
            argv=_privileged(("apt-get", *APT_OPTIONS, "-q", "-y", "install", *pkgs)),
            timeout_s=240.0,
            retries=1,
            before_retry=_privileged(("dpkg", "--configure", "-a")),
            verify=lambda pkgs=pkgs: dpkg_missing(pkgs),
        ))
    for opt in profile.apt_optional:
        phases.append(Phase(
            name=f"apt-optional-{opt.package}",
            description=f"安装可选系统包 {opt.package}",
            argv=_privileged(("apt-get", *APT_OPTIONS, "-q", "-y", "install", opt.package)),
            required=False,
            timeout_s=120.0,
            retries=0,
            verify=lambda opt=opt: dpkg_missing((opt.package,)) + commands_missing(opt.commands),
            degrades=opt.degrades,
        ))
    if profile.pip:
        venv_python = str(_venv_bin(venv, "python"))
        pip_env = {"PIP_NO_INPUT": "1"}
        phases.append(Phase(
            name="venv",
            description=f"创建虚拟环境 {venv}",
            argv=(python, "-m", "venv", "--clear", str(venv)),
            timeout_s=90.0,
            retries=1,
            verify=lambda: [] if Path(venv_python).exists() else [venv_python],
        ))
        phases.append(Phase(
            name="pip-upgrade",
            description="升级 venv 内的 pip",
            argv=(venv_python, "-m", "pip", "install", *PIP_OPTIONS, "--upgrade", "pip"),
            timeout_s=120.0,
            retries=1,
            env=pip_env,
        ))
        specs = tuple(p.spec for p in profile.pip)
        phases.append(Phase(
            name="pip-install",
            description="安装 Python 依赖：" + " ".join(specs),
            argv=(venv_python, "-m", "pip", "install", *PIP_OPTIONS, "--upgrade", *specs),
            timeout_s=360.0,
            retries=1,
            env=pip_env,
        ))
        modules = [p.module for p in profile.pip if p.module]
        executables = [str(_venv_bin(venv, p.executable)) for p in profile.pip if p.executable]
        code = "import importlib, sys; [print('import ok:', importlib.import_module(m).__name__) for m in sys.argv[1:]]"
        phases.append(Phase(
            name="import-check",
            description="验证依赖可导入：" + " ".join(modules),
            argv=(venv_python, "-c", code, *modules),
            timeout_s=120.0,
            retries=0,
            verify=lambda executables=tuple(executables): [e for e in executables if not Path(e).exists()],
        ))
    return phases


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------
def _write_outputs(report: Report, report_path: Optional[Path], summary_path: Optional[Path], log: Log) -> None:
    if report_path is not None:
        try:
            report_path.parent.mkdir(parents=True, exist_ok=True)
            report_path.write_text(json.dumps(report.to_json(), ensure_ascii=False, indent=2), encoding="utf-8")
            log.info(f"阶段报告已写入 {report_path}")
        except OSError as exc:
            log.warning("CI 依赖安装报告写入失败", f"{report_path}：{exc}")
    if summary_path is not None:
        try:
            with summary_path.open("a", encoding="utf-8") as fh:
                fh.write(render_summary(report))
        except OSError as exc:
            log.warning("Step Summary 写入失败", f"{summary_path}：{exc}")


def main(argv: Optional[Sequence[str]] = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--profile", required=True, choices=sorted(PROFILES))
    ap.add_argument("--venv", default=".venv", type=Path)
    ap.add_argument("--budget-seconds", type=float, default=TOTAL_BUDGET_S)
    ap.add_argument("--only", nargs="+", metavar="PHASE", help="只运行指定阶段（用于单独重跑失败阶段）")
    ap.add_argument("--list", action="store_true", help="只列出阶段与命令，不执行")
    ap.add_argument("--report", type=Path, default=None, help="JSON 报告路径（默认 $RUNNER_TEMP/ci-deps-<profile>.json）")
    ns = ap.parse_args(argv)

    log = Log(annotations=bool(os.environ.get("GITHUB_ACTIONS")))
    phases = build_phases(PROFILES[ns.profile], ns.venv)
    if ns.only:
        known = {p.name for p in phases}
        unknown = [n for n in ns.only if n not in known]
        if unknown:
            ap.error(f"未知阶段 {unknown}；可选：{sorted(known)}")
        phases = [p for p in phases if p.name in set(ns.only)]
    if ns.list:
        for p in phases:
            kind = "必需" if p.required else "可选"
            print(f"{p.name}\t{kind}\t超时 {p.timeout_s:.0f}s\t重试 {p.retries}\t{' '.join(p.argv)}")
        return 0
    if not (ns.budget_seconds > 0):
        ap.error("--budget-seconds 必须为正数")

    report = run_plan(ns.profile, phases, log, budget_s=ns.budget_seconds)
    report_path = ns.report
    if report_path is None and os.environ.get("RUNNER_TEMP"):
        report_path = Path(os.environ["RUNNER_TEMP"]) / f"ci-deps-{ns.profile}.json"
    summary = os.environ.get("GITHUB_STEP_SUMMARY")
    _write_outputs(report, report_path, Path(summary) if summary else None, log)
    return 0 if report.ok else 1


if __name__ == "__main__":
    sys.exit(main())

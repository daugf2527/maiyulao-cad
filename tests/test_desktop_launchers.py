"""Tests for desktop direct-launch scripts and release archive staging (#892)."""
from __future__ import annotations

import os
from pathlib import Path
import stat
import subprocess
import sys

import pytest

REPO_ROOT = Path(__file__).resolve().parents[1]
SCRIPTS_DIR = REPO_ROOT / "scripts" / "ci"
LINUX_DIR = REPO_ROOT / "packaging" / "desktop" / "linux"


def test_stage_desktop_launchers_includes_linux_direct_launcher_and_crlf_win(tmp_path: Path) -> None:
    sys.path.insert(0, str(SCRIPTS_DIR))
    import stage_desktop_launchers as sdl

    linux_out = tmp_path / "linux"
    staged_linux = {p.name: p for p in sdl.stage("linux", linux_out)}
    assert {"Maiyulao-CAD-Web.sh", "install-desktop-entry.sh", "maiyulao-cad.png"} <= set(staged_linux)
    for sh_name in ("Maiyulao-CAD-Web.sh", "install-desktop-entry.sh"):
        sh_path = staged_linux[sh_name]
        raw = sh_path.read_bytes()
        assert b"\r" not in raw, f"{sh_name} must use LF line endings"
        assert raw.endswith(b"\n")
        assert sh_path.stat().st_mode & stat.S_IXUSR, f"{sh_name} must be executable"

    win_out = tmp_path / "win"
    staged_win = {p.name: p for p in sdl.stage("windows", win_out)}
    cmd_raw = staged_win["Maiyulao-CAD-Web.cmd"].read_bytes()
    assert b"\r\n" in cmd_raw

    mac_out = tmp_path / "mac"
    staged_mac = {p.name: p for p in sdl.stage("macos", mac_out)}
    assert b"\r" not in staged_mac["Maiyulao-CAD-Web.command"].read_bytes()
    assert staged_mac["Maiyulao-CAD-Web.command"].stat().st_mode & stat.S_IXUSR


@pytest.mark.skipif(os.name == "nt", reason="POSIX launcher test")
def test_linux_direct_launcher_execs_sibling_binary_and_uses_terminal_in_gui(tmp_path: Path) -> None:
    bundle = tmp_path / "下载 dir" / "maiyulao-cad-v13.5.0-linux-x86_64"
    bundle.mkdir(parents=True)
    launcher = bundle / "Maiyulao-CAD-Web.sh"
    launcher.write_bytes((LINUX_DIR / "Maiyulao-CAD-Web.sh").read_bytes())
    launcher.chmod(0o755)

    # Missing sibling binary fails cleanly
    missing = subprocess.run([str(launcher)], capture_output=True, text=True, check=False)
    assert missing.returncode == 1
    assert "was not found" in missing.stderr

    log = tmp_path / "invoked.log"
    fake_bin = bundle / "maiyulao-cad"
    fake_bin.write_text(f'#!/bin/sh\nprintf "%s\\n" "$0" "$@" > "{log}"\n', encoding="utf-8")
    fake_bin.chmod(0o755)

    # Non-GUI / no-terminal fallback runs binary directly with spaces/CJK in paths
    res = subprocess.run(
        [str(launcher), "demo 图.dwg"],
        env={"PATH": os.environ["PATH"], "DISPLAY": "", "WAYLAND_DISPLAY": ""},
        capture_output=True,
        text=True,
        check=False,
    )
    assert res.returncode == 0, res.stderr
    assert log.read_text(encoding="utf-8").splitlines() == [
        str(fake_bin),
        "web",
        "--open",
        "demo 图.dwg",
    ]

    # Non-TTY GUI launch uses xdg-terminal-exec when available
    mock_bin = tmp_path / "mock-bin"
    mock_bin.mkdir()
    term_log = tmp_path / "term.log"
    xte = mock_bin / "xdg-terminal-exec"
    xte.write_text(f'#!/bin/sh\nprintf "%s\\n" "$@" > "{term_log}"\n', encoding="utf-8")
    xte.chmod(0o755)

    gui_res = subprocess.run(
        [str(launcher), "drawing.dwg"],
        env={
            "PATH": f"{mock_bin}:{os.environ['PATH']}",
            "WAYLAND_DISPLAY": "wayland-0",
        },
        capture_output=True,
        text=True,
        check=False,
    )
    assert gui_res.returncode == 0, gui_res.stderr
    assert term_log.read_text(encoding="utf-8").splitlines() == [
        str(fake_bin),
        "web",
        "--open",
        "drawing.dwg",
    ]


@pytest.mark.skipif(os.name == "nt", reason="POSIX installer test")
def test_install_desktop_entry_supports_silent_exe_and_gui_desktop_launch(tmp_path: Path) -> None:
    bundle = tmp_path / "pkg"
    bundle.mkdir()
    script = bundle / "install-desktop-entry.sh"
    script.write_bytes((LINUX_DIR / "install-desktop-entry.sh").read_bytes())
    script.chmod(0o755)
    (bundle / "maiyulao-cad.png").write_bytes(b"PNG")
    exe = bundle / "maiyulao-cad"
    launch_log = tmp_path / "launch.log"
    exe.write_text(f'#!/bin/sh\nprintf "%s\\n" "$@" >> "{launch_log}"\n', encoding="utf-8")
    exe.chmod(0o755)

    home = tmp_path / "home"
    desktop = home / "桌面"
    xdg_data = home / ".local" / "share"
    desktop.mkdir(parents=True)
    xdg_data.mkdir(parents=True)

    mock_bin = tmp_path / "bin"
    mock_bin.mkdir()
    gio_log = tmp_path / "gio.log"
    (mock_bin / "xdg-user-dir").write_text(
        f'#!/bin/sh\nif [ "$1" = "DESKTOP" ]; then printf "%s\\n" "{desktop}"; fi\n',
        encoding="utf-8",
    )
    (mock_bin / "xdg-user-dir").chmod(0o755)
    (mock_bin / "gio").write_text(
        f'#!/bin/sh\nprintf "%s\\n" "$*" >> "{gio_log}"\n',
        encoding="utf-8",
    )
    (mock_bin / "gio").chmod(0o755)
    (mock_bin / "xdg-terminal-exec").write_text(
        f'#!/bin/sh\nprintf "XTE %s\\n" "$*" >> "{launch_log}"\n',
        encoding="utf-8",
    )
    (mock_bin / "xdg-terminal-exec").chmod(0o755)

    base_env = {
        "HOME": str(home),
        "XDG_DATA_HOME": str(xdg_data),
        "PATH": f"{mock_bin}:/usr/bin:/bin",
        "WAYLAND_DISPLAY": "wayland-0",
    }

    # 1. install.sh mode (--exe PATH) never spawns GUI or drops a Desktop shortcut
    res_exe = subprocess.run(
        ["sh", str(script), "--exe", str(exe)],
        env=base_env,
        capture_output=True,
        text=True,
        check=False,
    )
    assert res_exe.returncode == 0, res_exe.stderr
    menu_entry = xdg_data / "applications" / "maiyulao-cad-web.desktop"
    assert menu_entry.is_file()
    assert not (desktop / "maiyulao-cad-web.desktop").exists()
    assert not launch_log.exists()

    # 2. Direct user run without --exe creates trusted Desktop shortcut & opens viewer via terminal
    res_gui = subprocess.run(
        ["sh", str(script)],
        env=base_env,
        capture_output=True,
        text=True,
        check=False,
    )
    assert res_gui.returncode == 0, res_gui.stderr
    desktop_entry = desktop / "maiyulao-cad-web.desktop"
    assert desktop_entry.is_file()
    assert desktop_entry.stat().st_mode & stat.S_IXUSR
    assert "metadata::trusted true" in gio_log.read_text(encoding="utf-8")
    # Wait briefly for detached background child to record invocation
    subprocess.run(["sleep", "0.2"], check=False)
    assert f"XTE {exe} web --open" in launch_log.read_text(encoding="utf-8")

    # 3. --uninstall removes both menu entry and desktop shortcut cleanly
    res_un = subprocess.run(
        ["sh", str(script), "--uninstall"],
        env=base_env,
        capture_output=True,
        text=True,
        check=False,
    )
    assert res_un.returncode == 0, res_un.stderr
    assert not menu_entry.exists()
    assert not desktop_entry.exists()

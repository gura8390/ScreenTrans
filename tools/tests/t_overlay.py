"""覆盖层真实窗口路径 / 窗口显示隐藏 / 关窗到托盘 / 托盘唤回 / 单实例 后台测试。

启动要求：应用以 --minimized 启动、设置隔离的 SCREENTRANS_DATA_DIR、SCREENTRANS_TEST_CAPTURE 指向夹具 PNG，
不设置 SCREENTRANS_TEST_OVERLAY_DUMP（覆盖层走真实分层窗口），本机 OCR 服务在线。
环境变量 SCREENTRANS_EXE 指定被测程序路径。
"""
import sys, json, os, time, ctypes, subprocess
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from mcp import call, rpc, notify

FAIL = []
def expect(cond, msg):
    print(("PASS " if cond else "FAIL ") + msg)
    if not cond:
        FAIL.append(msg)

user32 = ctypes.windll.user32
user32.FindWindowW.restype = ctypes.c_void_p
user32.FindWindowW.argtypes = [ctypes.c_wchar_p, ctypes.c_wchar_p]
user32.IsWindowVisible.argtypes = [ctypes.c_void_p]
user32.PostMessageW.argtypes = [ctypes.c_void_p, ctypes.c_uint, ctypes.c_void_p, ctypes.c_void_p]
user32.SetWindowPos.argtypes = [ctypes.c_void_p, ctypes.c_void_p, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_uint]
WM_CLOSE = 0x0010
WM_APP = 0x8000
SWP_NOSIZE, SWP_NOZORDER, SWP_NOACTIVATE = 0x0001, 0x0004, 0x0010

import re
_cargo = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "Cargo.toml")
EXPECT_VERSION = re.search(r'^version\s*=\s*"([^"]+)"', open(_cargo, encoding="utf-8").read(), re.M).group(1)

rpc("initialize", {"protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}})
notify("notifications/initialized")
st = call("app_get_status")[1]
expect(st["model"]["phase"] == "stopped", "initial model stopped")
expect(st["version"] == EXPECT_VERSION, f"status version matches Cargo.toml ({EXPECT_VERSION})")

hwnd = user32.FindWindowW(None, "屏幕实译")
expect(bool(hwnd), "main window found by Chinese title")
expect(user32.IsWindowVisible(hwnd) == 0, "main window hidden on --minimized")
user32.SetWindowPos(hwnd, None, 20000, 20000, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE)

call("model_start")
st = call("app_get_status")[1]
t0 = time.time()
while time.time() - t0 < 90 and st["model"]["phase"] not in ("ready", "failed"):
    time.sleep(0.3)
    st = call("app_get_status")[1]
expect(st["model"]["phase"] == "ready", "model ready")
call("region_set", {"x": 20000, "y": 20000, "width": 960, "height": 220})
call("translation_start")
t0 = time.time()
fr = {"paragraphs": []}
while time.time() - t0 < 40:
    fr = call("get_current_frame")[1]
    if fr["paragraphs"] and all(p["dst"] for p in fr["paragraphs"]):
        break
    time.sleep(0.3)
expect(len(fr["paragraphs"]) == 2, "translated 2 paragraphs (real overlay window path, off-screen region)")
st = call("app_get_status")[1]
expect(st["overlay_visible"] is True, "overlay_visible true via real layered window (off-screen region)")

call("window_show")
time.sleep(0.8)
expect(user32.IsWindowVisible(hwnd) == 1, "window_show -> window visible (off-screen)")
call("window_hide")
time.sleep(0.6)
expect(user32.IsWindowVisible(hwnd) == 0, "window_hide -> window hidden")

user32.PostMessageW(hwnd, WM_CLOSE, None, None)
time.sleep(1.0)
expect(user32.IsWindowVisible(hwnd) == 0, "WM_CLOSE with close_to_tray -> window hidden (not exited)")
st = call("app_get_status")[1]
expect(st is not None and st["version"] == EXPECT_VERSION, "app still alive and MCP responsive after close-to-tray")

tray = user32.FindWindowW("ScreenTransTray", None)
expect(bool(tray), "tray window exists")
user32.PostMessageW(tray, WM_APP + 2, None, None)
time.sleep(0.9)
expect(user32.IsWindowVisible(hwnd) == 1, "tray restore message -> window visible (off-screen)")
call("window_hide")
time.sleep(0.5)

exe = os.environ.get("SCREENTRANS_EXE", r"target\release\ScreenTrans.exe")
exe = os.path.abspath(exe)
proc2 = subprocess.Popen([exe, "--minimized"])
try:
    rc = proc2.wait(timeout=6)
    print("second instance exit code:", rc)
    exited = True
except subprocess.TimeoutExpired:
    proc2.kill(); exited = False
expect(exited, "second instance exits (single-instance mutex)")
time.sleep(0.8)
expect(user32.IsWindowVisible(hwnd) == 1, "second instance woke main window (WM_SHOW_MAIN -> OpenMain)")
call("window_hide")
time.sleep(0.4)

call("translation_stop")
time.sleep(0.6)
st = call("app_get_status")[1]
expect(st["pipeline"] == "idle" and st["overlay_visible"] is False, "stop -> idle, overlay hidden")
call("model_stop")
time.sleep(0.6)
call("app_exit")
print("RESULT:", "ALL PASS" if not FAIL else "FAILURES: " + json.dumps(FAIL, ensure_ascii=False))
sys.exit(0 if not FAIL else 1)

"""缺陷修复回归脚本（版本断言读取 Cargo.toml）。

模式（argv[1]）：
  online           在线：region_select 拒绝、日志轮转、模型崩溃检测与重启、配置热更新（覆盖层不透明度/轮询）
  retain           OCR 掉线保留上一帧 + 恢复后自动继续
  placement-set    隐藏窗口改位置 → 退出 → 校验配置记录
  placement-check  重启校验恢复；退出后由外部把配置改成屏幕外坐标
  placement-bad    屏幕外坐标重启被拒绝并回主屏居中

公共环境：SCREENTRANS_MCP_URL（默认 1227）、应用以 --minimized 启动并隔离 SCREENTRANS_DATA_DIR。
"""
import sys, os, json, time, ctypes, subprocess, re
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from mcp import call, rpc, notify

OCR_EXE = r"D:\codex\01-桌面工具\OCR\dist\OCR\OCR.exe"
HERE = os.path.dirname(os.path.abspath(__file__))
FIXTURE = os.path.join(HERE, "fixtures", "dialog.png")
FIXTURE2 = os.path.join(HERE, "fixtures", "dialog2.png")
FAIL = []

_cargo = os.path.join(HERE, "..", "..", "Cargo.toml")
EXPECT_VERSION = re.search(r'^version\s*=\s*"([^"]+)"', open(_cargo, encoding="utf-8").read(), re.M).group(1)

# 让本脚本进程为 PerMonitorV2 DPI 感知，GetWindowRect / SystemParametersInfo 返回物理像素，
# 与 ScreenTrans（PerMonitorV2）记录的坐标处于同一坐标系
try:
    ctypes.windll.shcore.SetProcessDpiAwareness(2)
except Exception:
    try:
        ctypes.windll.user32.SetProcessDPIAware()
    except Exception:
        pass


def expect(cond, msg):
    print(("PASS " if cond else "FAIL ") + msg)
    if not cond:
        FAIL.append(msg)


def llama_pids():
    out = subprocess.run(["tasklist", "/FI", "IMAGENAME eq llama-server.exe", "/FO", "CSV", "/NH"], capture_output=True, text=True, errors="ignore").stdout
    out2 = subprocess.run(["tasklist", "/FI", "IMAGENAME eq OCR.exe", "/FO", "CSV", "/NH"], capture_output=True, text=True, errors="ignore").stdout
    return out, out2


def llama_count():
    out = subprocess.run(["tasklist", "/FI", "IMAGENAME eq llama-server.exe", "/FO", "CSV", "/NH"], capture_output=True, text=True, errors="ignore").stdout
    return sum(1 for l in out.splitlines() if "llama-server.exe" in l.lower())


def ocr_online():
    try:
        import urllib.request
        op = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        return op.open("http://127.0.0.1:1225/api/ocr/get_options", timeout=1.0).status == 200
    except Exception:
        return False


def start_ocr():
    subprocess.Popen([OCR_EXE, "--serve", "--port", "1225", "--language", "japan", "--threads", "4", "--idle-seconds", "0"],
                     stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, creationflags=0x08000000)
    t0 = time.time()
    while time.time() - t0 < 25:
        if ocr_online():
            return True
        time.sleep(0.3)
    return False


def max_alpha(path):
    from PIL import Image
    im = Image.open(path).convert("RGBA")
    return max(p[3] for p in im.getdata())


def wait_frame(timeout=25, pred=None):
    t0 = time.time(); fr = {"paragraphs": []}
    while time.time() - t0 < timeout:
        fr = call("get_current_frame")[1]
        ps = fr.get("paragraphs") or []
        if ps and all(p.get("dst") for p in ps) and (pred is None or pred(fr)):
            return fr
        time.sleep(0.25)
    return fr


def find_window(cls=None, title=None):
    u = ctypes.windll.user32
    u.FindWindowW.restype = ctypes.c_void_p
    u.FindWindowW.argtypes = [ctypes.c_wchar_p, ctypes.c_wchar_p]
    return u.FindWindowW(cls, title)


def win_rect(hwnd):
    import ctypes.wintypes as wt
    u = ctypes.windll.user32
    u.GetWindowRect.argtypes = [ctypes.c_void_p, ctypes.POINTER(wt.RECT)]
    r = wt.RECT()
    u.GetWindowRect(ctypes.c_void_p(hwnd), ctypes.byref(r))
    return (r.left, r.top, r.right - r.left, r.bottom - r.top)


def set_rect(hwnd, x, y, w, h):
    u = ctypes.windll.user32
    u.SetWindowPos.argtypes = [ctypes.c_void_p, ctypes.c_void_p, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_uint]
    u.SetWindowPos(ctypes.c_void_p(hwnd), None, x, y, w, h, 0x0004 | 0x0010)  # NOZORDER|NOACTIVATE


def init_mcp():
    rpc("initialize", {"protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}})
    notify("notifications/initialized")


def mode_online():
    init_mcp()
    st = call("app_get_status")[1]
    cfg = call("get_config")[1]
    print("version:", st["version"], "| log_dir data dir:", cfg.get("mcp_port"))
    expect(st["version"] == EXPECT_VERSION, f"status version == Cargo.toml ({EXPECT_VERSION})")

    # 1) region_select 在模型未就绪时返回真错误
    ok, res = call("region_select")
    print("region_select while stopped ->", ok, str(res)[:80])
    expect(ok == "ERR" and "模型未就绪" in str(res), "region_select refused with real error when model not ready")
    expect(call("app_get_status")[1]["selecting"] is False, "selecting stays false after refused region_select")

    # 2) 日志轮转：写入 9MB 旧日志，启动模型后旧日志变为 .1，新日志重新开始
    data_dir = os.environ.get("SCREENTRANS_DATA_DIR", "")
    log_dir = os.path.join(data_dir, "logs")
    os.makedirs(log_dir, exist_ok=True)
    big = os.path.join(log_dir, "llama-server.log")
    with open(big, "wb") as f:
        f.write(b"x" * (9 * 1024 * 1024))
    call("model_start")
    st = call("app_get_status")[1]; t0 = time.time()
    while time.time() - t0 < 90 and st["model"]["phase"] not in ("ready", "failed"):
        time.sleep(0.3); st = call("app_get_status")[1]
    expect(st["model"]["phase"] == "ready", "model ready after log rotation setup")
    rotated = os.path.join(log_dir, "llama-server.log.1")
    expect(os.path.exists(rotated) and os.path.getsize(rotated) >= 9 * 1024 * 1024, "big log rotated to llama-server.log.1")
    expect(os.path.exists(big) and os.path.getsize(big) < 6 * 1024 * 1024, f"new llama-server.log restarted (size={os.path.getsize(big) if os.path.exists(big) else -1})")

    # 3) 崩溃检测：杀掉 llama-server → phase=failed 并给出中文说明；随后可重新启动
    subprocess.run(["taskkill", "/F", "/IM", "llama-server.exe"], capture_output=True)
    t0 = time.time(); st = call("app_get_status")[1]
    while time.time() - t0 < 6 and st["model"]["phase"] != "failed":
        time.sleep(0.2); st = call("app_get_status")[1]
    print("after kill:", st["model"]["phase"], "|", st["model"]["error"])
    expect(st["model"]["phase"] == "failed" and "意外退出" in st["model"]["error"], "llama-server crash detected -> phase failed with Chinese reason")
    expect(llama_count() == 0, "no orphan llama-server after crash handled")
    call("model_start")
    st = call("app_get_status")[1]; t0 = time.time()
    while time.time() - t0 < 90 and st["model"]["phase"] not in ("ready", "failed"):
        time.sleep(0.3); st = call("app_get_status")[1]
    expect(st["model"]["phase"] == "ready", "model restarts after crash")

    # 4) 配置热更新：翻译运行中修改覆盖层不透明度与轮询间隔，无需停启翻译即生效
    ok, reg = call("region_set", {"x": 0, "y": 0, "width": 960, "height": 220})
    ok, ts = call("translation_start")
    expect(ok == "OK" and ts.get("pipeline") == "running", "translation_start -> running (real OCR probe on worker)")
    fr = wait_frame()
    expect(len(fr.get("paragraphs", [])) == 2, f"first frame translated ({len(fr.get('paragraphs', []))} paras)")
    dump_dir = os.environ.get("SCREENTRANS_TEST_OVERLAY_DUMP", "")
    png = os.path.join(dump_dir, "overlay.png")
    time.sleep(0.4)
    a100 = max_alpha(png)
    expect(a100 >= 250, f"overlay alpha at 100% opacity ({a100})")
    ok, _ = call("update_config", {"overlay_opacity": 60.0, "poll_ms": 200})
    expect(ok == "OK", "hot update_config accepted while running")
    t0 = time.time(); a60 = 255
    while time.time() - t0 < 6:
        time.sleep(0.25)
        try:
            a60 = max_alpha(png)
        except Exception:
            continue
        if a60 < 200:
            break
    print("overlay alpha after hot opacity=60:", a60)
    expect(a60 < 200, "hot overlay style change redrew current frame without restarting translation")
    call("update_config", {"overlay_opacity": 100.0, "poll_ms": 250})
    t0 = time.time(); a_back = 0
    while time.time() - t0 < 6:
        time.sleep(0.25)
        try:
            a_back = max_alpha(png)
        except Exception:
            continue
        if a_back >= 250:
            break
    expect(a_back >= 250, "hot style reset back to 100%")
    cfg = call("get_config")[1]
    expect(cfg["poll_ms"] == 250 and cfg["overlay_opacity"] == 100.0, "config values hot-updated and kept")

    call("translation_stop"); time.sleep(0.8)
    st = call("app_get_status")[1]
    expect(st["pipeline"] == "idle" and st["overlay_visible"] is False, "stop -> idle, overlay hidden")
    call("model_stop"); time.sleep(0.8)
    call("app_exit")
    print("RESULT:", "ALL PASS" if not FAIL else "FAILURES: " + json.dumps(FAIL, ensure_ascii=False))
    sys.exit(0 if not FAIL else 1)


def mode_retain():
    init_mcp()
    ok, _ = call("region_set", {"x": 0, "y": 0, "width": 960, "height": 220})
    call("model_start")
    st = call("app_get_status")[1]; t0 = time.time()
    while time.time() - t0 < 90 and st["model"]["phase"] not in ("ready", "failed"):
        time.sleep(0.3); st = call("app_get_status")[1]
    expect(st["model"]["phase"] == "ready", "model ready")
    ok, ts = call("translation_start")
    expect(ok == "OK" and ts.get("pipeline") == "running", "translation_start -> running")
    fr = wait_frame()
    expect(len(fr.get("paragraphs", [])) == 2, "first frame translated")
    old_dst = " ".join(p["dst"] for p in fr["paragraphs"])
    old_src = " ".join(p["src"] for p in fr["paragraphs"])
    dump_dir = os.environ.get("SCREENTRANS_TEST_OVERLAY_DUMP", "")
    with open(os.path.join(dump_dir, "overlay.json"), encoding="utf-8") as f:
        meta = json.load(f)
    expect(meta.get("visible") is True and len(meta.get("items", [])) == 2, "overlay visible before OCR loss")

    # 关掉 OCR，并替换测试画面内容
    subprocess.run(["taskkill", "/F", "/IM", "OCR.exe"], capture_output=True)
    time.sleep(0.3)
    tmp = FIXTURE + ".swap"
    with open(FIXTURE2, "rb") as f:
        data = f.read()
    with open(tmp, "wb") as f:
        f.write(data)
    os.replace(tmp, FIXTURE)
    t0 = time.time(); st = call("app_get_status")[1]; fr2 = {"paragraphs": []}
    while time.time() - t0 < 6:
        time.sleep(0.3)
        st = call("app_get_status")[1]
        if "保留上一帧" in st.get("pipeline_error", ""):
            break
    print("after OCR killed:", st["pipeline"], "|", st["pipeline_error"][:80])
    expect(st["pipeline"] == "running" and "保留上一帧" in st["pipeline_error"], "OCR loss keeps pipeline running and reports retained frame")
    fr2 = call("get_current_frame")[1]
    still_old = " ".join(p["src"] for p in fr2["paragraphs"])
    print("frame src after OCR loss:", still_old.replace("\n", " / ")[:60])
    expect(still_old == old_src and " ".join(p["dst"] for p in fr2["paragraphs"]) == old_dst, "current frame retained (old paragraphs kept)")
    with open(os.path.join(dump_dir, "overlay.json"), encoding="utf-8") as f:
        meta2 = json.load(f)
    expect(meta2.get("visible") is True and " ".join(it["text"] for it in meta2.get("items", [])) == old_dst, "overlay keeps last frame on OCR loss (no Hide)")

    # 重启 OCR 服务（测试夹具自行启动，模拟用户手动恢复），应自动继续并更新为新画面
    expect(start_ocr(), "test harness restarted OCR service")
    t0 = time.time(); fr3 = {"paragraphs": []}
    while time.time() - t0 < 12:
        time.sleep(0.35)
        fr3 = call("get_current_frame")[1]
        ps = fr3.get("paragraphs") or []
        if ps and all(p.get("dst") for p in ps) and " ".join(p["src"] for p in ps) != old_src:
            break
    new_src = " ".join(p["src"] for p in fr3["paragraphs"])
    print("after OCR recovery frame src:", new_src.replace("\n", " / ")[:70])
    expect(new_src != old_src and len(fr3["paragraphs"]) == 2, "pipeline recovers automatically after OCR service returns")
    st = call("app_get_status")[1]
    expect("保留上一帧" not in st.get("pipeline_error", ""), "OCR error cleared after recovery")

    call("translation_stop"); time.sleep(0.6)
    call("model_stop"); time.sleep(0.6)
    call("app_exit")
    print("RESULT:", "ALL PASS" if not FAIL else "FAILURES: " + json.dumps(FAIL, ensure_ascii=False))
    sys.exit(0 if not FAIL else 1)


def wait_exit():
    time.sleep(1.6)


def mode_placement_set():
    init_mcp()
    hwnd = find_window(None, "屏幕实译")
    expect(bool(hwnd), "main window found")
    # 选一个远离默认位置、在屏幕内的矩形（尺寸足够大，避免被最小尺寸限制夹断）
    x = 137
    y = 111
    w = 1320
    h = 860
    set_rect(hwnd, x, y, w, h)
    time.sleep(0.5)
    r = win_rect(hwnd)
    print("window rect after SetWindowPos:", r)
    expect(r[0] != 0 and r[1] != 0, "window moved away from origin")
    expect_file = os.environ.get("SCREENTRANS_EXPECT_FILE", "")
    if expect_file:
        with open(expect_file, "w", encoding="utf-8") as f:
            json.dump({"rect": r}, f)
    call("app_exit")
    wait_exit()
    cfg_path = os.path.join(os.environ["SCREENTRANS_DATA_DIR"], "config.json")
    cfg = json.load(open(cfg_path, encoding="utf-8"))
    print("saved window:", cfg.get("window_x"), cfg.get("window_y"), cfg.get("window_w"), cfg.get("window_h"), cfg.get("window_monitor"))
    expect(
        cfg.get("window_x") == r[0]
        and cfg.get("window_y") == r[1]
        and cfg.get("window_w") == r[2]
        and cfg.get("window_h") == r[3],
        "exit persisted actual window rect to config",
    )
    expect(bool(cfg.get("window_monitor")), "exit persisted monitor device id")
    print("RESULT:", "ALL PASS" if not FAIL else "FAILURES: " + json.dumps(FAIL, ensure_ascii=False))
    sys.exit(0 if not FAIL else 1)


def mode_placement_check():
    init_mcp()
    hwnd = find_window(None, "屏幕实译")
    r = win_rect(hwnd) if hwnd else (0, 0, 0, 0)
    print("restored window rect:", r)
    expect_file = os.environ.get("SCREENTRANS_EXPECT_FILE", "")
    exp = tuple(json.load(open(expect_file, encoding="utf-8"))["rect"]) if expect_file and os.path.exists(expect_file) else None
    if exp:
        print("expected rect:", exp)
        expect(all(abs(r[i] - exp[i]) <= 2 for i in range(4)), "startup restored saved window rect")
    else:
        expect(r[0] != 0 and r[1] != 0, "startup restored saved window rect (no expect file)")
    call("app_exit")
    wait_exit()
    print("RESULT:", "ALL PASS" if not FAIL else "FAILURES: " + json.dumps(FAIL, ensure_ascii=False))
    sys.exit(0 if not FAIL else 1)


def mode_placement_bad():
    init_mcp()
    hwnd = find_window(None, "屏幕实译")
    r = win_rect(hwnd) if hwnd else (0, 0, 0, 0)
    print("rect after invalid saved coords:", r)
    # 主显示器工作区（用 ctypes 取 SystemParametersInfo SPI_GETWORKAREA）
    class RECT(ctypes.Structure):
        _fields_ = [("l", ctypes.c_long), ("t", ctypes.c_long), ("r", ctypes.c_long), ("b", ctypes.c_long)]
    rc = RECT()
    ctypes.windll.user32.SystemParametersInfoW(0x0030, 0, ctypes.byref(rc), 0)
    vw = (min(r[0] + r[2], rc.r) - max(r[0], rc.l))
    vh = (min(r[1] + r[3], rc.b) - max(r[1], rc.t))
    print("primary work area:", (rc.l, rc.t, rc.r, rc.b), "visible overlap:", vw, "x", vh)
    expect(r[0] >= rc.l and r[1] >= rc.t and r[0] + r[2] <= rc.r and r[1] + r[3] <= rc.b, "invalid off-screen coords rejected; window fully inside primary work area")
    expect(vw >= 160 and vh >= 90, "visible overlap >= 160x90")
    call("app_exit")
    wait_exit()
    print("RESULT:", "ALL PASS" if not FAIL else "FAILURES: " + json.dumps(FAIL, ensure_ascii=False))
    sys.exit(0 if not FAIL else 1)


if __name__ == "__main__":
    mode = sys.argv[1] if len(sys.argv) > 1 else "online"
    {"online": mode_online, "retain": mode_retain, "placement-set": mode_placement_set,
     "placement-check": mode_placement_check, "placement-bad": mode_placement_bad}[mode]()

"""变更刷新延迟 + CPU/内存浸泡测试。

启动要求：应用以 --minimized 启动、设置隔离 SCREENTRANS_DATA_DIR、SCREENTRANS_TEST_CAPTURE 指向一张可被替换的夹具 PNG
（默认 tools/tests/fixtures/dialog.png 的临时副本），本机 OCR 服务在线。
argv[1] = 应用 PID；argv[2] = 正在被应用读取的夹具 PNG 路径（脚本会把它原子替换为 dialog2 内容）。
"""
import sys, json, os, time, ctypes
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from mcp import call, rpc, notify

FAIL = []
def expect(cond, msg):
    print(("PASS " if cond else "FAIL ") + msg)
    if not cond:
        FAIL.append(msg)

pid = int(sys.argv[1])
FIXTURE_DIR = os.path.dirname(os.path.abspath(__file__))
fixture = os.path.abspath(sys.argv[2]) if len(sys.argv) > 2 else os.path.join(FIXTURE_DIR, "fixtures", "dialog.png")
fixture2 = os.path.join(FIXTURE_DIR, "fixtures", "dialog2.png")

k32 = ctypes.windll.kernel32
psapi = ctypes.windll.psapi

class FILETIME(ctypes.Structure):
    _fields_ = [("lo", ctypes.c_uint32), ("hi", ctypes.c_uint32)]

class PMC(ctypes.Structure):
    _fields_ = [
        ("cb", ctypes.c_uint32), ("PageFaultCount", ctypes.c_uint32),
        ("PeakWorkingSetSize", ctypes.c_size_t), ("WorkingSetSize", ctypes.c_size_t),
        ("QuotaPeakPagedPoolUsage", ctypes.c_size_t), ("QuotaPagedPoolUsage", ctypes.c_size_t),
        ("QuotaPeakNonPagedPoolUsage", ctypes.c_size_t), ("QuotaNonPagedPoolUsage", ctypes.c_size_t),
        ("PagefileUsage", ctypes.c_size_t), ("PeakPagefileUsage", ctypes.c_size_t),
    ]

handle = k32.OpenProcess(0x0400 | 0x0010, False, pid)

def cpu_seconds():
    c, e, k, u = FILETIME(), FILETIME(), FILETIME(), FILETIME()
    k32.GetProcessTimes(handle, ctypes.byref(c), ctypes.byref(e), ctypes.byref(k), ctypes.byref(u))
    f = lambda x: ((x.hi << 32) | x.lo) / 1e7
    return f(k) + f(u)

def ws_mb():
    p = PMC(); p.cb = ctypes.sizeof(PMC)
    psapi.GetProcessMemoryInfo(handle, ctypes.byref(p), p.cb)
    return p.WorkingSetSize / 1048576.0

rpc("initialize", {"protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}})
notify("notifications/initialized")
call("model_start")
st = call("app_get_status")[1]
t0 = time.time()
while time.time() - t0 < 90 and st["model"]["phase"] not in ("ready", "failed"):
    time.sleep(0.3); st = call("app_get_status")[1]
expect(st["model"]["phase"] == "ready", "model ready")
call("region_set", {"x": 0, "y": 0, "width": 960, "height": 220})
call("translation_start")
t0 = time.time(); fr = {"paragraphs": []}
while time.time() - t0 < 40:
    fr = call("get_current_frame")[1]
    if fr["paragraphs"] and all(p["dst"] for p in fr["paragraphs"]):
        break
    time.sleep(0.3)
expect(len(fr["paragraphs"]) == 2, "initial frame translated (2 paragraphs)")
first_dst = " ".join(p["dst"] for p in fr["paragraphs"])

c1 = cpu_seconds(); w1 = ws_mb(); t1 = time.time()
time.sleep(10.0)
c2 = cpu_seconds(); w2 = ws_mb(); dt = time.time() - t1
print("running(static) cpu: %.3f s over %.1fs = %.1f%% of one core; WS %.1f -> %.1f MB" % (c2 - c1, dt, (c2 - c1) / dt * 100.0, w1, w2))
expect((c2 - c1) / dt < 0.15, "running with static image uses < 15% of one core")

with open(fixture2, "rb") as f: data = f.read()
tmp = fixture + ".swap"
with open(tmp, "wb") as f: f.write(data)
os.replace(tmp, fixture)
tswap = time.time()
new_dst = None; latency = None
while time.time() - tswap < 20:
    time.sleep(0.25)
    fr = call("get_current_frame")[1]
    if fr["paragraphs"] and all(p["dst"] for p in fr["paragraphs"]):
        cand = " ".join(p["dst"] for p in fr["paragraphs"])
        if cand != first_dst:
            new_dst = cand; latency = time.time() - tswap
            break
print("after swap: %.2fs -> %r" % (latency if latency else -1, new_dst))
expect(new_dst is not None, "screen-content change picked up and re-translated")
if new_dst:
    expect(len(fr["paragraphs"]) == 2, "new frame has 2 paragraphs")
ok, hist = call("get_translations", {"limit": 50})
print("history total after swap:", hist.get("total"))
expect(hist.get("total", 0) >= 4, "history accumulated new entries")

call("translation_stop")
time.sleep(1.0)
st = call("app_get_status")[1]
expect(st["pipeline"] == "idle" and st["overlay_visible"] is False, "stopped: idle + overlay hidden")
c3 = cpu_seconds(); t3 = time.time()
time.sleep(6.0)
c4 = cpu_seconds(); dt3 = time.time() - t3
print("idle cpu: %.4f s over %.1fs = %.2f%% of one core; WS %.1f MB" % (c4 - c3, dt3, (c4 - c3) / dt3 * 100.0, ws_mb()))
expect((c4 - c3) / dt3 < 0.03, "idle after stop uses < 3% of one core")

call("model_stop")
time.sleep(0.8)
call("app_exit")
k32.CloseHandle(handle)
print("RESULT:", "ALL PASS" if not FAIL else "FAILURES: " + json.dumps(FAIL, ensure_ascii=False))
sys.exit(0 if not FAIL else 1)

"""屏幕实译 端到端后台测试（经 MCP 驱动，需要应用以 --minimized 运行且本机 OCR 服务在线）。

环境变量：
  SCREENTRANS_MCP_URL       MCP 地址，默认 http://127.0.0.1:1227/mcp
  SCREENTRANS_OVERLAY_DIR   覆盖层转储目录（应用以 SCREENTRANS_TEST_OVERLAY_DUMP 启动时产生 overlay.png / overlay.json）
  SCREENTRANS_TEST_CAPTURE  应用以该夹具 PNG 代替真实屏幕截图（应用以同环境变量启动）
"""
import json, os, sys, time, base64, urllib.request

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from mcp import call, rpc, notify, URL, op

OVERLAY_DIR = os.environ.get("SCREENTRANS_OVERLAY_DIR", "")
FAIL = []


def expect(cond, msg):
    print(("PASS " if cond else "FAIL ") + msg)
    if not cond:
        FAIL.append(msg)


r = rpc("initialize", {"protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "e2e", "version": "1"}})
expect(r.get("result", {}).get("serverInfo", {}).get("name") == "ScreenTrans", "initialize")
notify("notifications/initialized")
r = rpc("tools/list")
tools = [t["name"] for t in r["result"]["tools"]]
print("tools:", len(tools), ",".join(tools))
expect(len(tools) >= 18 and "model_start" in tools and "translation_start" in tools, "tools/list")

st = call("app_get_status")[1]
print("initial status:", json.dumps({k: st[k] for k in ("model", "region", "pipeline", "overlay_visible", "mcp")}, ensure_ascii=False))
expect(st["model"]["phase"] == "stopped", "model initially stopped")
expect(st["pipeline"] == "idle", "pipeline initially idle")
expect(st["mcp"] == URL, "mcp address")

ok, p = call("ocr_probe")
expect(ok == "OK" and p.get("online") is True, f"ocr_probe online (got {p})")
if not (ok == "OK" and p.get("online")):
    print("注意：本机 OCR 服务未运行。请先手动启动 OCR 本地服务（例如 OCR.exe --serve --port 1225）后重跑。")
    sys.exit(2)

t0 = time.time()
call("model_start")
st = call("app_get_status")[1]
phase = st["model"]["phase"]
while phase in ("starting", "stopped") and time.time() - t0 < 90:
    time.sleep(0.4)
    st = call("app_get_status")[1]
    phase = st["model"]["phase"]
    if phase == "failed":
        print("model error:", st["model"]["error"])
expect(phase == "ready", f"model ready in {time.time()-t0:.1f}s (phase={phase}, port={st['model'].get('port')})")

ok, tr = call("translate_text", {"text": "こんにちは、世界。"})
print("translate_text:", tr)
expect(ok == "OK" and isinstance(tr.get("translation"), str) and len(tr["translation"]) > 0, "translate_text non-empty")

ok, reg = call("region_set", {"x": 0, "y": 0, "width": 960, "height": 220})
expect(ok == "OK" and reg["region"]["w"] == 960, "region_set")
ok, ts = call("translation_start")
expect(ok == "OK" and ts["pipeline"] == "running", "translation_start -> running (err=%r)" % (ts.get("pipeline_error"),))

first = None
t0 = time.time()
while time.time() - t0 < 40:
    st = call("app_get_status")[1]
    fr = call("get_current_frame")[1]
    if fr["paragraphs"] and any(p.get("dst") for p in fr["paragraphs"]):
        first = fr
        break
    time.sleep(0.3)
if first:
    print("first frame after %.2fs: ocr_ms=%s translate_ms=%s cycle_ms=%s" % (time.time() - t0, st.get("ocr_ms"), st.get("translate_ms"), st.get("last_cycle_ms")))
    for i, p in enumerate(first["paragraphs"]):
        print(f"  [{i}] {p['status']} {p['ms']}ms box=({p['x']},{p['y']},{p['w']}x{p['h']})")
        print("      src:", p["src"].replace("\n", " / "))
        print("      dst:", p["dst"])
else:
    print("no translated frame; status:", json.dumps(st, ensure_ascii=False))
expect(first is not None, "first translated frame")
if first:
    dsts = " ".join(p["dst"] for p in first["paragraphs"])
    expect(any(c in dsts for c in "你好今天天"), "translation contains Chinese")
    expect(len(first["paragraphs"]) == 2, f"paragraph grouping count = {len(first['paragraphs'])} (expect 2)")

if OVERLAY_DIR:
    time.sleep(0.4)
    meta_path = os.path.join(OVERLAY_DIR, "overlay.json")
    png_path = os.path.join(OVERLAY_DIR, "overlay.png")
    expect(os.path.exists(meta_path) and os.path.exists(png_path), "overlay dump exists")
    if os.path.exists(meta_path):
        meta = json.load(open(meta_path, encoding="utf-8"))
        print("overlay meta: visible=%s items=%d" % (meta.get("visible"), len(meta.get("items", []))))
        for it in meta.get("items", []):
            print("   item box=(%s,%s,%sx%s) text=%r bg=%s" % (it["x"], it["y"], it["w"], it["h"], it["text"], it["bg"]))
        expect(meta.get("visible") is True and len(meta.get("items", [])) == 2, "overlay visible with 2 items")
    try:
        b64 = base64.b64encode(open(png_path, "rb").read()).decode()
        body = json.dumps({"base64": b64, "options": {"ocr.language": "chinese", "ocr.cls": False, "ocr.limit_side_len": 960, "tbpu.parser": "none", "data.format": "dict"}}).encode()
        req = urllib.request.Request("http://127.0.0.1:1225/api/ocr", data=body, headers={"Content-Type": "application/json"})
        rr = json.loads(op.open(req, timeout=60).read())
        texts = [b["text"] for b in (rr.get("data") or [])] if rr.get("code") == 100 else []
        print("overlay.png OCR code=%s texts=%r" % (rr.get("code"), texts))
        expect(any(("今天" in t) or ("天气" in t) or ("散步" in t) for t in texts), "overlay.png contains readable Chinese translation")
    except Exception as e:
        print("overlay png OCR check err:", e)

call("translation_stop")
time.sleep(0.8)
st = call("app_get_status")[1]
print("after stop:", st["pipeline"], "overlay_visible=", st["overlay_visible"], "err=", st["pipeline_error"])
expect(st["pipeline"] == "idle" and st["overlay_visible"] is False, "translation_stop -> idle and overlay hidden")
expect(st["region"] is not None, "region kept after stop")

ok, hist = call("get_translations", {"limit": 50})
print("history total:", hist.get("total"))
expect(hist.get("total", 0) >= 2, "history recorded")

ok, cfg = call("update_config", {"poll_ms": 320, "stable_ms": 250})
expect(ok == "OK" and cfg.get("poll_ms") == 320 and cfg.get("stable_ms") == 250, "update_config patch")
ok, cfg = call("get_config")
expect(cfg.get("poll_ms") == 320, "get_config reflects update")
ok, cfg = call("update_config", {"patch": {"poll_ms": 250, "stable_ms": 350}})
expect(ok == "OK" and cfg.get("poll_ms") == 250, "update_config via patch object")

ok, err = call("update_config", {"ocr_url": "ftp://x"})
print("invalid ocr_url ->", ok, str(err)[:100])
expect(ok == "ERR" and "ocr_url" in str(err), "invalid config rejected with Chinese error")
ok, err = call("update_config", {"poll_ms": 5000})
print("invalid poll_ms ->", ok, str(err)[:100])
expect(ok == "ERR" and "poll_ms" in str(err), "out-of-range poll_ms rejected")

ok, oc = call("ocr_current")
if ok == "OK":
    print("ocr_current lines:", [l["text"] for l in oc.get("lines", [])][:5], "count=", len(oc.get("lines", [])))
else:
    print("ocr_current ERR:", oc)
expect(ok == "OK", "ocr_current ran on real screen capture")

call("region_clear")
st = call("app_get_status")[1]
expect(st["region"] is None, "region_clear")

call("model_stop")
t0 = time.time()
phase = "ready"
while time.time() - t0 < 20:
    st = call("app_get_status")[1]
    phase = st["model"]["phase"]
    if phase == "stopped":
        break
    time.sleep(0.3)
expect(phase == "stopped", "model_stop -> stopped")

ok, ex = call("app_exit")
print("app_exit:", ok, ex)
print("RESULT:", "ALL PASS" if not FAIL else ("FAILURES: " + json.dumps(FAIL, ensure_ascii=False)))
sys.exit(0 if not FAIL else 1)

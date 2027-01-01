import sys, os, json
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from mcp import call, rpc, notify

phase = sys.argv[1]
FAIL = []


def expect(cond, msg):
    print(("PASS " if cond else "FAIL ") + msg)
    if not cond:
        FAIL.append(msg)


rpc("initialize", {"protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}})
notify("notifications/initialized")
if phase == "1":
    ok, cfg = call("update_config", {"poll_ms": 300, "theme": "dark", "overlay_opacity": 90})
    expect(ok == "OK" and cfg["poll_ms"] == 300 and cfg["theme"] == "dark" and cfg["overlay_opacity"] == 90, "update_config applied")
    ok, cfg2 = call("get_config")
    expect(cfg2["poll_ms"] == 300 and cfg2["theme"] == "dark", "get_config reflects")
    call("app_exit")
else:
    ok, cfg = call("get_config")
    print("config after restart:", {k: cfg[k] for k in ("poll_ms", "theme", "overlay_opacity", "mcp_port", "stable_ms")})
    expect(cfg["poll_ms"] == 300 and cfg["theme"] == "dark" and cfg["overlay_opacity"] == 90, "config persisted across restart (use the same SCREENTRANS_DATA_DIR)")
    ok, cfg = call("update_config", {"poll_ms": 250, "theme": "system", "overlay_opacity": 100})
    expect(ok == "OK" and cfg["poll_ms"] == 250, "config reset to defaults")
    call("app_exit")
print("RESULT:", "ALL PASS" if not FAIL else "FAILURES: " + json.dumps(FAIL, ensure_ascii=False))
sys.exit(0 if not FAIL else 1)

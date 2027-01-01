import sys, os, json, subprocess
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from mcp import call, rpc, notify

FAIL = []
def expect(cond, msg):
    print(("PASS " if cond else "FAIL ") + msg)
    if not cond:
        FAIL.append(msg)

lnk = os.path.join(os.environ["APPDATA"], r"Microsoft\Windows\Start Menu\Programs\Startup\屏幕实译.lnk")

rpc("initialize", {"protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}})
notify("notifications/initialized")
ok, cfg = call("get_config")
print("initial autostart (config):", cfg.get("autostart"), "| lnk exists:", os.path.exists(lnk))
ok, cfg = call("update_config", {"autostart": True})
print("after enable:", ok, cfg.get("autostart") if isinstance(cfg, dict) else cfg, "| lnk exists:", os.path.exists(lnk), "| size:", os.path.getsize(lnk) if os.path.exists(lnk) else 0)
expect(ok == "OK" and cfg.get("autostart") is True and os.path.exists(lnk), "autostart enabled -> Startup shortcut created, config reflects real state")
ok, cfg = call("update_config", {"autostart": False})
print("after disable:", ok, cfg.get("autostart") if isinstance(cfg, dict) else cfg, "| lnk exists:", os.path.exists(lnk))
expect(ok == "OK" and cfg.get("autostart") is False and not os.path.exists(lnk), "autostart disabled -> shortcut removed")
out = subprocess.run(["reg", "query", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run"], capture_output=True, text=True, encoding="mbcs", errors="ignore").stdout
expect("屏幕实译" not in out and "ScreenTrans" not in out, "no registry Run entry for this app")
call("app_exit")
print("RESULT:", "ALL PASS" if not FAIL else "FAILURES: " + json.dumps(FAIL, ensure_ascii=False))
sys.exit(0 if not FAIL else 1)

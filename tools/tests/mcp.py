import json, os, sys, time, urllib.request

URL = os.environ.get("SCREENTRANS_MCP_URL", "http://127.0.0.1:1227/mcp")
op = urllib.request.build_opener(urllib.request.ProxyHandler({}))
_id = [0]


def rpc(method, params=None, timeout=90):
    _id[0] += 1
    body = {"jsonrpc": "2.0", "id": _id[0], "method": method}
    if params is not None:
        body["params"] = params
    req = urllib.request.Request(URL, data=json.dumps(body).encode(), headers={"Content-Type": "application/json"})
    return json.loads(op.open(req, timeout=timeout).read())


def notify(method):
    body = {"jsonrpc": "2.0", "method": method}
    req = urllib.request.Request(URL, data=json.dumps(body).encode(), headers={"Content-Type": "application/json"})
    try:
        op.open(req, timeout=10).read()
    except Exception as e:
        print("notification response:", e)


def call(name, args=None):
    r = rpc("tools/call", {"name": name, "arguments": args or {}})
    if "error" in r:
        return ("ERR", r["error"])
    res = r.get("result", {})
    if res.get("isError"):
        return ("ERR", res["content"][0]["text"])
    return ("OK", res.get("structuredContent"))

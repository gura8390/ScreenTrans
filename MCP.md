# 屏幕实译 MCP 接入说明

- 传输：**Streamable HTTP**（仅绑定 `127.0.0.1`）
- 地址：`http://127.0.0.1:1227/mcp`（端口可在「设置 → 本地服务」修改，默认 1227）
- 协议：MCP `2025-03-26`（JSON-RPC 2.0；支持 `initialize`、`notifications/initialized`、`ping`、`tools/list`、`tools/call`）
- 启动：运行 `ScreenTrans.exe` 后自动监听；`--no-mcp` 可关闭；`--minimized` 隐藏启动。

## 客户端配置示例

```json
{
  "mcpServers": {
    "screentrans": {
      "url": "http://127.0.0.1:1227/mcp"
    }
  }
}
```

## 工具清单

| 工具 | 参数 | 说明 |
| --- | --- | --- |
| `app_get_status` | 无 | 总体状态：模型 phase/port、OCR 在线状态、选区、流水线、覆盖层、MCP 地址、计数等 |
| `model_start` | 无 | 启动本地模型（llama-server + zhiyi-ime-translator-0.5B），对应「启动模型」按钮 |
| `model_stop` | 无 | 关闭模型进程，对应「关闭模型」按钮 |
| `region_select` | 无 | 进入屏幕拖选模式（遮罩出现，由用户拖动），对应「选择区域」按钮 |
| `region_set` | `x,y,width,height`（整数，物理像素） | 直接设置翻译区域，不经过鼠标拖选 |
| `region_clear` | 无 | 清除区域；若正在翻译则先停止并隐藏覆盖层 |
| `translation_start` | 无 | 开始实时翻译；要求模型就绪、已有区域，且本机 OCR HTTP 服务在线（只探测，不启动 OCR） |
| `translation_stop` | 无 | 停止实时翻译并隐藏覆盖层，保留区域与模型 |
| `get_translations` | `limit`（1–10000，默认 100） | 读取译文记录（时间、原文、译文、区域） |
| `get_current_frame` | 无 | 最近一次识别到的段落（原文、译文、矩形、状态、耗时） |
| `translate_text` | `text`，可选 `history` | 直接调用翻译引擎翻译一段日文 |
| `ocr_probe` | 无 | 探测 `http://127.0.0.1:1225/api/ocr/get_options` 是否可用 |
| `ocr_current` | 无 | 对当前区域截屏并 OCR 一次，返回文本行与坐标 |
| `get_config` | 无 | 读取全部配置 |
| `update_config` | 任意配置键值（或 `{"patch":{...}}`） | 局部更新配置并校验、持久化；字段名同 `get_config` 返回键 |
| `window_show` / `window_hide` | 无 | 显示并聚焦主窗口 / 隐藏到托盘 |
| `app_exit` | 无 | 退出应用（停止模型、隐藏覆盖层、移除托盘图标） |

## 典型调用流程（curl）

```bash
# 1) initialize
curl -s -X POST http://127.0.0.1:1227/mcp -H "Content-Type: application/json" -d "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2025-03-26\",\"capabilities\":{},\"clientInfo\":{\"name\":\"curl\",\"version\":\"1\"}}}"

# 2) tools/list
curl -s -X POST http://127.0.0.1:1227/mcp -H "Content-Type: application/json" -d "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}"

# 3) 启动模型
curl -s -X POST http://127.0.0.1:1227/mcp -H "Content-Type: application/json" -d "{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"tools/call\",\"params\":{\"name\":\"model_start\",\"arguments\":{}}}"

# 4) 轮询状态直到 model.phase == ready
curl -s -X POST http://127.0.0.1:1227/mcp -H "Content-Type: application/json" -d "{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"tools/call\",\"params\":{\"name\":\"app_get_status\",\"arguments\":{}}}"

# 5) 设置区域（物理像素）→ 开始翻译
curl -s -X POST http://127.0.0.1:1227/mcp -H "Content-Type: application/json" -d "{\"jsonrpc\":\"2.0\",\"id\":5,\"method\":\"tools/call\",\"params\":{\"name\":\"region_set\",\"arguments\":{\"x\":100,\"y\":600,\"width\":900,\"height\":180}}}"
curl -s -X POST http://127.0.0.1:1227/mcp -H "Content-Type: application/json" -d "{\"jsonrpc\":\"2.0\",\"id\":6,\"method\":\"tools/call\",\"params\":{\"name\":\"translation_start\",\"arguments\":{}}}"

# 6) 读取当前帧译文
curl -s -X POST http://127.0.0.1:1227/mcp -H "Content-Type: application/json" -d "{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"tools/call\",\"params\":{\"name\":\"get_current_frame\",\"arguments\":{}}}"

# 7) 停止翻译 / 关闭模型
curl -s -X POST http://127.0.0.1:1227/mcp -H "Content-Type: application/json" -d "{\"jsonrpc\":\"2.0\",\"id\":8,\"method\":\"tools/call\",\"params\":{\"name\":\"translation_stop\",\"arguments\":{}}}"
curl -s -X POST http://127.0.0.1:1227/mcp -H "Content-Type: application/json" -d "{\"jsonrpc\":\"2.0\",\"id\":9,\"method\":\"tools/call\",\"params\":{\"name\":\"model_stop\",\"arguments\":{}}}"
```

`tools/call` 返回标准结构：`result.content[0].text`（JSON 字符串）、`result.structuredContent`（同值对象）、`result.isError`；错误时 `isError=true`，`content[0].text` 以 `[错误]` 开头。

## 说明

- `model_start` 立即返回，模型加载完成前 `app_get_status.model.phase` 为 `starting`；加载完成后变为 `ready`（失败为 `failed`，`model.error` 给出原因）。
- `translation_start` 前必须先有模型（`ready`）与区域；OCR 服务必须已由用户手动启动。`start` 会先探测 OCR：不在线时不会进入 `running`，并把原因写入 `pipeline_error`。
- 本程序不会启动或结束 OCR 进程。
- 通过 `update_config` 修改 `mcp_enabled` / `mcp_port` 后，MCP 服务会在当前响应发出后自动按新配置重启。

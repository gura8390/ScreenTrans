param(
    [string]$Exe = "",
    [int]$McpPort = 1227,
    [string]$OcrUrl = "http://127.0.0.1:1225",
    [switch]$KeepTemp
)

$ErrorActionPreference = 'Stop'
$root = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..\..')).Path
if (-not $Exe) {
    $cand = Join-Path $root 'target\release\ScreenTrans.exe'
    if (-not (Test-Path -LiteralPath $cand)) { $cand = Join-Path $root 'target\debug\ScreenTrans.exe' }
    $Exe = $cand
}
if (-not (Test-Path -LiteralPath $Exe)) { throw "找不到程序：$Exe（先运行 tools\build.ps1 -Release）" }

# 本测试不会启动 OCR 服务；先确认它已经在运行
try {
    $r = Invoke-WebRequest -Uri "$OcrUrl/api/ocr/get_options" -TimeoutSec 2 -UseBasicParsing
    if ($r.StatusCode -ne 200) { throw "status $($r.StatusCode)" }
} catch {
    throw "本机 OCR 服务未运行（$OcrUrl）。请先手动启动（例如 OCR.exe --serve --port 1225），本测试与应用都不会代为启动 OCR。"
}

$temp = Join-Path $env:TEMP ("ScreenTrans-e2e-" + [guid]::NewGuid().ToString('N').Substring(0, 8))
$fixtureDir = Join-Path $temp 'fixture'
$overlayDir = Join-Path $temp 'overlay'
$dataDir = Join-Path $temp 'data'
New-Item -ItemType Directory -Path $fixtureDir, $overlayDir, $dataDir -Force | Out-Null
Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'fixtures\dialog.png') -Destination (Join-Path $fixtureDir 'dialog.png') -Force

$env:SCREENTRANS_DATA_DIR = $dataDir
$env:SCREENTRANS_TEST_CAPTURE = Join-Path $fixtureDir 'dialog.png'
$env:SCREENTRANS_TEST_OVERLAY_DUMP = $overlayDir
$env:SCREENTRANS_OVERLAY_DIR = $overlayDir
$env:SCREENTRANS_MCP_URL = "http://127.0.0.1:$McpPort/mcp"

Write-Host "[e2e] 启动 $Exe --minimized（隔离数据目录：$dataDir）"
$p = Start-Process -FilePath $Exe -ArgumentList '--minimized' -PassThru
Start-Sleep -Milliseconds 1400
$py = $null
$code = 1
try {
    & python (Join-Path $PSScriptRoot 'e2e.py')
    $code = $LASTEXITCODE
} finally {
    for ($i = 0; $i -lt 50; $i++) { if ($p.HasExited) { break }; Start-Sleep -Milliseconds 200 }
    $exited = $p.HasExited
    if (-not $exited) { Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue }
    Write-Host "[e2e] 应用自行退出：$exited"
    $leftover = (Get-Process llama-server -ErrorAction SilentlyContinue | Measure-Object).Count
    Write-Host "[e2e] 遗留 llama-server 进程数：$leftover"
    if (-not $KeepTemp -and (Test-Path -LiteralPath $temp)) { Remove-Item -LiteralPath $temp -Recurse -Force -ErrorAction SilentlyContinue }
}
if ($code -ne 0) { throw "e2e 测试失败（退出码 $code）" }
Write-Host "[e2e] 通过"

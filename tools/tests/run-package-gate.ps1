param(
    [switch]$KeepTemp
)

# 打包门禁：把 dist\ScreenTrans-<版本>-win-x64.zip 解压到仓库外的独立任务目录，
# 用解压后的 exe 直接跑 E2E（不依赖源码目录的 runtime/，消除 ../../runtime 假阳性）。
# 任务目录按工作区规范放在 <工作区>\_tasks\ScreenTrans\gate-<task-id>\ 并带 manifest.json（cleanup=auto）。
# 前置条件：本机 OCR 服务已手动启动（127.0.0.1:1225）；本脚本不会启动 OCR。

$ErrorActionPreference = 'Stop'
$root = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..\..')).Path
$version = (Select-String -LiteralPath (Join-Path $root 'Cargo.toml') -Pattern '^version\s*=\s*"([^"]+)"').Matches[0].Groups[1].Value
$zip = Join-Path $root "dist\ScreenTrans-$version-win-x64.zip"
if (-not (Test-Path -LiteralPath $zip)) { throw "找不到打包产物：$zip（先运行 tools\build.ps1 -Release -Package）" }

# 任务临时材料目录：工作区 _tasks（存在时）优先，否则回退系统 TEMP（仓库被克隆到工作区外时）
$workspace = Split-Path -Parent $root
$workRoot = if (Test-Path -LiteralPath (Join-Path $workspace '_tasks')) { Join-Path $workspace '_tasks\ScreenTrans' } else { $env:TEMP }
New-Item -ItemType Directory -Path $workRoot -Force | Out-Null
$taskId = 'gate-' + (Get-Date -Format 'yyyyMMdd-HHmmss') + '-' + [guid]::NewGuid().ToString('N').Substring(0, 4)
$temp = Join-Path $workRoot $taskId
New-Item -ItemType Directory -Path $temp -Force | Out-Null
$manifest = @{
    project    = 'ScreenTrans'
    purpose    = '打包门禁：解压发布 zip 到仓库外任务目录并运行 E2E'
    created_at = (Get-Date).ToString('s')
    cleanup    = 'auto'
} | ConvertTo-Json
Set-Content -LiteralPath (Join-Path $temp 'manifest.json') -Value $manifest -Encoding UTF8

try {
    Expand-Archive -LiteralPath $zip -DestinationPath $temp -Force
    $pkg = Join-Path $temp 'ScreenTrans'
    $exe = Join-Path $pkg 'ScreenTrans.exe'
    if (-not (Test-Path -LiteralPath $exe)) { throw "包内缺少 ScreenTrans.exe：$pkg" }
    if (-not (Test-Path -LiteralPath (Join-Path $pkg 'runtime\models\zhiyi-mt-v5-1226-Q4_K_M.gguf'))) { throw '包内缺少 runtime\models\*.gguf（层级错误）' }
    if (-not (Test-Path -LiteralPath (Join-Path $pkg 'runtime\llama-vulkan\llama-server.exe'))) { throw '包内缺少 runtime\llama-vulkan\llama-server.exe（层级错误）' }
    Write-Host "[门禁] 任务目录：$temp（仓库外）→ 运行 $exe"
    Remove-Item Env:SCREENTRANS_TEST_CAPTURE -ErrorAction SilentlyContinue
    Remove-Item Env:SCREENTRANS_TEST_OVERLAY_DUMP -ErrorAction SilentlyContinue
    & powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $PSScriptRoot 'run-e2e.ps1') -Exe $exe
    if ($LASTEXITCODE -ne 0) { throw "解压包 E2E 失败（退出码 $LASTEXITCODE）" }
    Write-Host '[门禁] 通过：解压包可在仓库外独立运行（模型/运行时/翻译/覆盖层全链路）'
} finally {
    if (-not $KeepTemp -and (Test-Path -LiteralPath $temp)) {
        $resolved = (Resolve-Path -LiteralPath $temp).Path
        if ($resolved.StartsWith($workRoot) -and $resolved -match 'ScreenTrans[\\/](gate-\d{8}-\d{6}-[0-9a-f]{4})$') {
            Remove-Item -LiteralPath $resolved -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
}

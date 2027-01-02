param(
    [switch]$KeepTemp
)

# 打包门禁：把 dist\ScreenTrans-<版本>-win-x64.zip 解压到仓库外的独立临时目录，
# 用解压后的 exe 直接跑 E2E（不依赖源码目录的 runtime/，消除 ../../runtime 假阳性）。
# 前置条件：本机 OCR 服务已手动启动（127.0.0.1:1225）；本脚本不会启动 OCR。

$ErrorActionPreference = 'Stop'
$root = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..\..')).Path
$version = (Select-String -LiteralPath (Join-Path $root 'Cargo.toml') -Pattern '^version\s*=\s*"([^"]+)"').Matches[0].Groups[1].Value
$zip = Join-Path $root "dist\ScreenTrans-$version-win-x64.zip"
if (-not (Test-Path -LiteralPath $zip)) { throw "找不到打包产物：$zip（先运行 tools\build.ps1 -Release -Package）" }

$temp = Join-Path $env:TEMP ("ScreenTrans-gate-" + [guid]::NewGuid().ToString('N').Substring(0, 8))
if ((Resolve-Path -LiteralPath $temp -ErrorAction SilentlyContinue) -and -not $temp.StartsWith($env:TEMP)) { throw '临时目录异常' }
New-Item -ItemType Directory -Path $temp -Force | Out-Null
$failed = $false
try {
    Expand-Archive -LiteralPath $zip -DestinationPath $temp -Force
    $pkg = Join-Path $temp 'ScreenTrans'
    $exe = Join-Path $pkg 'ScreenTrans.exe'
    if (-not (Test-Path -LiteralPath $exe)) { throw "包内缺少 ScreenTrans.exe：$pkg" }
    if (-not (Test-Path -LiteralPath (Join-Path $pkg 'runtime\models\zhiyi-mt-v5-1226-Q4_K_M.gguf'))) { throw '包内缺少 runtime\models\*.gguf（层级错误）' }
    if (-not (Test-Path -LiteralPath (Join-Path $pkg 'runtime\llama-vulkan\llama-server.exe'))) { throw '包内缺少 runtime\llama-vulkan\llama-server.exe（层级错误）' }
    Write-Host "[门禁] 解压目录：$temp（仓库外）→ 运行 $exe"
    # 清空会干扰解析的源码树环境，保证 exe 只能从自己的 runtime\ 查找资源
    Remove-Item Env:SCREENTRANS_TEST_CAPTURE -ErrorAction SilentlyContinue
    Remove-Item Env:SCREENTRANS_TEST_OVERLAY_DUMP -ErrorAction SilentlyContinue
    & powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $PSScriptRoot 'run-e2e.ps1') -Exe $exe
    if ($LASTEXITCODE -ne 0) { throw "解压包 E2E 失败（退出码 $LASTEXITCODE）" }
    Write-Host '[门禁] 通过：解压包可在仓库外独立运行（模型/运行时/翻译/覆盖层全链路）'
} catch {
    $failed = $true
    throw
} finally {
    if (-not $KeepTemp -and (Test-Path -LiteralPath $temp)) {
        $resolved = (Resolve-Path -LiteralPath $temp).Path
        if ($resolved.StartsWith($env:TEMP) -and $resolved -match 'ScreenTrans-gate-') {
            Remove-Item -LiteralPath $resolved -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
}

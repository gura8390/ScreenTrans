param(
    [string]$LlamaBuild = "b13865",
    [string]$ModelRepo = "zhiyi-ime/zhiyi-ime-translator-0.5B",
    [string]$ModelFile = "zhiyi-mt-v5-1226-Q4_K_M.gguf",
    [string]$ModelSha256 = "33aa67c7abf3b9edf1e61383921c9e39bc7b1653de999ce1a47beda275c9e309",
    [long]$ModelBytes = 321517856,
    [string]$Proxy = "",
    [switch]$Force
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$runtime = Join-Path $projectRoot 'runtime'
New-Item -ItemType Directory -Path (Join-Path $runtime 'models'), (Join-Path $runtime 'llama-vulkan'), (Join-Path $runtime 'llama-cpu') -Force | Out-Null

function Invoke-Download([string]$Url, [string]$Out, [string]$Label) {
    if ((Test-Path -LiteralPath $Out) -and -not $Force) {
        $len = (Get-Item -LiteralPath $Out).Length
        if ($len -gt 0) { Write-Host "[跳过] $Label 已存在（$len 字节）"; return $false }
    }
    Write-Host "[下载] $Label <- $Url"
    for ($attempt = 1; $attempt -le 6; $attempt++) {
        $curlArgs = @('-sS', '-L', '--retry', '3', '--retry-all-errors', '--connect-timeout', '30', '--max-time', '1800', '-C', '-', '-o', $Out, $Url)
        if ($Proxy) { $curlArgs = @('-x', $Proxy) + $curlArgs }
        & curl.exe @curlArgs
        if ($LASTEXITCODE -eq 0 -and (Test-Path -LiteralPath $Out) -and (Get-Item -LiteralPath $Out).Length -gt 0) { return $true }
        Write-Warning "第 $attempt 次下载失败（curl 退出码 $LASTEXITCODE），3 秒后重试…"
        Start-Sleep -Seconds 3
    }
    throw "$Label 下载失败：$Url"
}

$vulkanZip = Join-Path $runtime 'llama-vulkan.zip'
if (-not (Test-Path -LiteralPath (Join-Path $runtime 'llama-vulkan\llama-server.exe')) -or $Force) {
    $url = "https://github.com/ggml-org/llama.cpp/releases/download/$LlamaBuild/llama-$LlamaBuild-bin-win-vulkan-x64.zip"
    if (Invoke-Download $url $vulkanZip "llama.cpp Vulkan 预编译包") {
        Expand-Archive -LiteralPath $vulkanZip -DestinationPath (Join-Path $runtime 'llama-vulkan') -Force
    }
}
if (-not (Test-Path -LiteralPath (Join-Path $runtime 'llama-cpu\llama-server.exe')) -or $Force) {
    $url = "https://github.com/ggml-org/llama.cpp/releases/download/$LlamaBuild/llama-$LlamaBuild-bin-win-cpu-x64.zip"
    if (Invoke-Download $url (Join-Path $runtime 'llama-cpu.zip') "llama.cpp CPU 预编译包（回退）") {
        Expand-Archive -LiteralPath (Join-Path $runtime 'llama-cpu.zip') -DestinationPath (Join-Path $runtime 'llama-cpu') -Force
    }
} else {
    Write-Host "[跳过] llama.cpp CPU 预编译包已存在"
}
Remove-Item -LiteralPath $vulkanZip, (Join-Path $runtime 'llama-cpu.zip') -ErrorAction SilentlyContinue

$modelOut = Join-Path $runtime "models\$ModelFile"
if (-not (Test-Path -LiteralPath $modelOut) -or (Get-Item -LiteralPath $modelOut).Length -ne $ModelBytes -or $Force) {
    $url = "https://huggingface.co/$ModelRepo/resolve/main/$ModelFile"
    Invoke-Download $url $modelOut "zhiyi-ime-translator-0.5B GGUF（$ModelBytes 字节）" | Out-Null
} else {
    Write-Host "[跳过] 模型文件已存在"
}
$got = (Get-Item -LiteralPath $modelOut).Length
if ($got -ne $ModelBytes) { throw "模型大小不符：$got != $ModelBytes，请重新运行本脚本（支持断点续传）。" }
$sha = (Get-FileHash -Algorithm SHA256 -LiteralPath $modelOut).Hash.ToLower()
if ($sha -ne $ModelSha256.ToLower()) { throw "模型 SHA-256 不符：$sha" }
Write-Host "[完成] runtime 就绪："
Write-Host "  llama-vulkan : $(Test-Path (Join-Path $runtime 'llama-vulkan\llama-server.exe'))"
Write-Host "  llama-cpu    : $(Test-Path (Join-Path $runtime 'llama-cpu\llama-server.exe'))"
Write-Host "  $ModelFile : $got 字节，sha256=$sha"

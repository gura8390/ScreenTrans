param(
    [switch]$Release,
    [switch]$Package,
    [switch]$Run,
    [switch]$Test,
    [string]$VisualStudioPath = "",
    [string]$SdkLibraryRoot = ""
)

$ErrorActionPreference = 'Stop'
$projectRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$version = (Select-String -LiteralPath (Join-Path $projectRoot 'Cargo.toml') -Pattern '^version\s*=\s*"([^"]+)"').Matches[0].Groups[1].Value

if (-not $VisualStudioPath) {
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    if (Test-Path -LiteralPath $vswhere) {
        $VisualStudioPath = (& $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath | Select-Object -First 1)
    }
    if (-not $VisualStudioPath -and (Test-Path 'C:\BuildTools\VC\Auxiliary\Build\vcvars64.bat')) {
        $VisualStudioPath = 'C:\BuildTools'
    }
}
$vcvars = Join-Path $VisualStudioPath 'VC\Auxiliary\Build\vcvars64.bat'
if (-not (Test-Path -LiteralPath $vcvars)) {
    throw "找不到 vcvars64.bat：$vcvars。请用 -VisualStudioPath 指定 Visual Studio / Build Tools 安装目录。"
}
$env:SCREENTRANS_VCVARS = $vcvars

# 本机未安装系统 Windows SDK 库时，复用工作区里已有的 SDK 库目录
if (-not $SdkLibraryRoot) {
    $candidates = @(
        (Join-Path $projectRoot 'sdk-libs'),
        'D:\codex\05-环境\YuYbUuRu-build\windows-sdk-x64\c',
        (Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\Lib\10.0.26100.0')
    )
    if ($env:SCREENTRANS_SDK) { $candidates = @($env:SCREENTRANS_SDK) + $candidates }
    foreach ($c in $candidates) {
        if (Test-Path -LiteralPath (Join-Path $c 'um\x64\kernel32.lib')) { $SdkLibraryRoot = $c; break }
    }
}
if ($SdkLibraryRoot) {
    $env:SCREENTRANS_SDK = (Resolve-Path -LiteralPath $SdkLibraryRoot).Path
} else {
    Write-Warning '未找到 Windows SDK 库目录；若链接报 kernel32.lib 缺失，请用 -SdkLibraryRoot 指定。'
}
$cargoBat = Join-Path $PSScriptRoot '_cargo.cmd'

$buildArgs = @('build')
if ($Release) { $buildArgs += '--release' }
Write-Host "[构建] cargo $($buildArgs -join ' ')（版本 $version）"
& $cargoBat @buildArgs
if ($LASTEXITCODE -ne 0) { throw "cargo build 失败（退出码 $LASTEXITCODE）" }

if ($Test) {
    Write-Host "[测试] cargo test"
    & $cargoBat test
    if ($LASTEXITCODE -ne 0) { throw "cargo test 失败（退出码 $LASTEXITCODE）" }
}

if (-not $Package) { return }

$profileDir = if ($Release) { 'release' } else { 'debug' }
$dist = Join-Path $projectRoot 'dist\ScreenTrans'
if (Test-Path -LiteralPath $dist) { Remove-Item -LiteralPath $dist -Recurse -Force }
New-Item -ItemType Directory -Path $dist -Force | Out-Null
$exe = Join-Path $projectRoot "target\$profileDir\ScreenTrans.exe"
Copy-Item -LiteralPath $exe -Destination (Join-Path $dist 'ScreenTrans.exe') -Force
$runtimeSrc = Join-Path $projectRoot 'runtime'
if (-not (Test-Path -LiteralPath $runtimeSrc)) { throw "缺少 runtime 目录，请先运行 tools/fetch-runtime.ps1" }
# 运行时按 runtime\<llama-vulkan|llama-cpu|models> 层级随包分发：
# 程序固定按 <exe目录>\runtime\... 解析（打包后脱离源码目录也能找到模型与 llama-server）。
$dstRuntime = Join-Path $dist 'runtime'
New-Item -ItemType Directory -Path $dstRuntime -Force | Out-Null
foreach ($sub in 'llama-vulkan', 'llama-cpu', 'models') {
    $src = Join-Path $runtimeSrc $sub
    if (Test-Path -LiteralPath $src) {
        Copy-Item -LiteralPath $src -Destination $dstRuntime -Recurse -Force
    }
}
foreach ($doc in 'README.md', 'LICENSE', 'MCP.md') {
    $src = Join-Path $projectRoot $doc
    if (Test-Path -LiteralPath $src) { Copy-Item -LiteralPath $src -Destination $dist -Force }
}
$lines = Get-ChildItem -LiteralPath $dist -Recurse -File | Where-Object { $_.Name -ne 'SHA256SUMS.txt' } | ForEach-Object {
    $rel = $_.FullName.Substring($dist.Length + 1)
    "{0}  {1}" -f (Get-FileHash -Algorithm SHA256 -LiteralPath $_.FullName).Hash.ToLower(), $rel
}
$lines | Set-Content -LiteralPath (Join-Path $dist 'SHA256SUMS.txt') -Encoding ASCII
$zip = Join-Path $projectRoot "dist\ScreenTrans-$version-win-x64.zip"
if (Test-Path -LiteralPath $zip) { Remove-Item -LiteralPath $zip -Force }
Compress-Archive -Path $dist -DestinationPath $zip -CompressionLevel Optimal
Write-Host "[打包] $dist"
Write-Host "[压缩] $zip"
if ($Run) {
    Start-Process -FilePath (Join-Path $dist 'ScreenTrans.exe')
}

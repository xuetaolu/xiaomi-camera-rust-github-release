$ErrorActionPreference = 'Stop'
$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$proxy = $env:CARGO_HTTP_PROXY
if (-not $proxy) { $proxy = $env:HTTPS_PROXY }
if (-not $proxy) { $proxy = $env:HTTP_PROXY }
if (-not $env:CARGO_HTTP_PROXY -and $proxy) { $env:CARGO_HTTP_PROXY = $proxy }
if (-not $env:HTTPS_PROXY -and $proxy) { $env:HTTPS_PROXY = $proxy }
if (-not $env:HTTP_PROXY -and $proxy) { $env:HTTP_PROXY = $proxy }
$cargo = Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe'
if (-not (Test-Path -LiteralPath $cargo)) {
    $cargo = (Get-Command cargo -ErrorAction Stop).Source
}

$programFilesX86 = [Environment]::GetFolderPath('ProgramFilesX86')
$vswhere = Join-Path $programFilesX86 'Microsoft Visual Studio\Installer\vswhere.exe'
if (-not (Test-Path -LiteralPath $vswhere)) {
    throw '找不到 Visual Studio Installer 的 vswhere.exe。请安装 Visual Studio 的“使用 C++ 的桌面开发”组件。'
}
$vsPath = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
if (-not $vsPath) {
    throw '找不到 MSVC x64 编译器。请在 Visual Studio Installer 中安装“使用 C++ 的桌面开发”。'
}
$devCmd = Join-Path $vsPath 'Common7\Tools\VsDevCmd.bat'
$buildOutput = if ($env:XIAOMI_CAMERA_RUST_BUILD_DIR) {
    [System.IO.Path]::GetFullPath($env:XIAOMI_CAMERA_RUST_BUILD_DIR)
} else {
    Join-Path $repoRoot 'target\updated'
}
$tempCmd = Join-Path $env:TEMP ('xiaomi-camera-rust-build-' + [guid]::NewGuid().ToString('N') + '.cmd')
$lines = @(
    '@echo off',
    ('call "' + $devCmd + '" -no_logo -arch=x64 -host_arch=x64 >nul'),
    ('cd /d "' + $repoRoot + '"'),
    ('"' + $cargo + '" build --locked --release --target-dir "' + $buildOutput + '"'),
    'exit /b %ERRORLEVEL%'
)
Set-Content -LiteralPath $tempCmd -Value $lines -Encoding Ascii
try {
    & $tempCmd
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build --locked --release 失败，退出码 $LASTEXITCODE。"
    }
} finally {
    Remove-Item -LiteralPath $tempCmd -Force -ErrorAction SilentlyContinue
}

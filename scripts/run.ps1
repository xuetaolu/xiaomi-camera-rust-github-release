$ErrorActionPreference = 'Stop'
$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$buildOutput = if ($env:XIAOMI_CAMERA_RUST_BUILD_DIR) {
    [System.IO.Path]::GetFullPath($env:XIAOMI_CAMERA_RUST_BUILD_DIR)
} else {
    Join-Path $repoRoot 'target\updated'
}
$binary = Join-Path $buildOutput 'x86_64-pc-windows-msvc\release\xiaomi-camera-rust.exe'
if (-not (Test-Path -LiteralPath $binary)) {
    & (Join-Path $PSScriptRoot 'build.ps1')
}
if (-not (Test-Path -LiteralPath $binary)) {
    throw "构建完成后仍找不到程序：$binary"
}
& $binary
exit $LASTEXITCODE

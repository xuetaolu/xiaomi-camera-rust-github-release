$ErrorActionPreference = 'Stop'
$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$targetRoot = [System.IO.Path]::GetFullPath((Join-Path $repoRoot 'target'))
$repoPrefix = [System.IO.Path]::GetFullPath($repoRoot + [System.IO.Path]::DirectorySeparatorChar)
if (-not $targetRoot.StartsWith($repoPrefix, [System.StringComparison]::OrdinalIgnoreCase)) {
    throw "Refusing to clean a target directory outside the repository: $targetRoot"
}

if ($env:XIAOMI_CAMERA_RUST_BUILD_DIR) {
    $customBuildDir = [System.IO.Path]::GetFullPath($env:XIAOMI_CAMERA_RUST_BUILD_DIR)
    $targetPrefix = [System.IO.Path]::GetFullPath($targetRoot + [System.IO.Path]::DirectorySeparatorChar)
    if ($customBuildDir -ne $targetRoot -and -not $customBuildDir.StartsWith($targetPrefix, [System.StringComparison]::OrdinalIgnoreCase)) {
        throw 'XIAOMI_CAMERA_RUST_BUILD_DIR points outside the repository target directory. Clean that custom build directory manually, then clear the environment variable.'
    }
}

if (-not (Test-Path -LiteralPath $targetRoot)) {
    Write-Host 'target/ 中没有构建产物。'
    return
}

$targetItem = Get-Item -LiteralPath $targetRoot -Force
if ($targetItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) {
    throw "Refusing to recursively remove a reparse point: $targetRoot"
}

Remove-Item -LiteralPath $targetRoot -Recurse -Force
Write-Host '已清理 target/ 下的构建产物。本机配置、录像、MPV 运行时和 .cache/ 均保留。'

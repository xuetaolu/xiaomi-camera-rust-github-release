$ErrorActionPreference = 'Stop'
$rustBin = Join-Path $env:USERPROFILE '.cargo\bin'
$rustup = Join-Path $rustBin 'rustup.exe'

$proxy = $env:HTTPS_PROXY
if (-not $proxy) { $proxy = $env:HTTP_PROXY }
if (-not $env:HTTPS_PROXY -and $proxy) { $env:HTTPS_PROXY = $proxy }
if (-not $env:HTTP_PROXY -and $proxy) { $env:HTTP_PROXY = $proxy }

if (-not (Test-Path -LiteralPath $rustup)) {
    $installer = Join-Path $env:TEMP 'rustup-init.exe'
    $download = @{
        Uri = 'https://static.rust-lang.org/rustup/archive/1.29.3/x86_64-pc-windows-msvc/rustup-init.exe'
        OutFile = $installer
        TimeoutSec = 90
    }
    if ($proxy) {
        $download.Proxy = $proxy
    }
    Invoke-WebRequest @download
    $expected = '38027D51D69A5D05493627A0634DBEA52D6CD793C8F072D2373D3F4163EEC7DB'
    $actual = (Get-FileHash -Algorithm SHA256 -LiteralPath $installer).Hash
    if ($actual -ne $expected) {
        Remove-Item -LiteralPath $installer -Force
        throw 'rustup-init 校验失败，已停止安装。'
    }
    & $installer -y --default-host x86_64-pc-windows-msvc --profile minimal --default-toolchain stable
    if ($LASTEXITCODE -ne 0) {
        throw "rustup-init 失败，退出码 $LASTEXITCODE。"
    }
    Remove-Item -LiteralPath $installer -Force -ErrorAction SilentlyContinue
}

$env:PATH = "$rustBin;$env:PATH"
& $rustup toolchain install stable --profile minimal --target x86_64-pc-windows-msvc --component rustfmt --component clippy
if ($LASTEXITCODE -ne 0) {
    throw "Rust MSVC 工具链安装失败，退出码 $LASTEXITCODE。"
}

$programFilesX86 = [Environment]::GetFolderPath('ProgramFilesX86')
$vswhere = Join-Path $programFilesX86 'Microsoft Visual Studio\Installer\vswhere.exe'
if (-not (Test-Path -LiteralPath $vswhere)) {
    throw '找不到 Visual Studio Installer。请安装 Visual Studio 的“使用 C++ 的桌面开发”组件。'
}
$vsPath = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
if (-not $vsPath) {
    throw '找不到 MSVC x64 编译器。请在 Visual Studio Installer 中安装“使用 C++ 的桌面开发”。'
}

$mpvDirectory = Join-Path (Split-Path $PSScriptRoot -Parent) 'tools\mpv'
$requiredMpvFiles = @('mpv.exe', 'd3dcompiler_43.dll')
$missingMpvFiles = @($requiredMpvFiles | Where-Object {
    -not (Test-Path -LiteralPath (Join-Path $mpvDirectory $_))
})
if ($missingMpvFiles.Count -gt 0) {
    throw "缺少 tools\mpv\ 中的运行文件：$($missingMpvFiles -join ', ')。请按 tools\mpv\README.md 安装 MPV。"
}
Write-Host 'Rust stable MSVC、Visual Studio MSVC x64 和 MPV 基础运行文件均已就绪。'

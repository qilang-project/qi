# 奇语言编译器 Windows x64 MSI 打包脚本（WiX Toolset v4）
#
# 用法：
#   # 从已组装好的 prefix 目录（含 bin\ 与 lib\qi\）直接生成 MSI（CI 与本地复用）
#   pwsh -File qi-installer\build-windows-msi.ps1 -FromPrefix pkg -Version 2026.12.24-1 -Output qi-windows-x64.msi
#
#   # 本地源码构建并生成 MSI
#   pwsh -File qi-installer\build-windows-msi.ps1

param(
    [string]$FromPrefix = "",
    [string]$Version = "",
    [string]$Output = ""
)

$ErrorActionPreference = "Stop"

function Convert-ToMsiVersion {
    param([string]$RawVersion)
    # Windows MSI ProductVersion 要求 major <= 255, minor <= 255, build <= 65535
    # CalVer 2026.12.24-1 -> 26.12.2401（严格单调递增，支持无缝升级）
    if ($RawVersion -match '^(\d{4})\.(\d{1,2})\.(\d{1,2})(?:-(\d+))?') {
        $major = ([int]$Matches[1]) - 2000
        if ($major -lt 0 -or $major -gt 255) { $major = 26 }
        $minor = [int]$Matches[2]
        $day = [int]$Matches[3]
        $rev = if ($Matches[4]) { [int]$Matches[4] } else { 0 }
        $build = ($day * 100) + ($rev % 100)
        return "$major.$minor.$build"
    }
    if ($RawVersion -match '^(\d{1,3})\.(\d{1,3})\.(\d{1,5})') {
        return "$($Matches[1]).$($Matches[2]).$($Matches[3])"
    }
    return "26.0.0"
}

$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$QiDir = Split-Path -Parent $ScriptDir
$WxsFile = Join-Path $ScriptDir "qi-installer.wxs"

# 检查 WiX v4 CLI (`dotnet tool install --global wix --version 4.0.6`)
if (-not (Get-Command "wix" -ErrorAction SilentlyContinue)) {
    throw "未找到 WiX v4 CLI（wix）。请先安装：dotnet tool install --global wix --version 4.0.6"
}

if ([string]::IsNullOrWhiteSpace($Version)) {
    $cargoToml = Get-Content (Join-Path $QiDir "Cargo.toml") -Raw
    if ($cargoToml -match '(?m)^version\s*=\s*"([^"]+)"') {
        $Version = $Matches[1]
    } else {
        $Version = "26.0.0"
    }
}
$MsiVersion = Convert-ToMsiVersion -RawVersion $Version

if ([string]::IsNullOrWhiteSpace($Output)) {
    $Output = Join-Path $ScriptDir "qi-windows-x64.msi"
}
$Output = [System.IO.Path]::GetFullPath($Output)
$OutputDir = Split-Path -Parent $Output
if ($OutputDir) {
    New-Item -ItemType Directory -Force -Path $OutputDir | Out-Null
}

$TempStage = $null
try {
    if (-not [string]::IsNullOrWhiteSpace($FromPrefix)) {
        $StageDir = [System.IO.Path]::GetFullPath($FromPrefix)
    } else {
        Write-Host "[信息] 从源码构建 Windows release 产物..." -ForegroundColor Blue
        Push-Location $QiDir
        try {
            cargo build --release --bin qi
            if ($LASTEXITCODE -ne 0) { throw "cargo build qi 失败" }
            Push-Location (Join-Path $QiDir "qi-runtime")
            try {
                cargo build --release
                if ($LASTEXITCODE -ne 0) { throw "cargo build qi-runtime 失败" }
                cargo build --release --features gui --target-dir target\gui
                if ($LASTEXITCODE -ne 0) { throw "cargo build qi-runtime (gui) 失败" }
            } finally {
                Pop-Location
            }
            Push-Location (Join-Path $QiDir "qi-runtime\wasm")
            try {
                cargo build --release --target wasm32-wasip1
                if ($LASTEXITCODE -ne 0) { throw "cargo build qi-runtime (wasm) 失败" }
            } finally {
                Pop-Location
            }
        } finally {
            Pop-Location
        }

        $TempStage = Join-Path ([System.IO.Path]::GetTempPath()) ("qi-msi-stage-" + [System.Guid]::NewGuid().ToString("N"))
        New-Item -ItemType Directory -Force -Path (Join-Path $TempStage "bin"), (Join-Path $TempStage "lib\qi") | Out-Null
        Copy-Item (Join-Path $QiDir "target\release\qi.exe") (Join-Path $TempStage "bin\qi.exe") -Force
        Copy-Item (Join-Path $QiDir "target\release\qi.exe") (Join-Path $TempStage "bin\奇.exe") -Force
        Copy-Item (Join-Path $QiDir "qi-runtime\target\release\qi_runtime.lib") (Join-Path $TempStage "lib\qi\qi_runtime.lib") -Force
        Copy-Item (Join-Path $QiDir "qi-runtime\target\gui\release\qi_runtime.lib") (Join-Path $TempStage "lib\qi\qi_runtime_gui.lib") -Force
        Copy-Item (Join-Path $QiDir "qi-runtime\wasm\target\wasm32-wasip1\release\libqi_runtime_wasm.a") (Join-Path $TempStage "lib\qi\libqi_runtime_wasm.a") -Force
        $StageDir = $TempStage
    }

    $required = @(
        "bin\qi.exe",
        "bin\奇.exe",
        "lib\qi\qi_runtime.lib",
        "lib\qi\qi_runtime_gui.lib",
        "lib\qi\libqi_runtime_wasm.a"
    )
    foreach ($rel in $required) {
        $full = Join-Path $StageDir $rel
        if (-not (Test-Path $full)) {
            throw "MSI 打包缺少必需文件: $full"
        }
    }

    Write-Host "[信息] 生成 Windows x64 MSI: $Output (Version=$MsiVersion, Source=$Version)" -ForegroundColor Blue
    & wix build -arch x64 -pdbtype none -d "Version=$MsiVersion" -d "StageDir=$StageDir" -o $Output $WxsFile
    if ($LASTEXITCODE -ne 0) {
        throw "wix build 失败（退出码 $LASTEXITCODE）"
    }

    if (-not (Test-Path $Output)) {
        throw "MSI 未生成: $Output"
    }
    $sizeMb = "{0:N2} MB" -f ((Get-Item $Output).Length / 1MB)
    Write-Host "[成功] Windows MSI 生成完成: $Output ($sizeMb)" -ForegroundColor Green
} finally {
    if ($TempStage -and (Test-Path $TempStage)) {
        Remove-Item -Recurse -Force $TempStage -ErrorAction SilentlyContinue
    }
}

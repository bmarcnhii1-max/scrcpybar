# Builds the Rust bridge release exe end to end:
#   widget MSBuild -> companion APK (gradle) -> cargo release (embeds payloads)
# Keystore passwords come from the environment (never from source):
#   SCRCPYBAR_KEYSTORE_PASSWORD, SCRCPYBAR_KEY_PASSWORD, SCRCPYBAR_KEY_ALIAS
$ErrorActionPreference = "Stop"

$root = Split-Path -Parent $MyInvocation.MyCommand.Path
$widgetProject = Join-Path $root "ScrcpyBar.Widget\ScrcpyBar.Widget.csproj"
$outDir = Join-Path $root "build\rust-release"
New-Item -ItemType Directory -Force $outDir | Out-Null

# --- 1. Widget package (MSBuild, produces AppPackages msix/cer) ---
$msbuild = (Get-Command msbuild.exe -ErrorAction SilentlyContinue).Source
if (-not $msbuild) {
    $vswhere = Join-Path ${env:ProgramFiles(x86)} "Microsoft Visual Studio\Installer\vswhere.exe"
    if (Test-Path $vswhere) {
        $install = & $vswhere -latest -products * -requires Microsoft.Component.MSBuild -property installationPath
        if ($install) {
            $candidate = Join-Path $install "MSBuild\Current\Bin\MSBuild.exe"
            if (Test-Path $candidate) { $msbuild = $candidate }
        }
    }
}
if (-not $msbuild) { throw "MSBuild not found" }

Write-Host "== Building widget package =="
& $msbuild $widgetProject /t:Build /p:Configuration=Debug /p:Platform=x64 /v:minimal
if ($LASTEXITCODE -ne 0) { throw "Widget build failed" }

# --- 2. Companion APK (gradle; debug-signed on purpose, see ADR-010) ---
Write-Host "== Building companion APK =="
$gradleArgs = @("assembleDebug")
if ($env:SCRCPYBAR_KEYSTORE_PASSWORD) { $gradleArgs += "-Pandroid.debugKeystore.password=$env:SCRCPYBAR_KEYSTORE_PASSWORD" }
if ($env:SCRCPYBAR_KEY_PASSWORD) { $gradleArgs += "-Pandroid.debugKeystore.keyPassword=$env:SCRCPYBAR_KEY_PASSWORD" }
if ($env:SCRCPYBAR_KEY_ALIAS) { $gradleArgs += "-Pandroid.debugKeystore.alias=$env:SCRCPYBAR_KEY_ALIAS" }
& (Join-Path $root "ScrcpyBar.Android\gradlew.bat") -p (Join-Path $root "ScrcpyBar.Android") @gradleArgs
if ($LASTEXITCODE -ne 0) { throw "Companion APK build failed (set SCRCPYBAR_KEYSTORE_PASSWORD etc. env vars)" }

# --- 3. Cargo release (build.rs embeds widget/companion/pinned payloads) ---
Write-Host "== Building Rust bridge (release) =="
& cargo build --release --manifest-path (Join-Path $root "rust\app\Cargo.toml")
if ($LASTEXITCODE -ne 0) { throw "Rust build failed" }

$exe = Join-Path $root "rust\app\target\release\scrcpybar-frontdoor.exe"
$dest = Join-Path $outDir "ScrcpyBar.Bridge.exe"
Copy-Item $exe $dest -Force
$item = Get-Item $dest
Write-Host "== Done: $dest ($([math]::Round($item.Length/1MB,1)) MB) =="
Write-Host "Payloads are embedded at build time; run '$dest --setup-status' to verify."
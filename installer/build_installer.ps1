param(
    [string]$Version = "",
    [string]$Exe = "",
    [string]$Iscc = "",
    [string]$OutDir = "",
    [ValidateSet('x64', 'win32')]
    [string]$Arch = 'x64'
)
# Builds dist\ScanToPdf-Setup-<version>.exe (x64) or dist\ScanToPdf-Setup-win32-<version>.exe (win32) with Inno Setup (ISCC.exe).
# This script is ASCII-only so it works in Windows PowerShell 5.1 without BOM issues.
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$setupPrefix = 'ScanToPdf-Setup-'
if ($Arch -eq 'win32') { $setupPrefix = 'ScanToPdf-Setup-win32-' }

if (-not $Version) {
    $cargo = Get-Content (Join-Path $root 'Cargo.toml') -Raw -Encoding UTF8
    if ($cargo -match '(?m)^version\s*=\s*"([^"]+)"') { $Version = $Matches[1] } else { throw 'Cannot detect version in Cargo.toml' }
}
if (-not $Exe) {
    $candidates = @()
    if ($Arch -eq 'win32') {
        $candidates += (Join-Path $root 'dist\ScanToPdf-win32.exe')
    } else {
        $candidates += (Join-Path $root 'dist\ScanToPdf.exe')
        $candidates += (Join-Path $root 'target\release\ScanToPdf.exe')
    }
    foreach ($c in $candidates) {
        if (Test-Path $c) { $Exe = $c; break }
    }
    if (-not $Exe) { throw "ScanToPdf.exe ($Arch) not found. Build the project first (cargo build --release --target ...)." }
}
if (-not (Test-Path $Exe)) { throw "Exe not found: $Exe" }
$Exe = (Resolve-Path $Exe).Path
if (-not $OutDir) { $OutDir = Join-Path $root 'dist' }
New-Item -ItemType Directory -Path $OutDir -Force | Out-Null
$OutDir = (Resolve-Path $OutDir).Path

if (-not $Iscc) {
    $cands = @($env:ISCC,
        'C:\Program Files (x86)\Inno Setup 7\ISCC.exe',
        'C:\Program Files\Inno Setup 7\ISCC.exe',
        'C:\Program Files (x86)\Inno Setup 6\ISCC.exe',
        'C:\Program Files\Inno Setup 6\ISCC.exe',
        'C:\rs\inno\ISCC.exe')
    foreach ($c in $cands) { if ($c -and (Test-Path $c)) { $Iscc = $c; break } }
}
if (-not $Iscc -or -not (Test-Path $Iscc)) {
    throw 'ISCC.exe (Inno Setup compiler) not found. Install Inno Setup 7 or pass -Iscc <path>.'
}

& $Iscc "/DMyAppVersion=$Version" "/DSourceExe=$Exe" "/DOutputDir=$OutDir" "/DArch=$Arch" (Join-Path $PSScriptRoot 'ScanToPdf.iss')
if ($LASTEXITCODE -ne 0) { throw "ISCC failed with exit code $LASTEXITCODE" }
$setup = Join-Path $OutDir "$setupPrefix$Version.exe"
if (Test-Path $setup) { Write-Output "Installer built: $setup" } else { throw "Installer was not created: $setup" }

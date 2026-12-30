param(
    [string]$Version = "",
    [string]$Exe = "",
    [string]$Iscc = "",
    [string]$OutDir = ""
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot

if (-not $Version) {
    $cargo = Get-Content (Join-Path $root 'Cargo.toml') -Raw -Encoding UTF8
    if ($cargo -match '(?m)^version\s*=\s*"([^"]+)"') { $Version = $Matches[1] } else { throw 'Не удалось определить версию из Cargo.toml' }
}
if (-not $Exe) {
    foreach ($c in @((Join-Path $root 'dist\ScanToPdf.exe'), (Join-Path $root 'target\release\ScanToPdf.exe'))) {
        if (Test-Path $c) { $Exe = $c; break }
    }
    if (-not $Exe) { throw 'Не найден ScanToPdf.exe. Сначала соберите проект: cargo build --release' }
}
if (-not (Test-Path $Exe)) { throw "Не найден exe: $Exe" }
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
    throw 'Не найден ISCC.exe (компилятор Inno Setup). Установите Inno Setup 7 или укажите -Iscc <путь>.'
}

& $Iscc "/DMyAppVersion=$Version" "/DSourceExe=$Exe" "/DOutputDir=$OutDir" (Join-Path $PSScriptRoot 'ScanToPdf.iss')
if ($LASTEXITCODE -ne 0) { throw "ISCC завершился с кодом $LASTEXITCODE" }
$setup = Join-Path $OutDir "ScanToPdf-Setup-$Version.exe"
if (Test-Path $setup) { Write-Output "Установщик готов: $setup" } else { throw "Установщик не создан: $setup" }

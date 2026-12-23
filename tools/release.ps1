# Builds the program and its installer: target\installer\RustCut-<version>-setup.exe
# Needs Inno Setup 6 (winget install JRSoftware.InnoSetup) and Python.
param([int]$Jobs = 8)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot; $out = "$root\target\installer"
$iscc = "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe", "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe", "$env:ProgramFiles\Inno Setup 6\ISCC.exe" | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $iscc) { throw 'Inno Setup 6 is missing: winget install JRSoftware.InnoSetup' }
$version = (Select-String "$root\Cargo.toml" -Pattern '^version = "(.+)"').Matches[0].Groups[1].Value
(Get-Process -Id $PID).PriorityClass = 'Idle' # what it starts inherits this, so the PC stays usable
# Setting RUSTFLAGS replaces the ones in .cargo\config.toml; the second keeps the user's name out of the program.
$env:RUSTFLAGS = "-C target-feature=+crt-static --remap-path-prefix=$env:USERPROFILE=~"
$env:CARGO_BUILD_JOBS = $Jobs
New-Item -ItemType Directory -Force $out | Out-Null
$clock = [Diagnostics.Stopwatch]::StartNew()
cmd /c "cargo build --release --manifest-path `"$root\Cargo.toml`" 2>&1"
if ($LASTEXITCODE) { throw 'the build failed' }
"program: $([int]$clock.Elapsed.TotalSeconds) s"; $clock.Restart()
python "$root\tools\licenses.py" "$out\THIRD-PARTY-LICENSES.txt" | Out-Null
if ($LASTEXITCODE) { throw 'collecting the licences failed' }
& $iscc /Qp "/DVersion=$version" "/DOut=$out" "$root\tools\installer.iss"
if ($LASTEXITCODE) { throw 'making the installer failed' }
"installer: $([math]::Round($clock.Elapsed.TotalSeconds, 1)) s"
Get-Item "$out\RustCut-$version-setup.exe" | Select-Object FullName, Length

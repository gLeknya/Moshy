$ErrorActionPreference = 'Stop'

$RepoRoot = Split-Path -Parent $PSScriptRoot
Push-Location $RepoRoot
try {
    $CargoTomlPath = Join-Path $RepoRoot 'crates\moshy-ui\Cargo.toml'
    $CargoContent = Get-Content -Path $CargoTomlPath -Raw
    if ($CargoContent -match '(?m)^version\s*=\s*"([^"]+)"') {
        $Version = $Matches[1]
    } else {
        $RootToml = Get-Content -Path (Join-Path $RepoRoot 'Cargo.toml') -Raw
        if ($RootToml -match '(?m)^version\s*=\s*"([^"]+)"') {
            $Version = $Matches[1]
        } else {
            throw "Could not determine version from Cargo.toml"
        }
    }

    $StagingDir = Join-Path $RepoRoot 'dist\staging'
    $StagingBinDir = Join-Path $StagingDir 'bin'
    if (Test-Path $StagingDir) {
        Remove-Item -Recurse -Force $StagingDir
    }
    New-Item -ItemType Directory -Force -Path $StagingBinDir | Out-Null

    Write-Host "Building Moshy v$Version (release)..." -ForegroundColor Cyan
    cargo build --release -p moshy-ui --offline
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build --release failed with exit code $LASTEXITCODE"
    }

    $BuiltExe = Join-Path $RepoRoot 'target\release\moshy-ui.exe'
    $StagedExe = Join-Path $StagingDir 'Moshy.exe'
    if (-not (Test-Path $BuiltExe)) {
        throw "Built executable not found: $BuiltExe"
    }
    Copy-Item -Path $BuiltExe -Destination $StagedExe -Force

    $DistBinDir = Join-Path $RepoRoot 'dist\bin'
    $InstalledBinDir = Join-Path $env:LOCALAPPDATA 'Programs\Moshy\bin'
    foreach ($tool in @('ffmpeg.exe', 'ffprobe.exe')) {
        $candidates = @(
            (Join-Path $DistBinDir $tool),
            (Join-Path $InstalledBinDir $tool)
        )
        $sourcePath = $candidates | Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1
        if (-not $sourcePath) {
            $cmd = Get-Command $tool -ErrorAction SilentlyContinue
            if ($cmd -and $cmd.Source -and (Test-Path $cmd.Source)) {
                $sourcePath = $cmd.Source
            }
        }
        if (-not $sourcePath) {
            throw "Required tool '$tool' was not found in dist\bin\, $InstalledBinDir, or PATH. Please place ffmpeg.exe and ffprobe.exe into dist\bin\."
        }
        Write-Host "Packing $tool from: $sourcePath" -ForegroundColor DarkGray
        Copy-Item -Path $sourcePath -Destination (Join-Path $StagingBinDir $tool) -Force
    }

    $IsccCandidates = @(
        "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
        "$env:ProgramFiles\Inno Setup 6\ISCC.exe",
        "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe"
    )
    $IsccPath = $IsccCandidates | Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1
    if (-not $IsccPath) {
        $Cmd = Get-Command 'ISCC.exe' -ErrorAction SilentlyContinue
        if ($Cmd) { $IsccPath = $Cmd.Source }
    }
    if (-not $IsccPath) {
        throw "Inno Setup 6 (ISCC.exe) not found in standard paths."
    }

    $IssPath = Join-Path $RepoRoot 'installer\moshy.iss'
    $OutDir = Join-Path $RepoRoot 'dist'
    Write-Host "Compiling offline installer with ISCC: $IsccPath" -ForegroundColor Cyan
    & $IsccPath "/DAppVersion=$Version" "/O$OutDir" "$IssPath"
    if ($LASTEXITCODE -ne 0) {
        throw "ISCC.exe failed with exit code $LASTEXITCODE"
    }

    $SetupExe = Join-Path $OutDir 'Moshy-Setup-x64.exe'
    $SizeMb = [Math]::Round(((Get-Item $SetupExe).Length / 1MB), 2)
    Write-Host "Offline installer built: $SetupExe ($SizeMb MB)" -ForegroundColor Green
}
finally {
    Pop-Location
}

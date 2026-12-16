[CmdletBinding()]
param(
    [string]$ReleaseRoot = '',
    [string]$OutputRoot = '',
    [switch]$CleanNpm,
    [switch]$Force,
    [switch]$Help
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$APP_ROOT = Split-Path -Parent $PSScriptRoot
$RUST_TARGET = 'x86_64-pc-windows-msvc'
$MANIFEST_PATH = Join-Path $APP_ROOT 'Cargo.toml'
$RESOLVED_RELEASE_ROOT = if ($OutputRoot) {
    $OutputRoot
} elseif ($ReleaseRoot) {
    $ReleaseRoot
} else {
    Join-Path $APP_ROOT 'release'
}

function Write-Info([string]$Message) { Write-Output "[INFO] $Message" }
function Write-Success([string]$Message) { Write-Output "[OK] $Message" }
function Write-Warn([string]$Message) { Write-Output "[WARN] $Message" }

function Show-Usage {
    Write-Output 'Build and package the portable Windows x64 Suonelo release.'
    Write-Output ''
    Write-Output 'Usage: .\p.cmd -File scripts\build-win.ps1 [-ReleaseRoot DIR] [-CleanNpm] [-Force] [-Help]'
    Write-Output ''
    Write-Output 'Options:'
    Write-Output '  -ReleaseRoot DIR  Base release folder (default: .\release)'
    Write-Output '  -OutputRoot DIR   Alias for -ReleaseRoot'
    Write-Output '  -CleanNpm         Force a clean npm ci install even if node_modules matches package-lock.json'
    Write-Output '  -Force            Replace existing release files for the same version'
    Write-Output '  -Help             Show this help'
    Write-Output ''
    Write-Output 'Example:'
    Write-Output '  .\p.cmd -File scripts\build-win.ps1 -Force'
}

function Import-MsvcToolchain {
    if (Get-Command link.exe -ErrorAction SilentlyContinue) {
        return
    }
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    $vcvars = $null
    if (Test-Path -LiteralPath $vswhere -PathType Leaf) {
        $installPath = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath | Select-Object -First 1
        if ($installPath) {
            $candidate = Join-Path $installPath 'VC\Auxiliary\Build\vcvars64.bat'
            if (Test-Path -LiteralPath $candidate -PathType Leaf) {
                $vcvars = $candidate
            }
        }
    }
    if (-not $vcvars) {
        $fallback = 'C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat'
        if (Test-Path -LiteralPath $fallback -PathType Leaf) {
            $vcvars = $fallback
        }
    }
    if (-not $vcvars) {
        throw 'Visual Studio Build Tools (x64 C++ toolchain) were not found.'
    }
    Write-Info 'Loading MSVC x64 build environment...'
    $envLines = cmd.exe /d /c "call `"$vcvars`" >nul 2>&1 && set"
    if ($LASTEXITCODE -ne 0) {
        throw "vcvars64.bat failed with exit code $LASTEXITCODE."
    }
    foreach ($line in $envLines) {
        $eq = $line.IndexOf('=')
        if ($eq -gt 0) {
            [Environment]::SetEnvironmentVariable($line.Substring(0, $eq), $line.Substring($eq + 1), 'Process')
        }
    }
}

function Test-NodeModulesCurrent {
    $pkgPath = Join-Path $APP_ROOT 'package.json'
    $lockPath = Join-Path $APP_ROOT 'package-lock.json'
    $installedLock = Join-Path $APP_ROOT 'node_modules\.package-lock.json'
    if ((-not (Test-Path -LiteralPath $pkgPath -PathType Leaf)) -or
        (-not (Test-Path -LiteralPath $lockPath -PathType Leaf)) -or
        (-not (Test-Path -LiteralPath $installedLock -PathType Leaf))) {
        return $false
    }
    $pkgObj = Get-Content -Raw -LiteralPath $pkgPath | ConvertFrom-Json
    $allDeps = @()
    if ($pkgObj.dependencies) { $allDeps += $pkgObj.dependencies.PSObject.Properties.Name }
    if ($pkgObj.devDependencies) { $allDeps += $pkgObj.devDependencies.PSObject.Properties.Name }
    foreach ($dep in $allDeps) {
        $modDir = Join-Path $APP_ROOT (Join-Path 'node_modules' $dep)
        if (-not (Test-Path -LiteralPath $modDir -PathType Container)) {
            return $false
        }
    }
    $lockFileTime = (Get-Item -LiteralPath $lockPath).LastWriteTimeUtc
    $installedTime = (Get-Item -LiteralPath $installedLock).LastWriteTimeUtc
    if ($lockFileTime -gt $installedTime) {
        return $false
    }
    return $true
}

function Install-FrontendDependencies {
    if ((-not $CleanNpm) -and (Test-NodeModulesCurrent)) {
        Write-Info 'node_modules matches package-lock.json; skipping npm ci (use -CleanNpm to force).'
        return
    }
    Write-Info 'Installing frontend dependencies via npm ci...'
    npm ci --no-audit
    if ($LASTEXITCODE -ne 0) {
        throw 'npm ci failed.'
    }
}

function Build-FrontendExport {
    Write-Info 'Building static Next.js frontend export...'
    npm run build -- --webpack
    if ($LASTEXITCODE -ne 0) {
        throw 'Frontend static export failed.'
    }
}

function Build-WindowsBinary {
    Write-Info "Compiling Rust release binary for $RUST_TARGET..."
    cargo build --release --locked --target $RUST_TARGET --manifest-path $MANIFEST_PATH --bin suonelo
    if ($LASTEXITCODE -ne 0) {
        throw 'Windows Rust release build failed.'
    }
}

function Invoke-WindowsPackaging {
    Write-Info "Packaging Windows release into $RESOLVED_RELEASE_ROOT..."
    $packageScript = Join-Path $PSScriptRoot 'package-win.ps1'
    $packArgs = @{ ReleaseRoot = $RESOLVED_RELEASE_ROOT }
    if ($Force) {
        $packArgs['Force'] = $true
    }
    & $packageScript @packArgs
}

function Get-PrivacyRustFlags {
    $cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
    $rustupHome = if ($env:RUSTUP_HOME) { $env:RUSTUP_HOME } else { Join-Path $env:USERPROFILE '.rustup' }
    $remaps = [ordered]@{
        $env:USERPROFILE = '/build/home'
        $APP_ROOT        = '/build/source'
        $cargoHome       = '/build/cargo'
        $rustupHome      = '/build/rustup'
    }
    $flags = [System.Collections.Generic.List[string]]::new()
    foreach ($entry in $remaps.GetEnumerator()) {
        if (-not $entry.Key) { continue }
        foreach ($prefix in @($entry.Key.Replace('\', '/'), $entry.Key.Replace('/', '\'))) {
            $flags.Add("--remap-path-prefix=$prefix=$($entry.Value)")
        }
    }
    $flags.Add('-C')
    $flags.Add('debuginfo=0')
    $flags.Add('-C')
    $flags.Add('link-arg=/DEBUG:NONE')
    return ($flags -join [char]31)
}

function Invoke-WindowsBuild {
    if ($Help) {
        Show-Usage
        return
    }

    $oldTarget = [Environment]::GetEnvironmentVariable('CARGO_TARGET_DIR', 'Process')
    $oldTelemetry = [Environment]::GetEnvironmentVariable('NEXT_TELEMETRY_DISABLED', 'Process')
    $oldPlatform = [Environment]::GetEnvironmentVariable('NEXT_PUBLIC_SUONELO_PLATFORM', 'Process')
    $oldFlags = [Environment]::GetEnvironmentVariable('CARGO_ENCODED_RUSTFLAGS', 'Process')

    Push-Location -LiteralPath $APP_ROOT
    try {
        $env:CARGO_TARGET_DIR = Join-Path $APP_ROOT 'target'
        $env:NEXT_TELEMETRY_DISABLED = '1'
        $env:NEXT_PUBLIC_SUONELO_PLATFORM = 'win32'
        $env:CARGO_ENCODED_RUSTFLAGS = Get-PrivacyRustFlags

        Import-MsvcToolchain
        Install-FrontendDependencies
        Build-FrontendExport
        Build-WindowsBinary
        Invoke-WindowsPackaging
        Write-Success 'Windows x64 build and packaging complete.'
    } finally {
        [Environment]::SetEnvironmentVariable('CARGO_TARGET_DIR', $oldTarget, 'Process')
        [Environment]::SetEnvironmentVariable('NEXT_TELEMETRY_DISABLED', $oldTelemetry, 'Process')
        [Environment]::SetEnvironmentVariable('NEXT_PUBLIC_SUONELO_PLATFORM', $oldPlatform, 'Process')
        [Environment]::SetEnvironmentVariable('CARGO_ENCODED_RUSTFLAGS', $oldFlags, 'Process')
        Pop-Location
    }
}

Invoke-WindowsBuild

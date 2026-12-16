[CmdletBinding()]
param(
    [string]$ReleaseRoot = '',
    [string]$OutputRoot = '',
    [string]$FrontendLicensesPath = '',
    [switch]$Force,
    [switch]$Help
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$APP_ROOT = Split-Path -Parent $PSScriptRoot
$EXE_PATH = Join-Path $APP_ROOT 'target\x86_64-pc-windows-msvc\release\suonelo.exe'
$LICENSES_SRC = Join-Path $APP_ROOT 'docs\licenses'
$RESOLVED_RELEASE_ROOT = if ($OutputRoot) {
    $OutputRoot
} elseif ($ReleaseRoot) {
    $ReleaseRoot
} else {
    Join-Path $APP_ROOT 'release'
}

function Write-Info([string]$Message) { Write-Output "[INFO] $Message" }
function Write-Success([string]$Message) { Write-Output "[OK] $Message" }

function Show-Usage {
    Write-Output 'Package the built Windows x64 Suonelo binary into release folders, ZIP archive, and TXT checksum.'
    Write-Output ''
    Write-Output 'Usage: .\p.cmd -File scripts\package-win.ps1 [-ReleaseRoot DIR] [-FrontendLicensesPath FILE] [-Force] [-Help]'
    Write-Output ''
    Write-Output 'Options:'
    Write-Output '  -ReleaseRoot DIR             Base release directory (default: .\release)'
    Write-Output '  -OutputRoot DIR              Alias for -ReleaseRoot'
    Write-Output '  -FrontendLicensesPath FILE   Pre-generated FRONTEND-LICENSES.txt path (used in CI)'
    Write-Output '  -Force                       Overwrite existing release folder, ZIP, and TXT checksum'
    Write-Output '  -Help                        Show this help'
    Write-Output ''
    Write-Output 'Example:'
    Write-Output '  .\p.cmd -File scripts\package-win.ps1 -Force'
}

function Get-VerifiedVersion {
    $tauriConf = Join-Path $APP_ROOT 'tauri.conf.json'
    $version = (Get-Content -Raw -LiteralPath $tauriConf | ConvertFrom-Json).version
    if ($version -notmatch '^\d+\.\d+\.\d+$') {
        throw "Invalid application version in tauri.conf.json: $version"
    }
    return $version
}

function Assert-ReleaseInputsValid([string]$Version) {
    $genresPath = Join-Path $APP_ROOT 'src\backend\search\genres.json'
    $taxonomy = Get-Content -Raw -LiteralPath $genresPath | ConvertFrom-Json
    if ((-not $taxonomy.storefrontCoverageVerified) -or ($taxonomy.storefrontNodes -ne @($taxonomy.genres).Count)) {
        throw 'The bundled Qobuz genre taxonomy has not passed coverage verification.'
    }
    if (-not (Test-Path -LiteralPath $EXE_PATH -PathType Leaf)) {
        throw "Built Windows executable was not found at $EXE_PATH."
    }
    $productVersion = (Get-Item -LiteralPath $EXE_PATH).VersionInfo.ProductVersion
    if ($productVersion -notin @($Version, "$Version.0")) {
        throw "Executable version ($productVersion) does not match configured version ($Version)."
    }
}

function Prepare-OutputLocations([string]$StageDir, [string]$PackagesDir, [string]$ZipPath, [string]$ChecksumPath) {
    $existing = @(@($StageDir, $ZipPath, $ChecksumPath) | Where-Object { Test-Path -LiteralPath $_ })

    if ($existing.Count -gt 0) {
        if (-not $Force) {
            throw "Release output already exists for this version ($($existing -join ', ')). Pass -Force to replace it."
        }
        foreach ($path in $existing) {
            Remove-Item -LiteralPath $path -Recurse -Force
        }
    }
    New-Item -ItemType Directory -Force -Path (Join-Path $StageDir 'Licenses') | Out-Null
    New-Item -ItemType Directory -Force -Path $PackagesDir | Out-Null
}

function Write-FrontendLicenses([string]$DestinationPath) {
    if ($FrontendLicensesPath) {
        if (-not (Test-Path -LiteralPath $FrontendLicensesPath -PathType Leaf)) {
            throw "Pre-generated frontend license notice file was not found: $FrontendLicensesPath"
        }
        Copy-Item -LiteralPath $FrontendLicensesPath -Destination $DestinationPath -Force
        return
    }

    $pkg = Get-Content -Raw -LiteralPath (Join-Path $APP_ROOT 'package.json') | ConvertFrom-Json
    $lines = [System.Collections.Generic.List[string]]::new()
    foreach ($dependency in $pkg.dependencies.PSObject.Properties.Name) {
        $moduleDir = Join-Path $APP_ROOT (Join-Path 'node_modules' $dependency)
        $metadata = Get-Content -Raw -LiteralPath (Join-Path $moduleDir 'package.json') | ConvertFrom-Json
        $lines.Add("$dependency $($metadata.version)")
        $notices = @(Get-ChildItem -LiteralPath $moduleDir -File | Where-Object { $_.Name -match '^(license|licence|copying|notice)(\.|$)' } | Sort-Object Name)
        if ($notices.Count -eq 0) {
            $lines.Add("Declared license: $($metadata.license)")
        } else {
            foreach ($notice in $notices) {
                $lines.Add((Get-Content -Raw -LiteralPath $notice.FullName).TrimEnd("`r", "`n"))
            }
        }
        $lines.Add('')
    }
    [System.IO.File]::WriteAllText($DestinationPath, ($lines -join "`n") + "`n", [System.Text.UTF8Encoding]::new($false))
}

function Stage-WindowsRelease([string]$StageDir) {
    $payloadMap = [ordered]@{
        'suonelo.exe'                        = $EXE_PATH
        'CHANGELOG.md'                       = (Join-Path $APP_ROOT 'docs\CHANGELOG.md')
        'Licenses/REPOSITORY-MIT-LICENSE.txt' = (Join-Path $APP_ROOT 'LICENSE')
        'Licenses/APPLICATION-GPL-3.0.txt'   = (Join-Path $LICENSES_SRC 'APPLICATION-GPL-3.0.txt')
        'Licenses/DECIBRI-APACHE-2.0.txt'    = (Join-Path $LICENSES_SRC 'DECIBRI-APACHE-2.0.txt')
        'Licenses/JPEGLI-RS-AGPL-3.0.txt'    = (Join-Path $LICENSES_SRC 'JPEGLI-RS-AGPL-3.0.txt')
        'Licenses/SYMPHONIA-MPL-2.0.txt'     = (Join-Path $LICENSES_SRC 'SYMPHONIA-MPL-2.0.txt')
        'Licenses/RTRB-MIT.txt'              = (Join-Path $LICENSES_SRC 'RTRB-MIT.txt')
        'Licenses/RUBATO-MIT.txt'            = (Join-Path $LICENSES_SRC 'RUBATO-MIT.txt')
        'Licenses/FAST-IMAGE-RESIZE-MIT.txt' = (Join-Path $LICENSES_SRC 'FAST-IMAGE-RESIZE-MIT.txt')
        'Licenses/MOXCMS-BSD-3-CLAUSE.txt'   = (Join-Path $LICENSES_SRC 'MOXCMS-BSD-3-CLAUSE.txt')
        'Licenses/ZUNE-MIT.txt'              = (Join-Path $LICENSES_SRC 'ZUNE-MIT.txt')
        'Licenses/LUCIDE-LICENSE.txt'        = (Join-Path $LICENSES_SRC 'LUCIDE-LICENSE.txt')
        'Licenses/SPACE-GROTESK-OFL.txt'     = (Join-Path $LICENSES_SRC 'SPACE-GROTESK-OFL.txt')
        'Licenses/ASSET-NOTICES.md'          = (Join-Path $LICENSES_SRC 'ASSET-NOTICES.windows.md')
    }

    $expectedHashes = @{}
    foreach ($relPath in $payloadMap.Keys) {
        $src = $payloadMap[$relPath]
        if (-not (Test-Path -LiteralPath $src -PathType Leaf)) {
            throw "Required release payload file is missing: $src"
        }
        $dest = Join-Path $StageDir ($relPath.Replace('/', '\'))
        Copy-Item -LiteralPath $src -Destination $dest -Force
        $expectedHashes[$relPath] = (Get-FileHash -LiteralPath $dest -Algorithm SHA256).Hash
    }

    $frontendRel = 'Licenses/FRONTEND-LICENSES.txt'
    $frontendDest = Join-Path $StageDir 'Licenses\FRONTEND-LICENSES.txt'
    Write-FrontendLicenses -DestinationPath $frontendDest
    $expectedHashes[$frontendRel] = (Get-FileHash -LiteralPath $frontendDest -Algorithm SHA256).Hash
    return $expectedHashes
}

function New-VerifiedZipArchive([string]$StageDir, [string]$ZipPath, [hashtable]$ExpectedHashes) {
    Add-Type -AssemblyName System.IO.Compression
    Add-Type -AssemblyName System.IO.Compression.FileSystem

    [System.IO.Compression.ZipFile]::CreateFromDirectory(
        $StageDir,
        $ZipPath,
        [System.IO.Compression.CompressionLevel]::Optimal,
        $false
    )

    $archive = [System.IO.Compression.ZipFile]::OpenRead($ZipPath)
    try {
        $actualMap = @{}
        foreach ($entry in $archive.Entries) {
            if ($entry.FullName.EndsWith('/')) { continue }
            $normalized = $entry.FullName.Replace('\', '/')
            if ($actualMap.ContainsKey($normalized)) {
                throw "Duplicate ZIP entry found: $normalized"
            }
            $actualMap[$normalized] = $entry
        }

        $expectedKeys = @($ExpectedHashes.Keys | Sort-Object)
        $actualKeys = @($actualMap.Keys | Sort-Object)
        if (Compare-Object $expectedKeys $actualKeys -CaseSensitive) {
            throw 'The portable ZIP has unexpected or missing entries.'
        }

        foreach ($key in $expectedKeys) {
            $stream = $actualMap[$key].Open()
            try {
                $archivedHash = (Get-FileHash -InputStream $stream -Algorithm SHA256).Hash
                if ($archivedHash -ne $ExpectedHashes[$key]) {
                    throw "ZIP integrity verification failed for $key."
                }
            } finally {
                $stream.Dispose()
            }
        }
    } finally {
        $archive.Dispose()
    }
}

function Write-ChecksumTextFile([string]$ZipPath, [string]$ChecksumPath) {
    $sha256 = (Get-FileHash -LiteralPath $ZipPath -Algorithm SHA256).Hash.ToLowerInvariant()
    $zipLeaf = Split-Path -Leaf $ZipPath
    [System.IO.File]::WriteAllText($ChecksumPath, "$sha256  $zipLeaf`n", [System.Text.ASCIIEncoding]::new())
    return $sha256
}

function Invoke-WindowsPackage {
    if ($Help) {
        Show-Usage
        return
    }

    $version = Get-VerifiedVersion
    Assert-ReleaseInputsValid -Version $version

    $artifactBase = "suonelo-$version-win-x64"
    $stageDir = Join-Path $RESOLVED_RELEASE_ROOT $artifactBase
    $packagesDir = Join-Path $RESOLVED_RELEASE_ROOT 'packages\win'
    $zipPath = Join-Path $packagesDir "$artifactBase.zip"
    $checksumPath = Join-Path $packagesDir "$artifactBase.txt"

    Prepare-OutputLocations -StageDir $stageDir -PackagesDir $packagesDir -ZipPath $zipPath -ChecksumPath $checksumPath
    Write-Info "Staging release files into $stageDir..."
    $expectedHashes = Stage-WindowsRelease -StageDir $stageDir
    Write-Info "Creating and verifying $zipPath..."
    New-VerifiedZipArchive -StageDir $stageDir -ZipPath $zipPath -ExpectedHashes $expectedHashes
    $sha256 = Write-ChecksumTextFile -ZipPath $zipPath -ChecksumPath $checksumPath

    Write-Success "Release folder: $stageDir"
    Write-Success "Release package: $zipPath"
    Write-Success "Checksum file: $checksumPath ($sha256)"
}

Invoke-WindowsPackage

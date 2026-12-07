param(
    [string]$OutputRoot = (Split-Path -Parent $PSScriptRoot),
    [string]$FrontendLicensesPath = ''
)

$ErrorActionPreference = 'Stop'
$appRoot = Split-Path -Parent $PSScriptRoot
$exe = Join-Path $appRoot 'target/x86_64-pc-windows-msvc/release/suonelo.exe'
$version = (Get-Content -Raw -LiteralPath (Join-Path $appRoot 'tauri.conf.json') | ConvertFrom-Json).version
$taxonomy = Get-Content -Raw -LiteralPath (Join-Path $appRoot 'src/backend/search/genres.json') | ConvertFrom-Json
if (-not $taxonomy.storefrontCoverageVerified -or $taxonomy.storefrontNodes -ne $taxonomy.genres.Count) {
    throw 'The bundled Qobuz genre taxonomy has not passed coverage verification.'
}
if ((Get-Item -LiteralPath $exe).VersionInfo.ProductVersion -ne $version) {
    throw 'The executable version does not match the portable package version.'
}
$stage = Join-Path $OutputRoot "suonelo-$version-windows-x64"
$zip = Join-Path $OutputRoot "suonelo-$version-windows-x64.zip"
if ((Test-Path -LiteralPath $stage) -or (Test-Path -LiteralPath $zip) -or (Test-Path -LiteralPath "$zip.sha256")) {
    throw 'A package already exists at this location. Use a new output root for the candidate.'
}
New-Item -ItemType Directory -Force -Path $stage | Out-Null

$files = [ordered]@{
    'suonelo.exe' = $exe
    'REPOSITORY-MIT-LICENSE.txt' = (Join-Path $appRoot 'LICENSE')
    'APPLICATION-GPL-3.0.txt' = (Join-Path $appRoot 'licenses/APPLICATION-GPL-3.0.txt')
    'DECIBRI-APACHE-2.0.txt' = (Join-Path $appRoot 'licenses/DECIBRI-APACHE-2.0.txt')
    'JPEGLI-RS-AGPL-3.0.txt' = (Join-Path $appRoot 'licenses/JPEGLI-RS-AGPL-3.0.txt')
    'SYMPHONIA-MPL-2.0.txt' = (Join-Path $appRoot 'licenses/SYMPHONIA-MPL-2.0.txt')
    'RTRB-MIT.txt' = (Join-Path $appRoot 'licenses/RTRB-MIT.txt')
    'RUBATO-MIT.txt' = (Join-Path $appRoot 'licenses/RUBATO-MIT.txt')
    'FAST-IMAGE-RESIZE-MIT.txt' = (Join-Path $appRoot 'licenses/FAST-IMAGE-RESIZE-MIT.txt')
    'MOXCMS-BSD-3-CLAUSE.txt' = (Join-Path $appRoot 'licenses/MOXCMS-BSD-3-CLAUSE.txt')
    'ZUNE-MIT.txt' = (Join-Path $appRoot 'licenses/ZUNE-MIT.txt')
    'LUCIDE-LICENSE.txt' = (Join-Path $appRoot 'licenses/LUCIDE-LICENSE.txt')
    'SPACE-GROTESK-OFL.txt' = (Join-Path $appRoot 'licenses/SPACE-GROTESK-OFL.txt')
    'ASSET-NOTICES.md' = (Join-Path $appRoot 'docs/ASSET-NOTICES.windows.md')
    'CHANGELOG.md' = (Join-Path $appRoot 'docs/CHANGELOG.md')
    'README.md' = (Join-Path $appRoot 'README.md')
}
$frontendPath = Join-Path $stage 'FRONTEND-LICENSES.txt'
if ($FrontendLicensesPath) {
    if (-not (Test-Path -LiteralPath $FrontendLicensesPath -PathType Leaf)) {
        throw "Pre-generated frontend license notice file was not found: $FrontendLicensesPath"
    }
    Copy-Item -LiteralPath $FrontendLicensesPath -Destination $frontendPath -Force
} else {
    $frontendNotices = foreach ($dependency in (Get-Content -Raw -LiteralPath (Join-Path $appRoot 'package.json') | ConvertFrom-Json).dependencies.PSObject.Properties.Name) {
        $module = Join-Path $appRoot "node_modules/$dependency"
        $metadata = Get-Content -Raw -LiteralPath (Join-Path $module 'package.json') | ConvertFrom-Json
        "$dependency $($metadata.version)"
        $notices = Get-ChildItem -LiteralPath $module -File | Where-Object { $_.Name -match '^(license|licence|copying|notice)(\.|$)' }
        if ($notices.Count -eq 0) { "Declared license: $($metadata.license)" }
        foreach ($notice in $notices) { Get-Content -Raw -LiteralPath $notice.FullName }
        ""
    }
    $frontendNotices | Set-Content -Encoding utf8 -LiteralPath $frontendPath
}
$archiveFiles = foreach ($name in $files.Keys) {
    $path = Join-Path $stage $name
    Copy-Item -LiteralPath $files[$name] -Destination $path -Force
    $path
}
Compress-Archive -LiteralPath @($archiveFiles; $frontendPath) -DestinationPath $zip
$archive = [IO.Compression.ZipFile]::OpenRead($zip)
try {
    $expected = @($files.Keys; 'FRONTEND-LICENSES.txt')
    if (Compare-Object ($expected | Sort-Object) ($archive.Entries.FullName | Sort-Object) -CaseSensitive) {
        throw 'The portable ZIP has unexpected or missing entries.'
    }
    foreach ($entry in $archive.Entries) {
        $stream = $entry.Open()
        try {
            $archivedHash = (Get-FileHash -InputStream $stream -Algorithm SHA256).Hash
            $expectedHash = (Get-FileHash -LiteralPath (Join-Path $stage $entry.Name) -Algorithm SHA256).Hash
            if ($archivedHash -ne $expectedHash) { throw "ZIP verification failed for $($entry.Name)." }
        } finally {
            $stream.Dispose()
        }
    }
} finally {
    $archive.Dispose()
}
$sha256 = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLowerInvariant()
"$sha256  $(Split-Path -Leaf $zip)" | Set-Content -LiteralPath "$zip.sha256" -Encoding ascii
Write-Output "Created $zip"

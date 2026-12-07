# Creates codec-only fixtures beneath ignored target. Never reads a personal profile.
# Public catalog art is test input only and must not be packaged or committed.
#Requires -Version 7.0
$ErrorActionPreference = 'Stop'
if (-not $IsWindows) { throw 'Run qualification only on the current Windows host.' }
$projectRoot = Split-Path -Parent $PSScriptRoot
$fixtureRoot = Join-Path $projectRoot 'src-tauri/target/v1.0.13-phase04a-logs/fixtures'
New-Item -ItemType Directory -Force -Path $fixtureRoot | Out-Null
$sources = @(
    @{ File='cover-photo.jpg'; Url='https://static.qobuz.com/images/covers/05/46/0088807234605_600.jpg'; Sha256='03728a3ed014ed31b4df14795c71cfbd71bb07a8efceee2534d8597c4437e8e9'; Credit='Qobuz catalog cover; rights remain with its owner; test-only local input.' },
    @{ File='cmyk.icc'; Url='https://raw.githubusercontent.com/awxkee/moxcms/c4affa196727d17f21a7f6f148a558867decb470/assets/us_swop_coated.icc'; Sha256='0ac00fe6f03901bfd06ef70e72ec2c55fa3c043c6c34c0b6d70f06cc7a40a822'; Credit='Exact moxcms 0.8.1 source revision test profile; test-only input.' },
    @{ File='animated-offset.webp'; Url='https://raw.githubusercontent.com/image-rs/image-webp/a82237884975794e69cdeee16226ab0c7be20c6c/tests/images/animated/reset_animation.webp'; Sha256='900c90b29f540c95b2d2b24db7d82101a7db767f02f0cf5b57bc2e2083fc96ef'; Credit='image-webp generated animation regression fixture; see tests/CREDITS.md at the same revision.' }
)
foreach ($source in $sources) {
    $target = Join-Path $fixtureRoot $source.File
    if (-not (Test-Path -LiteralPath $target)) { Invoke-WebRequest -Uri $source.Url -OutFile $target }
    if ((Get-FileHash -LiteralPath $target -Algorithm SHA256).Hash.ToLowerInvariant() -ne $source.Sha256) {
        throw "Fixture hash changed: $($source.File). Re-qualification requires deliberate review."
    }
}
function Invoke-Magick([string[]]$Arguments) {
    & magick @Arguments
    if ($LASTEXITCODE -ne 0) { throw "ImageMagick failed: $Arguments" }
}
$photo = Join-Path $fixtureRoot 'cover-photo.jpg'
$cmyk = Join-Path $fixtureRoot 'cmyk-photo.jpg'
Invoke-Magick @($photo,'-colorspace','CMYK','-profile',(Join-Path $fixtureRoot 'cmyk.icc'),$cmyk)
$referenceProfile = Join-Path $env:WINDIR 'System32/spool/drivers/color/sRGB Color Space Profile.icm'
if (-not (Test-Path -LiteralPath $referenceProfile)) { throw 'Independent LittleCMS reference requires the Windows sRGB profile.' }
Invoke-Magick @($cmyk,'-profile',$referenceProfile,(Join-Path $fixtureRoot 'cmyk-reference.png'))
Invoke-Magick @('-size','1200x600','xc:#121212','-font','Arial','-pointsize','48','-fill','#ff3060','-annotate','+30+120','suonelo  Colored type  0123456789','-fill','#36ccff','-annotate','+30+240','Bilinear resize  RGB  4:2:0 / 4:4:4',(Join-Path $fixtureRoot 'colored-text.png'))
Invoke-Magick @('-size','100x60','xc:red','-delay','10','-size','100x60','xc:blue','-delay','10','-loop','0',(Join-Path $fixtureRoot 'animated.gif'))
Invoke-Magick @($photo,'-crop','600x285+0+30','+repage',(Join-Path $fixtureRoot 'playlist-card.png'))
Invoke-Magick @($photo,'-crop','600x400+0+200','+repage',(Join-Path $fixtureRoot 'playlist-detail.png'))
$files = Get-ChildItem -LiteralPath $fixtureRoot -File | ForEach-Object {
    @{ File=$_.Name; Bytes=$_.Length; Sha256=(Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash.ToLowerInvariant() }
}
$hostEvidence = @{
    CapturedUtc=[DateTime]::UtcNow.ToString('o')
    OsDescription=[System.Runtime.InteropServices.RuntimeInformation]::OSDescription
    Architecture=[System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString()
    Cpu=([Microsoft.Win32.Registry]::GetValue('HKEY_LOCAL_MACHINE\HARDWARE\DESCRIPTION\System\CentralProcessor\0','ProcessorNameString','Unknown')).Trim()
    PowerScheme=(& powercfg /getactivescheme | Out-String).Trim()
    Rustc=(& rustc -Vv | Out-String).Trim()
    Cargo=(& cargo -V | Out-String).Trim()
    RustFlags=$env:RUSTFLAGS
    CargoEncodedRustFlags=$env:CARGO_ENCODED_RUSTFLAGS
    CargoIncremental=$env:CARGO_INCREMENTAL
}
$manifest = @{ Host=$hostEvidence; Sources=$sources; Files=@($files); ImageMagick=(& magick -version | Select-Object -First 1); ReferenceProfileSha256=(Get-FileHash -LiteralPath $referenceProfile -Algorithm SHA256).Hash.ToLowerInvariant(); Notes='Rust qualification generates bounded synthetic PNG/orientation/P3 fixtures outside each timed transform; source is qualification/fixtures.rs. Playlist fixtures are explicitly derived distinct crops, not claims about provider catalog compositions.' }
$manifest | ConvertTo-Json -Depth 8 | Set-Content -LiteralPath (Join-Path $fixtureRoot 'manifest.json') -Encoding utf8
Write-Output "Prepared and hash-verified codec fixtures: $fixtureRoot"

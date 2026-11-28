<#
.SYNOPSIS
    RefClip All-in-One Windows Installer (Rust Native Host + Studio Gallery + Chrome/Edge Native Messaging).
.EXAMPLE
    powershell -ExecutionPolicy Bypass -File .\install.ps1
    powershell -ExecutionPolicy Bypass -File .\install.ps1 -CollectionRoot "D:\RefClip\collection" -OriginalsRoot "D:\RefClip\originals"
#>
param(
    [string]$CollectionRoot = "",
    [string]$OriginalsRoot = "",
    [switch]$Rebuild,
    [switch]$SkipBuild
)

$ErrorActionPreference = "Stop"
$Root = Split-Path -Parent $MyInvocation.MyCommand.Path
$BinDir = Join-Path $Root "bin"
New-Item -ItemType Directory -Force $BinDir | Out-Null

$HostExe = Join-Path $BinDir "refclip-host.exe"
$GalleryExe = Join-Path $BinDir "refgallery.exe"
$ServeExe = Join-Path $BinDir "refserve.exe"
$ManifestPath = Join-Path $BinDir "com.refclip.host.json"
$ConfigPath = Join-Path $BinDir "refclip.config.json"

# 1. Build Rust binaries (refclip-host, refgallery, refserve) if missing or -Rebuild specified
if (-not $SkipBuild -and ($Rebuild -or -not (Test-Path $HostExe) -or -not (Test-Path $GalleryExe) -or -not (Test-Path $ServeExe))) {
    $cargo = Get-Command cargo -ErrorAction SilentlyContinue
    if (-not $cargo -and (Test-Path "$env:USERPROFILE\.cargo\bin\cargo.exe")) {
        $env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"
    }
    if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
        throw "Rust toolchain (cargo) not found. Install from https://rustup.rs and re-run install.ps1."
    }

    Write-Host "[1/4] Building Studio Gallery (refgallery + refserve)..."
    Push-Location (Join-Path $Root "gallery")
    try {
        cargo build --release --bin refgallery --bin refserve
        if ($LASTEXITCODE -ne 0) { throw "gallery build failed" }
        Copy-Item "target\release\refgallery.exe" $GalleryExe -Force
        Copy-Item "target\release\refserve.exe" $ServeExe -Force
    } finally { Pop-Location }

    Write-Host "[2/4] Building RefClip Native Host (refclip-host)..."
    Push-Location (Join-Path $Root "native")
    try {
        cargo build --release -j 1
        if ($LASTEXITCODE -ne 0) { throw "native host build failed" }
        Copy-Item "target\release\refclip-host.exe" $HostExe -Force
    } finally { Pop-Location }
}

if (-not (Test-Path $HostExe)) {
    throw "refclip-host.exe not found at $HostExe"
}

# 2. Initialize local refclip.config.json (never overwrites an existing config unless explicit params passed)
if (-not (Test-Path $ConfigPath) -or $CollectionRoot -or $OriginalsRoot) {
    $defaultBase = Join-Path $env:USERPROFILE "RefClip"
    $col = if ($CollectionRoot) { $CollectionRoot } else { Join-Path $defaultBase "collection" }
    $orig = if ($OriginalsRoot) { $OriginalsRoot } else { Join-Path $defaultBase "originals" }

    New-Item -ItemType Directory -Force (Join-Path $col "22_X(미분류)") | Out-Null
    New-Item -ItemType Directory -Force (Join-Path $col "23_핀터레스트(미분류)") | Out-Null
    New-Item -ItemType Directory -Force $orig | Out-Null

    $cfgObj = [ordered]@{
        collection_root     = $col
        originals_root      = $orig
        refgallery_bin      = $GalleryExe
        refserve_bin        = $ServeExe
        default_x_section   = "22_X(미분류)"
        default_pin_section = "23_핀터레스트(미분류)"
        serve_port          = 5191
    }
    $utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    [IO.File]::WriteAllText($ConfigPath, ($cfgObj | ConvertTo-Json -Depth 4) + "`n", $utf8NoBom)
    Write-Host "[3/4] Wrote local config: $ConfigPath"
} else {
    Write-Host "[3/4] Preserving existing local config: $ConfigPath"
}

# 3. Generate Native Messaging manifest pointing to exact installed binary path
$nmManifest = [ordered]@{
    name            = "com.refclip.host"
    description     = "RefClip Rust Native Messaging Host (X & Pinterest Reference Collector)"
    path            = $HostExe
    type            = "stdio"
    allowed_origins = @("chrome-extension://daldnechcmdcfdblgjdifhpiiepofeaa/")
}
$utf8NoBom = New-Object System.Text.UTF8Encoding($false)
[IO.File]::WriteAllText($ManifestPath, ($nmManifest | ConvertTo-Json -Depth 4) + "`n", $utf8NoBom)

# 4. Register Native Messaging Host for Chrome & Edge (HKCU — no admin required)
$RegPaths = @(
    "HKCU:\Software\Google\Chrome\NativeMessagingHosts\com.refclip.host",
    "HKCU:\Software\Microsoft\Edge\NativeMessagingHosts\com.refclip.host"
)
foreach ($RegPath in $RegPaths) {
    New-Item -Path $RegPath -Force | Out-Null
    Set-ItemProperty -Path $RegPath -Name "(default)" -Value $ManifestPath
    Write-Host "Registered: $RegPath -> $ManifestPath"
}

Write-Host ""
Write-Host "[4/4] Running Host Self-Check..."
& $HostExe --check

Write-Host ""
Write-Host "Next Step — Load the Chrome / Edge Extension:"
Write-Host "  1. Open chrome://extensions (or edge://extensions)"
Write-Host "  2. Enable 'Developer mode' (top-right)"
Write-Host "  3. Click 'Load unpacked' -> select: $(Join-Path $Root 'extension')"
Write-Host "  4. Fixed Extension ID (daldnechcmdcfdblgjdifhpiiepofeaa) connects automatically!"

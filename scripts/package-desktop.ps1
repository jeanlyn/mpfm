param(
    [Parameter(Mandatory = $true)]
    [string]$Version,

    [ValidateSet("x86_64", "aarch64")]
    [string]$Arch = "x86_64",

    [string]$Binary = "target/release/multi-protocol-file-manager.exe",

    [string]$OutDir = "dist"
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$cleanVersion = $Version.TrimStart("v")

if (-not (Test-Path -Path $Binary -PathType Leaf)) {
    throw "Desktop binary not found: $Binary"
}

$bundleName = "mpfm-v$cleanVersion-desktop-windows-$Arch"
$stageRoot = Join-Path ([System.IO.Path]::GetTempPath()) ("mpfm-pkg-" + [System.Guid]::NewGuid().ToString("N"))
$bundleDir = Join-Path $stageRoot $bundleName

try {
    New-Item -ItemType Directory -Force -Path $bundleDir | Out-Null
    New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

    Copy-Item -Path $Binary -Destination (Join-Path $bundleDir "multi-protocol-file-manager.exe") -Force

    if (Test-Path -Path "LICENSE" -PathType Leaf) {
        Copy-Item -Path "LICENSE" -Destination (Join-Path $bundleDir "LICENSE") -Force
    }
    if (Test-Path -Path "README.md" -PathType Leaf) {
        Copy-Item -Path "README.md" -Destination (Join-Path $bundleDir "README.md") -Force
    }

    $archivePath = Join-Path $OutDir "$bundleName.zip"
    if (Test-Path -Path $archivePath) {
        Remove-Item -Path $archivePath -Force
    }

    Compress-Archive -Path $bundleDir -DestinationPath $archivePath -Force
    Write-Host "[package-desktop] created $archivePath"
}
finally {
    if (Test-Path -Path $stageRoot) {
        Remove-Item -Path $stageRoot -Recurse -Force
    }
}

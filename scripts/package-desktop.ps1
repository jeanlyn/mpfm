param(
    [Parameter(Mandatory = $true)]
    [string]$Version,

    [ValidateSet("x86_64", "aarch64")]
    [string]$Arch = "x86_64",

    [string]$Binary = "target/release/multi-protocol-file-manager.exe",

    [string]$OutDir = "dist",

    [switch]$SkipInstaller
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$cleanVersion = $Version.TrimStart("v")
$coreVersion = ($cleanVersion -split "[-+]")[0]
$verParts = $coreVersion.Split(".")
if ($verParts.Count -lt 3) {
    throw "Invalid semantic version: $Version"
}
$viVersion = "{0}.{1}.{2}.0" -f $verParts[0], $verParts[1], $verParts[2]

if (-not (Test-Path -Path $Binary -PathType Leaf)) {
    throw "Desktop binary not found: $Binary"
}

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$resolvedBinary = (Resolve-Path $Binary).Path
$iconFile = Join-Path $repoRoot "icons\icon.ico"
if (-not (Test-Path -Path $iconFile -PathType Leaf)) {
    throw "Windows icon not found: $iconFile"
}

New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$resolvedOutDir = (Resolve-Path $OutDir).Path

$bundleName = "mpfm-v$cleanVersion-desktop-windows-$Arch"
$stageRoot = Join-Path ([System.IO.Path]::GetTempPath()) ("mpfm-pkg-" + [System.Guid]::NewGuid().ToString("N"))
$bundleDir = Join-Path $stageRoot $bundleName

try {
    New-Item -ItemType Directory -Force -Path $bundleDir | Out-Null

    Copy-Item -Path $resolvedBinary -Destination (Join-Path $bundleDir "multi-protocol-file-manager.exe") -Force

    $licenseFile = Join-Path $repoRoot "LICENSE"
    if (Test-Path -Path $licenseFile -PathType Leaf) {
        Copy-Item -Path $licenseFile -Destination (Join-Path $bundleDir "LICENSE") -Force
    }
    $readmeFile = Join-Path $repoRoot "README.md"
    if (Test-Path -Path $readmeFile -PathType Leaf) {
        Copy-Item -Path $readmeFile -Destination (Join-Path $bundleDir "README.md") -Force
    }

    $archivePath = Join-Path $resolvedOutDir "$bundleName.zip"
    if (Test-Path -Path $archivePath) {
        Remove-Item -Path $archivePath -Force
    }

    Compress-Archive -Path $bundleDir -DestinationPath $archivePath -Force
    Write-Host "[package-desktop] created $archivePath"

    if (-not $SkipInstaller) {
        $makensis = $null
        $cmd = Get-Command "makensis.exe" -ErrorAction SilentlyContinue
        if ($null -ne $cmd) {
            $makensis = $cmd.Source
        }
        if (-not $makensis) {
            foreach ($candidate in @(
                "C:\Program Files (x86)\NSIS\makensis.exe",
                "C:\Program Files\NSIS\makensis.exe"
            )) {
                if (Test-Path -Path $candidate -PathType Leaf) {
                    $makensis = $candidate
                    break
                }
            }
        }
        if (-not $makensis) {
            throw "NSIS compiler (makensis.exe) not found. Install NSIS or pass -SkipInstaller."
        }

        $nsiScript = Join-Path $repoRoot "scripts\windows-installer.nsi"
        if (-not (Test-Path -Path $nsiScript -PathType Leaf)) {
            throw "NSIS installer script not found: $nsiScript"
        }

        $installerPath = Join-Path $resolvedOutDir "$bundleName-setup.exe"
        if (Test-Path -Path $installerPath) {
            Remove-Item -Path $installerPath -Force
        }

        $nsiArgs = @(
            "/INPUTCHARSET", "UTF8",
            "/V3",
            "-DAPP_VERSION=$cleanVersion",
            "-DVI_VERSION=$viVersion",
            "-DSOURCE_EXE=$resolvedBinary",
            "-DICON_FILE=$iconFile",
            "-DOUT_FILE=$installerPath"
        )
        if (Test-Path -Path $licenseFile -PathType Leaf) {
            $nsiArgs += "-DLICENSE_FILE=$licenseFile"
        }
        if (Test-Path -Path $readmeFile -PathType Leaf) {
            $nsiArgs += "-DREADME_FILE=$readmeFile"
        }
        $nsiArgs += $nsiScript

        & $makensis @nsiArgs
        if ($LASTEXITCODE -ne 0) {
            throw "makensis.exe failed with exit code $LASTEXITCODE"
        }
        if (-not (Test-Path -Path $installerPath -PathType Leaf)) {
            throw "Expected Windows installer was not produced: $installerPath"
        }

        Write-Host "[package-desktop] created $installerPath"
    }
}
finally {
    if (Test-Path -Path $stageRoot) {
        Remove-Item -Path $stageRoot -Recurse -Force
    }
}

<#
.SYNOPSIS
  Publishes the Toolbox (Deckino.Tools) as a Velopack release and uploads it to the bucket's toolbox/ prefix.

.DESCRIPTION
  Installed copies (from Setup.exe) offer the new release on their sidebar's update button at their next start, or
  within a minute if open (app/src/updates.rs). The pack id, main exe name and prefix are the C# Toolbox's, so its
  installs update into this one. Updates never install prerequisites, so the VC++ runtime ships beside the exe. The
  upload uses the bucket connection saved on this PC's Dataset Sync page. The release, Setup.exe included, is also
  left in publish\releases.

.PARAMETER SkipUpload
  Pack the release without uploading it, into publish\releases-local: a release the bucket never got must not be the
  base of the next uploaded delta (installs would patch the wrong version and loop on the update, as 2026.1201.736 did).

.PARAMETER NoDelta
  Pack no delta, so every install downloads the full package (after a bad delta went out).
#>
[CmdletBinding()]
param([switch]$SkipUpload, [switch]$NoDelta)

$ErrorActionPreference = "Stop"
$projectRoot = Split-Path -Parent $PSScriptRoot
$codeRoot = Split-Path -Parent $projectRoot
$trainingRoot = Join-Path $projectRoot "training"
$publishRoot = Join-Path $projectRoot $(if ($SkipUpload) { "publish\Deckino.Toolbox-win-x64-local" } else { "publish\Deckino.Toolbox-win-x64" })
$releasesRoot = Join-Path $projectRoot $(if ($SkipUpload) { "publish\releases-local" } else { "publish\releases" })

. (Join-Path $PSScriptRoot "toolbox-version.ps1")
$localNewest = Get-NewestToolboxPackage $releasesRoot
Push-Location $codeRoot
try {
    dotnet tool restore | Out-Null
    if (-not $SkipUpload) {
        # The Toolbox's own bucket connection (DPAPI), readable only by this Windows user.
        $credentialsPath = Join-Path $env:LOCALAPPDATA "Deckino\dataset-sync.credentials"
        if (-not (Test-Path -LiteralPath $credentialsPath)) {
            throw "No bucket connection on this PC. Save one on the Toolbox's Dataset Sync page, or pass -SkipUpload."
        }
        Add-Type -AssemblyName System.Security
        $clear = [Security.Cryptography.ProtectedData]::Unprotect(
            [IO.File]::ReadAllBytes($credentialsPath),
            [Text.Encoding]::UTF8.GetBytes("Deckino.CameraDatasetSync.v1"),
            [Security.Cryptography.DataProtectionScope]::CurrentUser)
        $bucket = [Text.Encoding]::UTF8.GetString($clear) | ConvertFrom-Json
        $bucketArgs = @("--endpoint", $bucket.Endpoint, "--bucket", $bucket.Bucket, "--region", $bucket.Region, "--prefix", "toolbox")
        if (-not $bucket.ForcePathStyle) { $bucketArgs += "--disablePathStyle" }

        # The delta is built against the newest release in publish\releases, and installs patch the newest release the
        # bucket has: when they differ every install fails to patch and loops on the update (2026.1201.736). Check first.
        $remoteRoot = Join-Path ([IO.Path]::GetTempPath()) ("deckino-toolbox-feed-" + [guid]::NewGuid())
        # The keys go through the environment (the AWS SDK reads them), not the command line other processes can read.
        $env:AWS_ACCESS_KEY_ID = $bucket.AccessKeyId
        $env:AWS_SECRET_ACCESS_KEY = $bucket.SecretAccessKey
        try { dotnet vpk download s3 --outputDir $remoteRoot @bucketArgs }
        finally { Remove-Item Env:AWS_ACCESS_KEY_ID, Env:AWS_SECRET_ACCESS_KEY -ErrorAction SilentlyContinue }
        if ($LASTEXITCODE -ne 0) { throw "vpk download failed with exit code $LASTEXITCODE." }
        $remoteNewest = Get-NewestToolboxPackage $remoteRoot
        if (-not $remoteNewest) { throw "Could not find the bucket's newest Toolbox release." }
        if (-not $NoDelta) {
            if ($localNewest -ne $remoteNewest) {
                $hint = if (-not $localNewest -or $localNewest -lt $remoteNewest) { "Copy it in from $remoteRoot" } else { "Remove the newer stray release" }
                throw "The bucket's newest release is $remoteNewest but publish\releases has $localNewest. A delta built on it would make installs loop on the update. $hint, or pass -NoDelta."
            }
            $remoteFile = Join-Path $remoteRoot "Deckino.Toolbox-$remoteNewest-full.nupkg"
            $localFile = Join-Path $releasesRoot "Deckino.Toolbox-$remoteNewest-full.nupkg"
            if ((Get-FileHash $remoteFile -Algorithm SHA1).Hash -ne (Get-FileHash $localFile -Algorithm SHA1).Hash) {
                throw "publish\releases' copy of $remoteNewest differs from the bucket's. A delta built on it would make installs loop on the update. Replace it with $remoteFile, or pass -NoDelta."
            }
        }
        Remove-Item -LiteralPath $remoteRoot -Recurse -Force
        # A failed upload may have left a newer local file. Never reuse its ID.
        if (-not $localNewest -or $remoteNewest -gt $localNewest) { $localNewest = $remoteNewest }
    }
}
finally { Pop-Location }

$release = Get-NextToolboxVersion $localNewest
$previousVersion = $env:DECKINO_TOOLBOX_VERSION
Push-Location $projectRoot
try {
    $env:DECKINO_TOOLBOX_VERSION = $release.Display
    cargo build --release -p deckino-tools
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed with exit code $LASTEXITCODE." }
}
finally {
    $env:DECKINO_TOOLBOX_VERSION = $previousVersion
    Pop-Location
}

if (Test-Path -LiteralPath $publishRoot) { Remove-Item -LiteralPath $publishRoot -Recurse -Force }
New-Item -ItemType Directory -Force $publishRoot | Out-Null
# Named as the C# Toolbox's exe: its installs launch the app by that name.
Copy-Item (Join-Path $projectRoot "target\release\deckino-tools.exe") (Join-Path $publishRoot "Deckino.Toolbox.exe")
# The exe loads these at start. ONNX Runtime (Set Annotation's OCR) links DirectML and the dynamic VC++ runtime, and
# Velopack updates never install prerequisites, so the runtime ships beside the exe (app-local).
Copy-Item (Join-Path $projectRoot "target\release\DirectML.dll") $publishRoot
$crt = Get-ChildItem "$env:ProgramFiles\Microsoft Visual Studio\*\*\VC\Redist\MSVC\*\x64\Microsoft.VC*.CRT" -Directory |
    Sort-Object { [version]$_.Parent.Parent.Name } | Select-Object -Last 1
if (-not $crt) { throw "No VC++ redist folder found under Visual Studio." }
foreach ($dll in "msvcp140.dll", "msvcp140_1.dll", "vcruntime140.dll", "vcruntime140_1.dll") { Copy-Item (Join-Path $crt.FullName $dll) $publishRoot }

# The training package beside the exe (TrainingPaths::bundled_project_root): sources, requirements, tools.
$training = Join-Path $publishRoot "training"
New-Item -ItemType Directory -Force (Join-Path $training "runtime-tools") | Out-Null
foreach ($file in "pyproject.toml", "requirements-cuda.txt", "README.md") { Copy-Item (Join-Path $trainingRoot $file) $training }
Copy-Item (Join-Path $trainingRoot "runtime-tools\*.ps1") (Join-Path $training "runtime-tools")
Get-ChildItem (Join-Path $trainingRoot "src") -Recurse -Filter *.py |
    Where-Object { $_.FullName -notmatch '([\\/])(tests|__pycache__|\.venv)([\\/]|$)' } |
    ForEach-Object {
        $target = Join-Path $training ($_.FullName.Substring($trainingRoot.Length + 1))
        New-Item -ItemType Directory -Force (Split-Path -Parent $target) | Out-Null
        Copy-Item $_.FullName $target
    }

$requiredFiles = @(
    "Deckino.Toolbox.exe",
    "DirectML.dll",
    "vcruntime140_1.dll",
    "training\src\deckino_training\cli.py",
    "training\src\deckino_training\extraction_suggestion.py",
    "training\requirements-cuda.txt",
    "training\runtime-tools\verify-python-signature.ps1"
)
$missingFiles = $requiredFiles | Where-Object { -not (Test-Path -LiteralPath (Join-Path $publishRoot $_) -PathType Leaf) }
if ($missingFiles) { throw "Publish is missing required files: $($missingFiles -join ', ')" }

Push-Location $codeRoot
try {
    dotnet vpk pack `
        --packId Deckino.Toolbox `
        --packVersion $release.Package `
        --packTitle "Deckino Toolbox" `
        --packAuthors "Deckino" `
        --packDir $publishRoot `
        --mainExe Deckino.Toolbox.exe `
        --icon (Join-Path $projectRoot "app\assets\deckino.ico") `
        --outputDir $releasesRoot `
        --delta $(if ($NoDelta) { "None" } else { "BestSpeed" })
    if ($LASTEXITCODE -ne 0) { throw "vpk pack failed with exit code $LASTEXITCODE." }

    if (-not $SkipUpload) {
        $env:AWS_ACCESS_KEY_ID = $bucket.AccessKeyId
        $env:AWS_SECRET_ACCESS_KEY = $bucket.SecretAccessKey
        try { dotnet vpk upload s3 --outputDir $releasesRoot @bucketArgs --keepMaxReleases 5 }
        finally { Remove-Item Env:AWS_ACCESS_KEY_ID, Env:AWS_SECRET_ACCESS_KEY -ErrorAction SilentlyContinue }
        if ($LASTEXITCODE -ne 0) { throw "vpk upload failed with exit code $LASTEXITCODE." }
    }
}
finally { Pop-Location }

Write-Host ""
Write-Host "Deckino Toolbox $($release.Display) published" -ForegroundColor Green
Write-Host "Release : $releasesRoot"
Write-Host "Setup   : $(Join-Path $releasesRoot 'Deckino.Toolbox-win-Setup.exe')"
if ($SkipUpload) { Write-Host "Not uploaded (-SkipUpload)." -ForegroundColor Yellow }
else { Write-Host "Uploaded to the bucket's toolbox/ prefix; installed copies offer it on their sidebar." }

# Release Deckino to TestFlight / App Store Connect: bump the version, build on EAS and submit.
# The bundled models are git-ignored, so they're refreshed first and uploaded through ../.easignore.
$ErrorActionPreference = 'Stop'

$appRoot = Join-Path (Split-Path -Parent $PSScriptRoot) 'Deckino.App'
$appJsonPath = Join-Path $appRoot 'app.json'

Push-Location $appRoot
try {
    foreach ($script in @('ensure-extraction-mobile.ps1', 'ensure-artwork-mobile.ps1', 'ensure-title-reader.ps1')) {
        & (Join-Path $PSScriptRoot $script)
        if ($LASTEXITCODE -ne 0) {
            throw "$script failed with exit code $LASTEXITCODE."
        }
    }

    # Bump the patch version, Android versionCode, and iOS buildNumber together, e.g. 0.1.4 (5) -> 0.1.5 (6).
    $config = [System.IO.File]::ReadAllText($appJsonPath)
    $versionPattern = [regex]'(?m)^(\s*"version": ")(\d+)\.(\d+)\.(\d+)(")'
    $versionCodePattern = [regex]'(?m)^(\s*"versionCode": )(\d+)'
    $buildNumberPattern = [regex]'(?m)^(\s*"buildNumber": ")(\d+)(")'

    if (
        $versionPattern.Matches($config).Count -ne 1 -or
        $versionCodePattern.Matches($config).Count -ne 1 -or
        $buildNumberPattern.Matches($config).Count -ne 1
    ) {
        throw "Could not find exactly one 'version', 'versionCode', and 'buildNumber' in app.json."
    }

    $versionMatch = $versionPattern.Match($config)
    $newVersion = '{0}.{1}.{2}' -f $versionMatch.Groups[2].Value, $versionMatch.Groups[3].Value, ([int]$versionMatch.Groups[4].Value + 1)
    $newBuildNumber = [int]$versionCodePattern.Match($config).Groups[2].Value + 1

    $config = $versionPattern.Replace($config, "`${1}$newVersion`${5}")
    $config = $versionCodePattern.Replace($config, "`${1}$newBuildNumber")
    $config = $buildNumberPattern.Replace($config, "`${1}$newBuildNumber`${3}")
    [System.IO.File]::WriteAllText($appJsonPath, $config, [System.Text.UTF8Encoding]::new($false))
    Write-Host "Releasing iOS version $newVersion ($newBuildNumber)" -ForegroundColor Cyan

    # Commit only the bump, before uploading, so the EAS build points at a commit with these numbers.
    & git commit --quiet -m "Release iOS $newVersion ($newBuildNumber)" -- app.json
    if ($LASTEXITCODE -ne 0) {
        throw "git commit exited with code $LASTEXITCODE."
    }
    # A failed push shouldn't block the release; push again by hand afterwards.
    & git push --quiet origin main
    if ($LASTEXITCODE -ne 0) {
        Write-Warning "git push failed; run 'git push origin main' manually after the release."
    }

    & npm.cmd run release:ios
    if ($LASTEXITCODE -ne 0) {
        throw "The EAS iOS build and submit exited with code $LASTEXITCODE."
    }
}
finally {
    Pop-Location
    # Keep the window open when started via right-click > Run with PowerShell.
    Read-Host 'Press Enter to close'
}

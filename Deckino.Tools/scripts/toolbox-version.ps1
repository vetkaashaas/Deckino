# Velopack must see a number above the existing 2026.* releases. Reserve the
# 10000 offset for package IDs only. The Windows executable and UI use 1.x.xx.
function Get-NextToolboxVersion {
    param([version]$Previous)
    $minor = 0
    $patch = 1
    if ($Previous -and $Previous.Major -ge 10001) {
        if ($Previous.Major -ne 10001 -or $Previous.Build -lt 0 -or $Previous.Build -gt 99) {
            throw "Unexpected Toolbox package version $Previous."
        }
        $minor = $Previous.Minor
        $patch = $Previous.Build + 1
        if ($patch -eq 100) {
            $minor++
            $patch = 0
        }
    }
    [pscustomobject]@{
        Display = "1.{0}.{1:00}" -f $minor, $patch
        Package = "10001.$minor.$patch"
    }
}

function Get-NewestToolboxPackage {
    param([string]$Folder)
    Get-ChildItem -LiteralPath $Folder -Filter 'Deckino.Toolbox-*-full.nupkg' -File -ErrorAction SilentlyContinue |
        ForEach-Object { [version]($_.Name -replace '^Deckino\.Toolbox-(.+)-full\.nupkg$', '$1') } |
        Sort-Object | Select-Object -Last 1
}

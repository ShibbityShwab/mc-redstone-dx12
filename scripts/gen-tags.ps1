# Regenerate the ctags index used for semantic navigation (jump to definition,
# references) across the native and Java trees.
#
# The resulting `tags` file is local (gitignored) and regenerable in ~2 s.
# Query it with readtags, e.g.:
#   & '...\readtags.exe' -t tags -n -e dx12RtDispatchRadiance
# or open it from any editor that understands ctags.
param(
    [string] $Ctags = 'C:\Users\ShibbityShwab\AppData\Local\Microsoft\WinGet\Packages\UniversalCtags.Ctags_Microsoft.Winget.Source_8wekyb3d8bbwe\ctags.exe'
)
$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
if (-not (Test-Path -LiteralPath $Ctags)) {
    throw "ctags.exe not found at $Ctags (winget install UniversalCtags.Ctags)"
}
Push-Location $repo
try {
    & $Ctags -R -f tags --extras=+q --languages=C++,Java `
        --exclude='build-native' --exclude='third_party' --exclude='.gradle' `
        --exclude='build' native\src java-mod\src
    if ($LASTEXITCODE -ne 0) { throw "ctags failed ($LASTEXITCODE)" }
    $n = (Get-Content tags | Measure-Object -Line).Lines
    Write-Host "tags: $n entries at $repo\tags"
} finally {
    Pop-Location
}

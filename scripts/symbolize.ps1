# Resolve dx12_mc.dll module-relative offsets to function + source line.
#
# hs_err / dump frames report module offsets like `dx12_mc.dll+0x9b096`. This
# script feeds them to llvm-symbolizer with the PDB the native build now emits
# (scripts/build-native-26.4.ps1 -Configure sets /Zi + /DEBUG).
#
# Usage:
#   .\scripts\symbolize.ps1 0x9b096 0xEA020
#   .\scripts\symbolize.ps1 -Dll <path-to-dx12_mc.dll> 0x9b096
param(
    [Parameter(Mandatory = $true, Position = 0, ValueFromRemainingArguments = $true)]
    [string[]] $Offsets,
    [string] $Dll = (Join-Path $PSScriptRoot '..\native\build-native\bin\dx12_mc.dll'),
    [string] $Symbolizer = 'C:\Program Files\LLVM\bin\llvm-symbolizer.exe'
)

$ErrorActionPreference = 'Stop'
$dllPath = (Resolve-Path -LiteralPath $Dll).Path
if (-not (Test-Path -LiteralPath $Symbolizer)) {
    throw "llvm-symbolizer not found at $Symbolizer (winget install LLVM.LLVM)"
}
$pdbPath = [IO.Path]::ChangeExtension($dllPath, '.pdb')
if (-not (Test-Path -LiteralPath $pdbPath)) {
    Write-Warning "no PDB beside $dllPath; rebuild with scripts/build-native-26.4.ps1"
}

foreach ($raw in $Offsets) {
    $hex = $raw -replace '^0x', '' -replace '^dx12_mc\.dll\+', '' -replace '^\+', ''
    Write-Host ("== dx12_mc.dll+0x{0} ==" -f $hex.ToUpperInvariant())
    & $Symbolizer "--obj=$dllPath" --relative-address "0x$hex"
}

# Fast javac iteration for the DirectXmod 26.3 port.
# Usage: .\check.ps1            -> full error listing
#        .\check.ps1 summary   -> message counts only
param([string]$mode = "full", [string]$filter = "")

$ws = "C:\Users\ShibbityShwab\Documents\deepseek-harness\default-workspace"
$port = "$ws\dx12port-loom"
$jdk = "$ws\remixfeas\jdk\jdk-25.0.5.1+2"
$out = "$port\build\javac-out"
New-Item -ItemType Directory -Force -Path $out | Out-Null

if (-not (Test-Path "$port\build\sources.txt")) {
    Get-ChildItem "$port\src\main\java" -Recurse -Filter *.java | ForEach-Object { $_.FullName -replace '\\','/' } |
        Set-Content "$port\build\sources.txt" -Encoding ascii
}
$cp = (Get-Content "$port\build\compile-cp.txt" -Raw) -replace '\\','/'
& "$jdk\bin\javac.exe" -d $out -cp $cp -Xmaxerrs 5000 -encoding UTF-8 "@$port\build\sources.txt" 2>&1 |
    Out-File "$port\build\javac-latest.log" -Encoding utf8

$log = Get-Content "$port\build\javac-latest.log"
$errs = $log | Where-Object { $_ -match '\.java:\d+: error:' }
Write-Output "ERRORS: $($errs.Count)"
if ($mode -eq "summary") {
    $log | Select-String -Pattern 'error: (.*)$' | ForEach-Object { $_.Matches[0].Groups[1].Value } |
        Group-Object | Sort-Object Count -Descending | Select-Object Count, Name | Format-Table -AutoSize
} else {
    $show = $log
    if ($filter -ne "") { $show = $log | Select-String -Pattern $filter -Context 0,4 | ForEach-Object { $_.ToString() } }
    $show
}

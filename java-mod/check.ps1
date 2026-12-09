# Fast javac diagnostics for the Java mod, without a full Gradle build.
# Usage: .\check.ps1            -> full error listing
#        .\check.ps1 summary   -> message counts only
#        .\check.ps1 -filter Dx12RenderPassBackend
#
# Paths are repo-relative. On first use it runs the `writeCompileClasspath`
# Gradle task so javac gets the real classpath (needs JAVA_HOME / DX12_JDK_HOME
# and GRADLE_USER_HOME, or the same auto-detection as scripts\common.ps1).
param(
    [string]$mode = "full",
    [string]$filter = "",
    [string]$RepoRoot = '',
    [string]$JdkHome = ''
)
$ErrorActionPreference = 'Stop'
$proj = if ($RepoRoot) { Join-Path (Resolve-Path $RepoRoot).Path 'java-mod' } else { (Resolve-Path (Join-Path $PSScriptRoot '..')).Path }
$repo = Split-Path -Parent $proj
. (Join-Path $repo 'scripts\common.ps1')
$jdk = Resolve-Dx12Jdk $JdkHome $repo

$build = Join-Path $proj 'build'
$out = Join-Path $build 'javac-out'
New-Item -ItemType Directory -Force -Path $out | Out-Null
$sources = Join-Path $build 'sources.txt'
$cpFile = Join-Path $build 'compile-cp.txt'

if (-not (Test-Path $cpFile)) {
    $gradleHome = if ($env:GRADLE_USER_HOME) { $env:GRADLE_USER_HOME } else { Join-Path $repo '.gradle' }
    $env:JAVA_HOME = $jdk
    $env:GRADLE_USER_HOME = $gradleHome
    Push-Location -LiteralPath $proj
    try { & (Join-Path $proj 'gradlew.bat') writeCompileClasspath --no-daemon --console=plain } finally { Pop-Location }
    if (-not (Test-Path $cpFile)) { throw "gradlew writeCompileClasspath produced no $cpFile" }
}

Get-ChildItem (Join-Path $proj 'src\main\java') -Recurse -Filter *.java |
    ForEach-Object { $_.FullName -replace '\\','/' } | Set-Content $sources -Encoding ascii
$cp = (Get-Content $cpFile -Raw) -replace '\\','/'
& (Join-Path $jdk 'bin\javac.exe') -d $out -cp $cp -Xmaxerrs 5000 -encoding UTF-8 "@$sources" 2>&1 |
    Out-File (Join-Path $build 'javac-latest.log') -Encoding utf8

$log = Get-Content (Join-Path $build 'javac-latest.log')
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

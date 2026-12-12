# offline-launch.ps1 - detached javaw starter for the offline lane.
#
# Runs as a short-lived helper whose own stdout/stderr are redirected to files by
# factory-client.ps1. It writes the template's stdin parameters to a file and
# starts javaw with all stdio redirected, then exits; because the helper's stdio
# is file-backed, javaw cannot keep the deploy/bench capture pipes open (that made
# the launch callers wait for the whole game session).
param(
    [Parameter(Mandatory = $true)][string]$TemplatePath,
    [Parameter(Mandatory = $true)][string]$RepoRoot
)

$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path -LiteralPath $RepoRoot).Path
if (-not (Test-Path -LiteralPath $TemplatePath)) {
    Write-Error ("offline template missing: {0}" -f $TemplatePath)
    exit 2
}
$tpl = Get-Content -Raw -LiteralPath $TemplatePath | ConvertFrom-Json
$javaExe = [string]$tpl.javaExe
$workDir = [string]$tpl.workingDir
$argList = @($tpl.args | ForEach-Object { [string]$_ })
$stdinLines = @($tpl.stdin | ForEach-Object { [string]$_ })
if (-not $javaExe -or -not $workDir -or $argList.Count -eq 0 -or $stdinLines.Count -eq 0) {
    Write-Error 'offline template is incomplete (javaExe/workingDir/args/stdin)'
    exit 2
}
if ($stdinLines -notcontains 'launch') {
    Write-Error 'offline template stdin has no launch line'
    exit 2
}

$tmp = Join-Path $repo 'factory\tmp'
New-Item -ItemType Directory -Force -Path $tmp | Out-Null
$stdinPath = Join-Path $tmp 'offline-stdin.txt'
$stdoutPath = Join-Path $tmp 'offline-client.stdout.log'
$stderrPath = Join-Path $tmp 'offline-client.stderr.log'
$pidPath = Join-Path $tmp 'offline-game.pid'
[IO.File]::WriteAllLines($stdinPath, $stdinLines, (New-Object System.Text.UTF8Encoding($false)))
if (Test-Path -LiteralPath $pidPath) { Remove-Item -LiteralPath $pidPath -Force -ErrorAction SilentlyContinue }
$quoted = @($argList | ForEach-Object {
        if ($_ -match '[\s"]') { '"' + ($_ -replace '"', '\"') + '"' } else { $_ }
    })
$game = Start-Process -FilePath $javaExe -ArgumentList ($quoted -join ' ') `
    -WorkingDirectory $workDir -RedirectStandardInput $stdinPath `
    -RedirectStandardOutput $stdoutPath -RedirectStandardError $stderrPath -PassThru
[IO.File]::WriteAllText($pidPath, [string]$game.Id, (New-Object System.Text.UTF8Encoding($false)))
exit 0

# Builds and runs the offline JNI marshalling microbenchmark.
#
#   powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\run.ps1
#   powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\run.ps1 -JdkHome <jdk-25> -VcVars <vcvars64.bat>
#
# No D3D12 device, no Minecraft client, no GPU lease: the DLL only touches Java arrays and a
# direct ByteBuffer, so the numbers are CPU/JNI only. Results are a machine-specific snapshot;
# record them in renderer/docs/JNI-BRIDGE.md (or a dated doc) with the JDK and commit hash.
param(
    [string]$JdkHome = $env:DX12_JDK_HOME,
    [string]$VcVars = $env:DX12_VCVARS
)
$ErrorActionPreference = 'Stop'
$here = $PSScriptRoot
$repo = (Resolve-Path (Join-Path $here '..\..\..')).Path
. (Join-Path $repo 'scripts\common.ps1')

if (-not $JdkHome) {
    throw "Pass -JdkHome <jdk-25> or set DX12_JDK_HOME (the host value lives in factory\env.local.json)."
}
$javac = Join-Path $JdkHome 'bin\javac.exe'
$java = Join-Path $JdkHome 'bin\java.exe'
if (-not (Test-Path $javac)) {
    throw "javac not found under -JdkHome '$JdkHome' (pass -JdkHome or set DX12_JDK_HOME)"
}

$vcvars = Resolve-Dx12VcVars $VcVars
$cargo = (Get-Command cargo.exe -ErrorAction Stop).Source
$manifest = Join-Path $here 'Cargo.toml'
$classes = Join-Path $here 'target\classes'
New-Item -ItemType Directory -Force -Path $classes | Out-Null

$cmdLine = 'call "' + $vcvars + '" >nul 2>&1 && cd /d "' + $here + '" && "' + $cargo +
    '" build --release --manifest-path "' + $manifest + '"'
& cmd.exe /d /c $cmdLine
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

$dll = Join-Path $here 'target\release\jni_bench.dll'
if (-not (Test-Path $dll)) { throw "cargo produced no jni_bench.dll at $dll" }

& $javac -d $classes (Join-Path $here 'java\jnibench\JniBench.java')
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

& $java -cp $classes jnibench.JniBench $dll
exit $LASTEXITCODE

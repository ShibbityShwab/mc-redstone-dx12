#requires -Version 5.1
<#
.SYNOPSIS
    Bytecode-verify the Minecraft 26.4 GpuSurface/DXGI contract this adapter maps.

.DESCRIPTION
    Pins the facts the Java adapter cannot express in a unit test without the client jar:

      * GpuDevice/GpuDeviceBackend createSurface(long, BooleanSupplier, boolean)
      * GpuSurface/GpuSurfaceBackend isDXGI()
      * DeviceFeatures.dxgiSurface() and the 9-boolean constructor
      * Minecraft passes `preferDXGIPresent && features().dxgiSurface()` (not enableVsync) to
        createSurface, and branches on isDXGI() for borderless-fullscreen padding
      * GpuSurface.PresentMode ordinal order
      * Mojang's D3D12GpuSurface present table and advertised modes (our behavioural oracle):
        IMMEDIATE -> Present(0, ALLOW_TEARING), MAILBOX -> Present(1, DO_NOT_WAIT),
        FIFO -> Present(1, 0), FIFO_RELAXED -> throw; advertise IMMEDIATE only with tearing
      * no-op acquireNextTexture, isDXGI() == true

    It also checks the compiled adapter when java-mod/build/classes/java/main exists.

.EXAMPLE
    powershell -NoProfile -ExecutionPolicy Bypass -File scripts\verify-surface-26.4.ps1
#>
[CmdletBinding()]
param(
    # Minecraft 26.4 client jar. Defaults to $env:DX12_MC_JAR, then the Loom cache.
    [string]$Jar = $env:DX12_MC_JAR,
    # javap executable. Defaults to $env:JAVAP_EXE, $JAVA_HOME\bin\javap.exe, then PATH.
    [string]$Javap = $env:JAVAP_EXE,
    # Compiled adapter classes; optional.
    [string]$JavaClasses = ''
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$script:passed = 0
$script:failed = 0

function Write-Pass([string]$message) {
    Write-Host ("PASS  " + $message) -ForegroundColor Green
    $script:passed++
}

function Write-Fail([string]$message) {
    Write-Host ("FAIL  " + $message) -ForegroundColor Red
    $script:failed++
}

function Assert-Contains([string]$text, [string]$needle, [string]$label) {
    if ($text.Contains($needle)) {
        Write-Pass $label
    } else {
        Write-Fail ($label + " (missing: " + $needle + ")")
    }
}

function Assert-NotContains([string]$text, [string]$needle, [string]$label) {
    if (-not $text.Contains($needle)) {
        Write-Pass $label
    } else {
        Write-Fail ($label + " (unexpected: " + $needle + ")")
    }
}

function Assert-InOrder([string]$text, [string[]]$needles, [string]$label) {
    $last = -1
    foreach ($needle in $needles) {
        $index = $text.IndexOf($needle, [Math]::Max(0, $last + 1))
        if ($index -lt 0) {
            Write-Fail ($label + " (missing or out of order: " + $needle + ")")
            return
        }
        $last = $index
    }
    Write-Pass $label
}

function Get-MethodBody([string]$text, [string]$signature, [string]$nextSignature) {
    $start = $text.IndexOf($signature)
    if ($start -lt 0) {
        return ''
    }
    $end = $text.Length
    if ($nextSignature) {
        $candidate = $text.IndexOf($nextSignature, $start + $signature.Length)
        if ($candidate -ge 0) {
            $end = $candidate
        }
    }
    return $text.Substring($start, $end - $start)
}

if (-not $Jar) {
    $candidate = Join-Path $env:USERPROFILE '.gradle\caches\fabric-loom\26.4\minecraft-CLIENT-only.jar'
    if (Test-Path -LiteralPath $candidate) {
        $Jar = $candidate
    }
}
if (-not $Jar -or -not (Test-Path -LiteralPath $Jar)) {
    throw ("Minecraft 26.4 client jar not found. Pass -Jar or set DX12_MC_JAR. Tried: " + $Jar)
}

if (-not $Javap) {
    $candidates = @()
    if ($env:JAVA_HOME) {
        $candidates += (Join-Path $env:JAVA_HOME 'bin\javap.exe')
    }
    $command = Get-Command javap -ErrorAction SilentlyContinue
    if ($command) {
        $candidates += $command.Source
    }
    foreach ($candidate in $candidates) {
        if (Test-Path -LiteralPath $candidate) {
            $Javap = $candidate
            break
        }
    }
}
if (-not $Javap -or -not (Test-Path -LiteralPath $Javap)) {
    throw "javap.exe not found. Pass -Javap, set JAVAP_EXE, or set JAVA_HOME to a JDK."
}

Write-Host ("jar   : " + $Jar)
Write-Host ("javap : " + $Javap)
Write-Host ''

function Get-Javap([string]$className) {
    $output = & $Javap -p -c -cp $Jar $className 2>&1 | Out-String
    if ($LASTEXITCODE -ne 0) {
        Write-Fail ("javap " + $className + " exited " + $LASTEXITCODE)
    }
    return $output
}

# ---------------------------------------------------------------------------
# 1. API shape
# ---------------------------------------------------------------------------
$gpuDevice = Get-Javap 'com.mojang.renderpearl.api.device.GpuDevice'
Assert-Contains $gpuDevice 'createSurface(long, java.util.function.BooleanSupplier, boolean)' `
    'GpuDevice.createSurface(long, BooleanSupplier, boolean) exists'
Assert-Contains $gpuDevice 'com.mojang.renderpearl.api.device.GpuSurface createSurface(long, java.util.function.BooleanSupplier, boolean);' `
    'GpuDevice.createSurface returns GpuSurface'

$gpuDeviceBackend = Get-Javap 'com.mojang.renderpearl.backend.api.GpuDeviceBackend'
Assert-Contains $gpuDeviceBackend 'createSurface(long, java.util.function.BooleanSupplier, boolean)' `
    'GpuDeviceBackend.createSurface(long, BooleanSupplier, boolean) exists'

$gpuSurface = Get-Javap 'com.mojang.renderpearl.api.device.GpuSurface'
Assert-Contains $gpuSurface 'public abstract boolean isDXGI();' 'GpuSurface.isDXGI() exists'
Assert-Contains $gpuSurface 'public abstract void acquireNextTexture()' 'GpuSurface.acquireNextTexture() exists'
Assert-Contains $gpuSurface 'public abstract void present();' 'GpuSurface.present() exists'

$gpuSurfaceBackend = Get-Javap 'com.mojang.renderpearl.backend.api.GpuSurfaceBackend'
Assert-Contains $gpuSurfaceBackend 'public abstract boolean isDXGI();' 'GpuSurfaceBackend.isDXGI() exists'

$features = Get-Javap 'com.mojang.renderpearl.api.device.DeviceFeatures'
Assert-Contains $features 'private final boolean dxgiSurface;' 'DeviceFeatures.dxgiSurface field is leading'
Assert-Contains $features 'public boolean dxgiSurface();' 'DeviceFeatures.dxgiSurface() accessor exists'
Assert-Contains $features 'DeviceFeatures(boolean, boolean, boolean, boolean, boolean, boolean, boolean, boolean, boolean);' `
    'DeviceFeatures is a 9-boolean record'

$configuration = Get-Javap 'com.mojang.renderpearl.api.device.GpuSurface$Configuration'
Assert-Contains $configuration 'private final int width;' 'Configuration.width is first'
Assert-Contains $configuration 'private final int height;' 'Configuration.height is second'
Assert-Contains $configuration 'private final com.mojang.renderpearl.api.device.GpuSurface$PresentMode presentMode;' `
    'Configuration.presentMode is third'

# ---------------------------------------------------------------------------
# 2. PresentMode ordinal order
# ---------------------------------------------------------------------------
$presentMode = Get-Javap 'com.mojang.renderpearl.api.device.GpuSurface$PresentMode'
$ordinalNames = @('IMMEDIATE', 'MAILBOX', 'FIFO', 'FIFO_RELAXED')
$ordinalIndexes = @()
foreach ($name in $ordinalNames) {
    $needle = 'public static final com.mojang.renderpearl.api.device.GpuSurface$PresentMode ' + $name + ';'
    $ordinalIndexes += $presentMode.IndexOf($needle)
}
$ordered = $true
for ($i = 0; $i -lt $ordinalIndexes.Count; $i++) {
    if ($ordinalIndexes[$i] -lt 0) { $ordered = $false }
    if ($i -gt 0 -and $ordinalIndexes[$i] -le $ordinalIndexes[$i - 1]) { $ordered = $false }
}
if ($ordered) {
    Write-Pass 'PresentMode ordinal order is IMMEDIATE=0, MAILBOX=1, FIFO=2, FIFO_RELAXED=3'
} else {
    Write-Fail 'PresentMode ordinal order changed'
}

# ---------------------------------------------------------------------------
# 3. Minecraft: preferDXGI is not vsync, and isDXGI drives padding
# ---------------------------------------------------------------------------
$minecraft = Get-Javap 'net.minecraft.client.Minecraft'
$ctorSignature = 'public net.minecraft.client.Minecraft(net.minecraft.client.main.GameConfig);'
$ctor = Get-MethodBody $minecraft $ctorSignature '  public '
if ($ctor.Length -eq 0) {
    Write-Fail 'Minecraft(GameConfig) constructor bytecode not found'
} else {
    Assert-Contains $ctor 'Options.preferDXGIPresent' `
        'Minecraft.createSurface source is Options.preferDXGIPresent()'
    Assert-Contains $ctor 'DeviceFeatures.dxgiSurface:()Z' `
        'Minecraft.createSurface gate includes DeviceFeatures.dxgiSurface()'
    Assert-Contains $ctor 'GpuDevice.createSurface:(JLjava/util/function/BooleanSupplier;Z)' `
        'Minecraft calls GpuDevice.createSurface(hwnd, supplier, boolean)'
    Assert-Contains $ctor 'Window.setNeedsBorderlessFullscreenPadding:(Z)V' `
        'Minecraft calls setNeedsBorderlessFullscreenPadding(boolean)'
    Assert-Contains $ctor 'GpuSurface.isDXGI:()Z' `
        'Minecraft reads GpuSurface.isDXGI() after creating the surface'
    Assert-InOrder $ctor @(
        'Options.preferDXGIPresent',
        'DeviceFeatures.dxgiSurface:()Z',
        'GpuDevice.createSurface:(JLjava/util/function/BooleanSupplier;Z)',
        'GpuSurface.isDXGI:()Z',
        'Window.setNeedsBorderlessFullscreenPadding:(Z)V'
    ) 'Minecraft order is preferDXGI && dxgiSurface -> createSurface -> isDXGI -> padding'
    Assert-NotContains $ctor 'Options.enableVsync' `
        'Minecraft.createSurface does not read enableVsync'
}

# ---------------------------------------------------------------------------
# 4. Mojang's D3D12GpuSurface (behavioural oracle, not code to copy)
# ---------------------------------------------------------------------------
$mojang = Get-Javap 'com.mojang.renderpearl.backend.vulkan.D3D12GpuSurface'
Assert-Contains $mojang 'public boolean isDXGI();' 'Mojang DXGI surface implements isDXGI()'

$isDxgi = Get-MethodBody $mojang 'public boolean isDXGI();' '  public void configure('
if ($isDxgi -match '(?s)iconst_1\s*\r?\n\s*\d+:\s+ireturn') {
    Write-Pass 'Mojang DXGI surface returns true from isDXGI()'
} else {
    Write-Fail 'Mojang DXGI surface isDXGI body changed'
}

$acquire = Get-MethodBody $mojang 'public void acquireNextTexture()' '  public void blitFromTexture('
if ($acquire -match '(?s)Code:\s*0: return') {
    Write-Pass 'Mojang DXGI surface acquireNextTexture() is a no-op (implicit DXGI acquire)'
} else {
    Write-Fail 'Mojang DXGI surface acquireNextTexture changed'
}

$present = Get-MethodBody $mojang 'public void present();' '  public java.util.Collection<'
if ($present -match '(?s)iconst_0\s*\r?\n\s*\d+:\s+sipush\s+512\s*\r?\n\s*\d+:\s+invokevirtual.*DXGISwapchain3\.present') {
    Write-Pass 'IMMEDIATE -> Present(0, 512 = ALLOW_TEARING)'
} else {
    Write-Fail 'IMMEDIATE Present mapping changed'
}
if ($present -match '(?s)iconst_1\s*\r?\n\s*\d+:\s+iconst_4\s*\r?\n\s*\d+:\s+invokevirtual.*DXGISwapchain3\.present') {
    Write-Pass 'MAILBOX -> Present(1, 4 = DO_NOT_WAIT)'
} else {
    Write-Fail 'MAILBOX Present mapping changed'
}
if ($present -match '(?s)iconst_1\s*\r?\n\s*\d+:\s+iconst_0\s*\r?\n\s*\d+:\s+invokevirtual.*DXGISwapchain3\.present') {
    Write-Pass 'FIFO -> Present(1, 0)'
} else {
    Write-Fail 'FIFO Present mapping changed'
}
Assert-Contains $present 'tableswitch' 'present() switches on the present mode'
Assert-Contains $present 'java/lang/IllegalStateException' `
    'FIFO_RELAXED is rejected (IllegalStateException), not silently presented as FIFO'

$supported = Get-MethodBody $mojang 'public java.util.Collection<com.mojang.renderpearl.api.device.GpuSurface$PresentMode> supportedPresentModes();' ''
Assert-InOrder $supported @(
    'GpuSurface$PresentMode.IMMEDIATE',
    'GpuSurface$PresentMode.MAILBOX',
    'GpuSurface$PresentMode.FIFO'
) 'Mojang DXGI surface advertises IMMEDIATE, MAILBOX, FIFO when tearing is allowed'
Assert-Contains $supported 'allowTearing' 'supportedPresentModes is gated on tearing support'
Assert-Contains $supported 'getfield' 'supportedPresentModes reads the tearing field'

# ---------------------------------------------------------------------------
# 5. Compiled adapter (optional)
# ---------------------------------------------------------------------------
if (-not $JavaClasses) {
    $candidate = Join-Path $repo 'java-mod\build\classes\java\main'
    if (Test-Path -LiteralPath $candidate) {
        $JavaClasses = $candidate
    }
}
if ($JavaClasses -and (Test-Path -LiteralPath $JavaClasses)) {
    $adapterOutput = & $Javap -p -cp $JavaClasses 'com.xgdt.dx12.dx12.Dx12GpuSurface' 2>&1 | Out-String
    if ($LASTEXITCODE -ne 0) {
        Write-Fail 'compiled Dx12GpuSurface not readable'
    } else {
        Assert-Contains $adapterOutput 'public boolean isDXGI();' 'adapter Dx12GpuSurface implements isDXGI()'
        Assert-Contains $adapterOutput 'public com.xgdt.dx12.dx12.Dx12GpuSurface(long, boolean);' `
            'adapter surface constructor takes (hwnd, preferDXGI)'
        Assert-NotContains $adapterOutput 'clearToRed' 'adapter no longer claims a red clear'
    }
    $deviceOutput = & $Javap -p -cp $JavaClasses 'com.xgdt.dx12.dx12.Dx12Device' 2>&1 | Out-String
    if ($LASTEXITCODE -ne 0) {
        Write-Fail 'compiled Dx12Device not readable'
    } else {
        Assert-Contains $deviceOutput 'createSurface(long, java.util.function.BooleanSupplier, boolean)' `
            'adapter Dx12Device.createSurface keeps the 26.4 arity'
    }
} else {
    Write-Host 'SKIP  compiled adapter checks (build java-mod first for those)' -ForegroundColor Yellow
}

Write-Host ''
Write-Host ("checks: " + ($script:passed + $script:failed) + " passed: " + $script:passed + " failed: " + $script:failed)
if ($script:failed -gt 0) {
    exit 1
}
exit 0

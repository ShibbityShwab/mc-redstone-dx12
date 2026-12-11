# Embeds authored ray-generation/lighting HLSL into C++ string constants so the
# shipped DLL never depends on a file on disk, while the HLSL itself stays a
# real .hlsl file that dxc.exe can compile and diff.
#
#   powershell -ExecutionPolicy Bypass -File .\native\shaders\embed-hlsl.ps1
#
# Each generated header records the SHA-256 of the exact source text; the RT
# pipeline logs that hash into dll-diag.log so a build can be proven to run the
# HLSL revision it claims (see dx12_rt_scene.cpp).
$ErrorActionPreference = 'Stop'
$here = Split-Path -Parent $MyInvocation.MyCommand.Path

function Embed-Hlsl([string]$inputName, [string]$outputName, [string]$symbol,
    [string]$shaSymbol, [string]$delimiter) {
    $in  = Join-Path $here $inputName
    $out = Join-Path (Join-Path $here '..\src') $outputName

    $text = [System.IO.File]::ReadAllText($in, (New-Object System.Text.UTF8Encoding($false)))
    $text = $text.Replace("`r`n", "`n")
    if ($text.Contains(')' + $delimiter + '"')) {
        throw ("$inputName contains the raw-string terminator " + $delimiter)
    }

    $sha = [System.Security.Cryptography.SHA256]::Create().ComputeHash(
        [System.Text.Encoding]::UTF8.GetBytes($text))
    $hash = -join ($sha | ForEach-Object { $_.ToString('x2') })

    $sb = New-Object System.Text.StringBuilder
    [void]$sb.AppendLine('// GENERATED FILE - do not edit.')
    [void]$sb.AppendLine("// Source: native/shaders/$inputName")
    [void]$sb.AppendLine('// Regenerate: powershell -ExecutionPolicy Bypass -File .\native\shaders\embed-hlsl.ps1')
    [void]$sb.AppendLine('//')
    [void]$sb.AppendLine("// source sha256 = $hash")
    [void]$sb.AppendLine('')
    [void]$sb.AppendLine('#pragma once')
    [void]$sb.AppendLine('')
    [void]$sb.AppendLine('// SHA-256 of the HLSL source text below (logged by the RT pipeline).')
    [void]$sb.AppendLine("constexpr const char* $shaSymbol = `"$hash`";")
    [void]$sb.AppendLine('')
    [void]$sb.AppendLine('// Compiled at runtime by DXC into a lib_6_3 DXIL library.')
    [void]$sb.AppendLine("static const char $symbol[] = R`"$delimiter(" + "`n" + $text + ')' + $delimiter + '";')
    [void]$sb.AppendLine('')

    [System.IO.File]::WriteAllText($out, $sb.ToString(), (New-Object System.Text.UTF8Encoding($false)))
    Write-Output ("embedded {0} bytes of HLSL -> {1} (sha256 {2})" -f $text.Length, $out, $hash)
}

Embed-Hlsl 'rt_sun_cone_shadow.hlsl' 'rt_sun_cone_hlsl.h' 'kRtSunConeHlsl' 'kRtSunConeHlslSha256' 'RTSC'
Embed-Hlsl 'rt_lighting.hlsl' 'rt_lighting_hlsl.h' 'kRtLightingHlsl' 'kRtLightingHlslSha256' 'RTLC'
Embed-Hlsl 'rt_reflections.hlsl' 'rt_reflections_hlsl.h' 'kRtReflectionsHlsl' 'kRtReflectionsHlslSha256' 'RTRF'

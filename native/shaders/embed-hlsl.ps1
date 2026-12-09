# Embeds the authored ray-generation HLSL into a C++ string constant so the
# shipped DLL never depends on a file on disk, while the HLSL itself stays a
# real .hlsl file that dxc.exe can compile and diff.
#
#   powershell -ExecutionPolicy Bypass -File dx12native\native\shaders\embed-hlsl.ps1
#
# The generated header records the SHA-256 of the exact source text; the RT
# pipeline logs that hash into dll-diag.log so a build can be proven to run the
# HLSL revision it claims (see dx12_rt_scene.cpp).
$ErrorActionPreference = 'Stop'
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$in   = Join-Path $here 'rt_sun_cone_shadow.hlsl'
$out  = Join-Path $here '..\src\rt_sun_cone_hlsl.h'

$text = [System.IO.File]::ReadAllText($in, (New-Object System.Text.UTF8Encoding($false)))
$text = $text.Replace("`r`n", "`n")
if ($text.Contains(')RTSC"')) { throw 'HLSL contains the raw-string terminator' }

$sha = [System.Security.Cryptography.SHA256]::Create().ComputeHash(
    [System.Text.Encoding]::UTF8.GetBytes($text))
$hash = -join ($sha | ForEach-Object { $_.ToString('x2') })

$sb = New-Object System.Text.StringBuilder
[void]$sb.AppendLine('// GENERATED FILE - do not edit.')
[void]$sb.AppendLine('// Source: dx12native/native/shaders/rt_sun_cone_shadow.hlsl')
[void]$sb.AppendLine('// Regenerate: powershell -ExecutionPolicy Bypass -File dx12native\native\shaders\embed-hlsl.ps1')
[void]$sb.AppendLine('//')
[void]$sb.AppendLine("// source sha256 = $hash")
[void]$sb.AppendLine('')
[void]$sb.AppendLine('#pragma once')
[void]$sb.AppendLine('')
[void]$sb.AppendLine("// SHA-256 of the HLSL source text below (logged by the RT pipeline).")
[void]$sb.AppendLine("constexpr const char* kRtSunConeHlslSha256 = `"$hash`";")
[void]$sb.AppendLine('')
[void]$sb.AppendLine('// Compiled at runtime by DXC into a lib_6_3 DXIL library.')
[void]$sb.AppendLine('static const char kRtSunConeHlsl[] = R"RTSC(' + "`n" + $text + ')RTSC";')
[void]$sb.AppendLine('')

[System.IO.File]::WriteAllText($out, $sb.ToString(), (New-Object System.Text.UTF8Encoding($false)))
Write-Output ("embedded {0} bytes of HLSL -> {1} (sha256 {2})" -f $text.Length, $out, $hash)

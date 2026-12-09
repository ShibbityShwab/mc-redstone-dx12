# Embeds the NRC GI sampling-loop HLSL into a C++ string constant so the shipped
# DLL never depends on a file on disk, while the HLSL itself stays a real .hlsl
# file that dxc.exe can compile and diff.
#
#   powershell -ExecutionPolicy Bypass -File dx12native\native\shaders\embed-nrc.ps1
#
# The generated header records the SHA-256 of the exact source text; nrc_gi.cpp
# logs that hash into dll-diag.log so a build can be proven to run the HLSL
# revision it claims (same discipline as rt_sun_cone_hlsl.h).
$ErrorActionPreference = 'Stop'
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$in   = Join-Path $here 'nrc_gi.hlsl'
$out  = Join-Path $here '..\src\nrc_gi_hlsl.h'

$text = [System.IO.File]::ReadAllText($in, (New-Object System.Text.UTF8Encoding($false)))
$text = $text.Replace("`r`n", "`n")
if ($text.Contains(')NRCG"')) { throw 'HLSL contains the raw-string terminator' }

$sha = [System.Security.Cryptography.SHA256]::Create().ComputeHash(
    [System.Text.Encoding]::UTF8.GetBytes($text))
$hash = -join ($sha | ForEach-Object { $_.ToString('x2') })

$sb = New-Object System.Text.StringBuilder
[void]$sb.AppendLine('// GENERATED FILE - do not edit.')
[void]$sb.AppendLine('// Source: dx12native/native/shaders/nrc_gi.hlsl')
[void]$sb.AppendLine('// Regenerate: powershell -ExecutionPolicy Bypass -File dx12native\native\shaders\embed-nrc.ps1')
[void]$sb.AppendLine('//')
[void]$sb.AppendLine("// source sha256 = $hash")
[void]$sb.AppendLine('')
[void]$sb.AppendLine('#pragma once')
[void]$sb.AppendLine('')
[void]$sb.AppendLine('// SHA-256 of the HLSL source text below (logged by the NRC GI stage).')
[void]$sb.AppendLine("constexpr const char* kNrcGiHlslSha256 = `"$hash`";")
[void]$sb.AppendLine('')
[void]$sb.AppendLine('// Compiled at runtime by DXC, one compute entry point per dispatch.')
[void]$sb.AppendLine('// Chunked into adjacent literals: MSVC rejects a single string literal')
[void]$sb.AppendLine('// above ~16 KB (C2026), and this source is bigger than that.')
[void]$sb.AppendLine('static const char kNrcGiHlsl[] =')
$lines = $text -split "`n"
$chunk = 60
for ($i = 0; $i -lt $lines.Count; $i += $chunk) {
    $end = [Math]::Min($i + $chunk - 1, $lines.Count - 1)
    $piece = ($lines[$i..$end] -join "`n")
    if ($i + $chunk -lt $lines.Count) { $piece += "`n" }
    [void]$sb.AppendLine('R"NzRcGi(' + $piece + ')NzRcGi"')
}
$sb.AppendLine(';') | Out-Null
[void]$sb.AppendLine('')

[System.IO.File]::WriteAllText($out, $sb.ToString(), (New-Object System.Text.UTF8Encoding($false)))
Write-Output ("embedded {0} bytes of HLSL -> {1} (sha256 {2})" -f $text.Length, $out, $hash)

# offline-launch.ps1 - detached javaw starter for the offline lane.
#
# The factory capture chain (deploy/bench/check) reads child output through pipes.
# A normal Start-Process javaw inherits those pipe handles and keeps the capture
# caller waiting until the game exits. This helper creates javaw with
# PROC_THREAD_ATTRIBUTE_HANDLE_LIST so ONLY the three redirected stdio file
# handles are inherited; every other inheritable (pipe) handle is excluded.
#
# It reads the template (JVM args + EntryPoint stdin parameters with dummy
# credentials), writes the stdin file, starts javaw, records its pid and exits.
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
$argLine = ($quoted -join ' ')

Add-Type @"
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Text;

public static class OfflineProcess
{
    const uint GENERIC_READ = 0x80000000;
    const uint GENERIC_WRITE = 0x40000000;
    const uint FILE_SHARE_READ = 0x00000001;
    const uint FILE_SHARE_WRITE = 0x00000002;
    const uint CREATE_ALWAYS = 2;
    const uint OPEN_EXISTING = 3;
    const uint FILE_ATTRIBUTE_NORMAL = 0x80;
    const int STARTF_USESTDHANDLES = 0x00000100;
    const uint EXTENDED_STARTUPINFO_PRESENT = 0x00080000;
    const uint CREATE_UNICODE_ENVIRONMENT = 0x00000400;
    const int PROC_THREAD_ATTRIBUTE_HANDLE_LIST = 0x00020002;

    [StructLayout(LayoutKind.Sequential)]
    public struct SECURITY_ATTRIBUTES
    {
        public int nLength;
        public IntPtr lpSecurityDescriptor;
        public int bInheritHandle;
    }

    [StructLayout(LayoutKind.Sequential)]
    public struct STARTUPINFO
    {
        public int cb;
        public IntPtr lpReserved;
        public IntPtr lpDesktop;
        public IntPtr lpTitle;
        public int dwX, dwY, dwXSize, dwYSize, dwXCountChars, dwYCountChars, dwFillAttribute, dwFlags;
        public short wShowWindow, cbReserved2;
        public IntPtr lpReserved2;
        public IntPtr hStdInput, hStdOutput, hStdError;
    }

    [StructLayout(LayoutKind.Sequential)]
    public struct STARTUPINFOEX
    {
        public STARTUPINFO StartupInfo;
        public IntPtr lpAttributeList;
    }

    [StructLayout(LayoutKind.Sequential)]
    public struct PROCESS_INFORMATION
    {
        public IntPtr hProcess;
        public IntPtr hThread;
        public int dwProcessId;
        public int dwThreadId;
    }

    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern IntPtr CreateFileW(string name, uint access, uint share, ref SECURITY_ATTRIBUTES sa,
        uint creation, uint flags, IntPtr template);

    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool CloseHandle(IntPtr handle);

    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool InitializeProcThreadAttributeList(IntPtr list, int count, int flags, ref IntPtr size);

    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool UpdateProcThreadAttribute(IntPtr list, uint flags, IntPtr attribute,
        IntPtr value, IntPtr size, IntPtr previous, IntPtr returned);

    [DllImport("kernel32.dll")]
    static extern void DeleteProcThreadAttributeList(IntPtr list);

    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern bool CreateProcessW(string application, string commandLine,
        IntPtr processAttributes, IntPtr threadAttributes, bool inheritHandles, uint flags,
        IntPtr environment, string currentDirectory, ref STARTUPINFOEX startupInfo,
        out PROCESS_INFORMATION processInformation);

    public static int Launch(string javaExe, string argLine, string workDir,
                             string stdinPath, string stdoutPath, string stderrPath)
    {
        SECURITY_ATTRIBUTES sa = new SECURITY_ATTRIBUTES();
        sa.nLength = Marshal.SizeOf(typeof(SECURITY_ATTRIBUTES));
        sa.lpSecurityDescriptor = IntPtr.Zero;
        sa.bInheritHandle = 1;

        IntPtr hIn = CreateFileW(stdinPath, GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE, ref sa,
            OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, IntPtr.Zero);
        IntPtr hOut = CreateFileW(stdoutPath, GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE, ref sa,
            CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL, IntPtr.Zero);
        IntPtr hErr = CreateFileW(stderrPath, GENERIC_WRITE, FILE_SHARE_READ | FILE_SHARE_WRITE, ref sa,
            CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL, IntPtr.Zero);
        if (hIn == new IntPtr(-1) || hOut == new IntPtr(-1) || hErr == new IntPtr(-1))
            throw new Win32Exception(Marshal.GetLastWin32Error(), "CreateFile failed");

        IntPtr size = IntPtr.Zero;
        InitializeProcThreadAttributeList(IntPtr.Zero, 1, 0, ref size);
        IntPtr list = Marshal.AllocHGlobal(size);
        if (!InitializeProcThreadAttributeList(list, 1, 0, ref size))
            throw new Win32Exception(Marshal.GetLastWin32Error(), "InitializeProcThreadAttributeList failed");

        IntPtr handles = Marshal.AllocHGlobal(3 * IntPtr.Size);
        Marshal.WriteIntPtr(handles, 0, hIn);
        Marshal.WriteIntPtr(handles, IntPtr.Size, hOut);
        Marshal.WriteIntPtr(handles, 2 * IntPtr.Size, hErr);
        if (!UpdateProcThreadAttribute(list, 0, (IntPtr)PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
                handles, (IntPtr)(3 * IntPtr.Size), IntPtr.Zero, IntPtr.Zero))
            throw new Win32Exception(Marshal.GetLastWin32Error(), "UpdateProcThreadAttribute failed");

        STARTUPINFOEX si = new STARTUPINFOEX();
        si.StartupInfo.cb = Marshal.SizeOf(typeof(STARTUPINFOEX));
        si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        si.StartupInfo.hStdInput = hIn;
        si.StartupInfo.hStdOutput = hOut;
        si.StartupInfo.hStdError = hErr;
        si.lpAttributeList = list;

        string commandLine = "\"" + javaExe + "\" " + argLine;
        PROCESS_INFORMATION pi;
        bool ok = CreateProcessW(javaExe, commandLine, IntPtr.Zero, IntPtr.Zero, true,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT, IntPtr.Zero, workDir, ref si, out pi);
        int error = Marshal.GetLastWin32Error();

        DeleteProcThreadAttributeList(list);
        Marshal.FreeHGlobal(list);
        Marshal.FreeHGlobal(handles);
        CloseHandle(hIn);
        CloseHandle(hOut);
        CloseHandle(hErr);
        if (!ok) throw new Win32Exception(error, "CreateProcess failed");
        CloseHandle(pi.hThread);
        CloseHandle(pi.hProcess);
        return pi.dwProcessId;
    }
}
"@

$gamePid = [OfflineProcess]::Launch($javaExe, $argLine, $workDir, $stdinPath, $stdoutPath, $stderrPath)
[IO.File]::WriteAllText($pidPath, [string]$gamePid, (New-Object System.Text.UTF8Encoding($false)))
exit 0

# Read-only AMD GPU telemetry through the display library's PMLog API
# (ADL2_New_QueryPMLogData_Get). Sensor ids from GPUOpen display-library adl_defines.h:
# 1 = PMLOG_CLK_GFXCLK (MHz), 2 = PMLOG_CLK_MEMCLK (MHz), 21 = PMLOG_GFX_VOLTAGE (mV),
# 23 = PMLOG_ASIC_POWER (W).
if (-not ('AdlPm' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class AdlPm {
  public delegate IntPtr AllocCb(int size);
  [DllImport("atiadlxx.dll", CallingConvention=CallingConvention.Cdecl)]
  public static extern int ADL2_Main_Control_Create(AllocCb callback, int enumConnectedAdapters, out IntPtr ctx);
  [DllImport("atiadlxx.dll", CallingConvention=CallingConvention.Cdecl)]
  public static extern int ADL2_Main_Control_Destroy(IntPtr ctx);
  [DllImport("atiadlxx.dll", CallingConvention=CallingConvention.Cdecl)]
  public static extern int ADL2_Adapter_NumberOfAdapters_Get(IntPtr ctx, out int num);
  [DllImport("atiadlxx.dll", CallingConvention=CallingConvention.Cdecl)]
  public static extern int ADL2_Adapter_Active_Get(IntPtr ctx, int adapterIndex, out int status);
  [DllImport("atiadlxx.dll", CallingConvention=CallingConvention.Cdecl)]
  public static extern int ADL2_New_QueryPMLogData_Get(IntPtr ctx, int adapterIndex, IntPtr data);
  static IntPtr Cb(int size) { return Marshal.AllocHGlobal(size); }
  static IntPtr _ctx = IntPtr.Zero;
  static int _adapter = -1;
  static IntPtr _buf = IntPtr.Zero;
  public static string Init() {
    if (_ctx != IntPtr.Zero) return "already";
    var d = new AllocCb(Cb);
    int rc = ADL2_Main_Control_Create(d, 1, out _ctx);
    if (rc != 0) { _ctx = IntPtr.Zero; return "create rc=" + rc; }
    int n; ADL2_Adapter_NumberOfAdapters_Get(_ctx, out n);
    for (int i = 0; i < n; i++) {
      int act; if (ADL2_Adapter_Active_Get(_ctx, i, out act) != 0 || act == 0) continue;
      _adapter = i; break;
    }
    _buf = Marshal.AllocHGlobal(2052);
    return "adapter=" + _adapter;
  }
  // returns "gfxclk,memclk,voltage,power" (MHz, MHz, mV, W) or empty on failure
  public static string Sample() {
    if (_ctx == IntPtr.Zero) { Init(); if (_ctx == IntPtr.Zero) return ",,,"; }
    if (_adapter < 0) return ",,,";
    for (int k = 0; k < 2052; k++) Marshal.WriteByte(_buf, k, 0);
    Marshal.WriteInt32(_buf, 0, 2052);
    if (ADL2_New_QueryPMLogData_Get(_ctx, _adapter, _buf) != 0) return ",,,";
    Func<int,int> val = idx => Marshal.ReadInt32(_buf, 4 + idx*8 + 4);
    Func<int,int> sup = idx => Marshal.ReadInt32(_buf, 4 + idx*8);
    return string.Format("{0},{1},{2},{3}", sup(1)!=0?val(1):-1, sup(2)!=0?val(2):-1, sup(21)!=0?val(21):-1, sup(23)!=0?val(23):-1);
  }
}
'@ -Language CSharp
}
function Get-AdlPmSample { return [AdlPm]::Sample() }

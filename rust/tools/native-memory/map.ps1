# Where the private memory of a process is: committed private regions by allocation, thread stacks
# apart, and the largest allocations. Reads the address map only.
param([int]$Id)
$ErrorActionPreference = "Stop"
Add-Type -TypeDefinition @"
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
public static class Map {
  [StructLayout(LayoutKind.Sequential)] public struct Region {
    public IntPtr BaseAddress, AllocationBase;
    public uint AllocationProtect;
    public ushort PartitionId;
    public IntPtr RegionSize;
    public uint State, Protect, Type;
  }
  [DllImport("kernel32.dll")] public static extern IntPtr VirtualQueryEx(IntPtr process, IntPtr address, out Region region, IntPtr length);
  public static List<long[]> Walk(IntPtr process) {
    var sizes = new Dictionary<long, long[]>();
    long address = 0;
    Region region;
    var length = (IntPtr)Marshal.SizeOf(typeof(Region));
    while (VirtualQueryEx(process, (IntPtr)address, out region, length) != IntPtr.Zero) {
      // Committed and private.
      if (region.State == 0x1000 && region.Type == 0x20000) {
        long key = region.AllocationBase.ToInt64();
        if (!sizes.ContainsKey(key)) sizes[key] = new long[] { 0, 0 };
        sizes[key][0] += region.RegionSize.ToInt64();
        // A guard page marks a thread's stack.
        if ((region.Protect & 0x100) != 0) sizes[key][1] = 1;
      }
      address = region.BaseAddress.ToInt64() + region.RegionSize.ToInt64();
    }
    return new List<long[]>(sizes.Values);
  }
}
"@
$process = Get-Process -Id $Id
$allocations = [Map]::Walk($process.Handle)
function Get-Mebibytes($bytes) { [math]::Round($bytes / 1MB, 1) }
$stacks = @($allocations | Where-Object { $_[1] -eq 1 })
$others = @($allocations | Where-Object { $_[1] -eq 0 } | ForEach-Object { $_[0] } | Sort-Object -Descending)
$bands = [ordered]@{ "16MiB+" = 16MB; "4-16MiB" = 4MB; "1-4MiB" = 1MB; "64KiB-1MiB" = 64KB; "under64KiB" = 0 }
$counted = [ordered]@{}
$above = [long]::MaxValue
foreach ($band in $bands.GetEnumerator()) {
  $sum = ($others | Where-Object { $_ -ge $band.Value -and $_ -lt $above } | Measure-Object -Sum).Sum
  $counted[$band.Key] = Get-Mebibytes ([long]$sum)
  $above = $band.Value
}
[ordered]@{
  privateMiB = Get-Mebibytes $process.PrivateMemorySize64
  privateRegionsMiB = Get-Mebibytes ([long]($allocations | ForEach-Object { $_[0] } | Measure-Object -Sum).Sum)
  stacksMiB = Get-Mebibytes ([long]($stacks | ForEach-Object { $_[0] } | Measure-Object -Sum).Sum)
  threads = $process.Threads.Count
  modules = $process.Modules.Count
  byAllocationSize = $counted
  largestMiB = @($others | Select-Object -First 12 | ForEach-Object { Get-Mebibytes $_ })
} | ConvertTo-Json -Compress

# Where a process holds its private memory: heaps, free space in them, stacks. Reads the heap's own
# bookkeeping, never what it holds. Only for the runner.
param([int]$Id)
Add-Type -TypeDefinition @"
using System; using System.Runtime.InteropServices; using System.Collections.Generic; using System.Text;
public static class Heap {
  [StructLayout(LayoutKind.Sequential)] struct MBI { public IntPtr BaseAddress; public IntPtr AllocationBase; public uint AllocationProtect; public uint a1; public IntPtr RegionSize; public uint State; public uint Protect; public uint Type; public uint a2; }
  [DllImport("kernel32.dll")] static extern IntPtr OpenProcess(uint access, bool inherit, int pid);
  [DllImport("kernel32.dll")] static extern IntPtr VirtualQueryEx(IntPtr p, IntPtr a, out MBI m, IntPtr len);
  [DllImport("kernel32.dll")] static extern bool ReadProcessMemory(IntPtr p, IntPtr a, byte[] b, IntPtr n, out IntPtr read);
  [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr h);
  static byte[] Read(IntPtr h, long a, int n) { var b = new byte[n]; IntPtr r; return ReadProcessMemory(h, (IntPtr)a, b, (IntPtr)n, out r) ? b : null; }
  public static string Run(int pid) {
    var o = new StringBuilder(); var hist = new Dictionary<long, long>(); long lfhBytes = 0, lfhFree = 0, lfhUsed = 0, direct = 0, directN = 0; int lfhN = 0;
    var h = OpenProcess(0x410, false, pid);
    var allocs = new SortedDictionary<long, long>(); var ranges = new List<long[]>(); var guarded = new HashSet<long>(); long imageWritable = 0;
    long a = 0; MBI m;
    while (VirtualQueryEx(h, (IntPtr)a, out m, (IntPtr)48) != IntPtr.Zero) {
      long bas = (long)m.BaseAddress, size = (long)m.RegionSize;
      if (m.State == 0x1000 && (m.Protect & 0x100) != 0) guarded.Add((long)m.AllocationBase);
      if (m.State == 0x1000 && m.Type == 0x1000000 && (m.Protect & 0xCC) != 0) imageWritable += size;
      if (m.State == 0x1000 && m.Type == 0x20000) { long ab = (long)m.AllocationBase; long v; allocs.TryGetValue(ab, out v); allocs[ab] = v + size; ranges.Add(new long[]{bas, bas+size}); }
      a = bas + size;
    }
    long stackBytes = 0; int stacks = 0; long totalBusy = 0, totalFree = 0, segBytes = 0, virtBytes = 0, otherBytes = 0; var heaps = new HashSet<long>();
    foreach (var kv in allocs) {
      long ab = kv.Key, committed = kv.Value;
      if (guarded.Contains(ab)) { stackBytes += committed; stacks++; continue; }
      var head = Read(h, ab, 0x60); if (head == null) continue;
      uint sig = BitConverter.ToUInt32(head, 0x10);
      if (sig == 0xffeeffee) {
        long heap = BitConverter.ToInt64(head, 0x28), first = BitConverter.ToInt64(head, 0x40), last = BitConverter.ToInt64(head, 0x48);
        heaps.Add(heap); segBytes += committed;
        var enc = Read(h, heap + 0x80, 16);
        long busy = 0, free = 0, largestFree = 0, at = first; int nb = 0, nf = 0, bad = 0;
        while (at < last) {
          var e = Read(h, at, 16);
          if (e == null) { long next = long.MaxValue; foreach (var r in ranges) if (r[0] > at && r[0] < next) next = r[0]; if (next >= last) break; at = next; continue; }
          for (int i = 8; i < 16; i++) e[i] ^= enc[i];
          int units = BitConverter.ToUInt16(e, 8); byte flags = e[10];
          if (units == 0 || (byte)(e[8]^e[9]^e[10]) != e[11]) { bad++; long next = long.MaxValue; foreach (var r in ranges) if (r[0] > at && r[0] < next) next = r[0]; if (next >= last) break; at = next; continue; }
          long len = units * 16L;
          if ((flags & 1) != 0) { busy += len; nb++; long c; hist.TryGetValue(len, out c); hist[len] = c + 1; var u = len >= 1024 ? Read(h, at + 16, 0x30) : null;
            if (u != null && BitConverter.ToUInt32(u, 0x14) == 0xf0e0d0c0) { long count = BitConverter.ToInt64(u, 0x20); if (count > 0 && count < 70000) { var bits = Read(h, at + 16 + 0x30, (int)((count + 63) / 64 * 8)); long set = 0; for (int i = 0; i < count; i++) if ((bits[i / 8] >> (i % 8) & 1) != 0) set++; long stride = (len - 16 - 0x30 - bits.Length) / count / 16 * 16; lfhN++; lfhBytes += len; lfhUsed += set * stride; lfhFree += (count - set) * stride; } } else { direct += len; directN++; } } else { free += len; nf++; if (len > largestFree) largestFree = len; }
          at += len;
        }
        totalBusy += busy; totalFree += free;
        if (committed >= 900000) o.AppendFormat("segment heap={0:x} committed {1:n2} MB: busy {2:n2} MB in {3}, free {4:n2} MB in {5} (largest {6:n2}), resyncs {7}\n", heap, committed/1048576.0, busy/1048576.0, nb, free/1048576.0, nf, largestFree/1048576.0, bad);
      } else if (BitConverter.ToInt64(head, 0x20) == committed && committed >= 500000) {
        virtBytes += committed; if (committed >= 900000) o.AppendFormat("own block (VirtualAlloc by the heap) {0:n2} MB\n", committed/1048576.0);
      } else { otherBytes += committed; if (committed >= 900000) o.AppendFormat("other private allocation {0:n2} MB, signature {1:x8}\n", committed/1048576.0, sig); }
    }
    o.AppendFormat("TOTAL: segments {0:n1} MB (busy {1:n1}, free {2:n1}) in {3} heap(s); own blocks {4:n1} MB; other private {5:n1} MB\n", segBytes/1048576.0, totalBusy/1048576.0, totalFree/1048576.0, heaps.Count, virtBytes/1048576.0, otherBytes/1048576.0);
    var keys = new List<long>(hist.Keys); keys.Sort((x, y) => (hist[y]*y).CompareTo(hist[x]*x)); for (int i = 0; i < Math.Min(18, keys.Count); i++) o.AppendFormat("size {0} x {1} = {2:n2} MB\n", keys[i], hist[keys[i]], keys[i]*hist[keys[i]]/1048576.0);
    long[] edges = {64,256,1024,4096,8192,16384,65536,131072,262144,524288,long.MaxValue}; long prev = 0; foreach (var edge in edges) { long sum = 0, n = 0; foreach (var k in hist.Keys) if (k > prev && k <= edge) { sum += k*hist[k]; n += hist[k]; } o.AppendFormat("up to {0}: {1} blocks {2:n2} MB\n", edge, n, sum/1048576.0); prev = edge; }
    o.AppendFormat("LFH containers {0}: {1:n1} MB, slots in use {2:n1} MB, slots free {3:n1} MB\nother busy blocks {4}: {5:n1} MB\n", lfhN, lfhBytes/1048576.0, lfhUsed/1048576.0, lfhFree/1048576.0, directN, direct/1048576.0);
    o.AppendFormat("stacks {0}: {1:n1} MB; writable pages of programs {2:n1} MB\n", stacks, stackBytes/1048576.0, imageWritable/1048576.0);
    CloseHandle(h); return o.ToString();
  }
}
"@
[Heap]::Run($Id) -split "`n" | Where-Object { $_ -match "^(TOTAL|LFH|other busy|stacks)" }

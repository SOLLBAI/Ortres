# 2060 X456 HostResources analysis (refs #2060)

## Status
- #1944 X794 HostProcess CLOSED READY (Platform, Environment)

READY unblocked.

## Declarations in scope 181 lines resourceMonitor/HostResources.ts
- HostResources extends Context.Service HostResources read Effect HostResourcesSnapshot
- parseCpuList list string => ReadonlySet number | null: cpus Set for range split "," match /^(\d+)(?:-(\d+))?$/ trim, if !match return null, for cpu Number match1..Number match2??match1 add
- pinnedCpu stat string allowed set => {idle total count}|null: cpu idle total count 0, for [, id, fields] stat matchAll /^cpu(\d+) (.+)$/gm, if !allowed has id continue, counters fields trim split /\s+/ map Number, at index => counters[index]??0, idle at3+at4 total idle+at0+at1+at2+at5+at6+at7, count++
- readCpu => {idle total count}: cpus NodeOS.cpus reduce sum idle total user nice sys idle irq, count length
- cgroupNumber text string pattern RegExp => number | null: exec [1] => Number or null
- make Effect.fn HostResources.make: fs FileSystem FileSystem Platform HostProcess Platform spawner ChildProcessSpawner ChildProcessSpawner, readFile path => readFileString orElse ""
- sample Effect.fn: cgroupPath linux? /^0::(\/.*)$/m exec readFile /proc/self/cgroup [1] : undefined, cgroup cgroupPath? /sys/fs/cgroup + cgroupPath replace /$/ , cpuMax cgroup? /^(\d+) (\d+)$/ exec readFile cgroup/cpu.max trim : null, readCpuUsage cpuMax? map readFile cgroup/cpu.stat => cgroupNumber stat /^usage_usec (\d+)$/m : succeed null, allowedCpus linux? parseCpuList /^Cpus_allowed_list:\s*(\S+)$/m exec readFile /proc/self/status [1] ?? "" : null, sampleCpu allowed? map readFile /proc/stat => pinnedCpu stat allowed ?? readCpu() : sync readCpu(), previousCpu sampleCpu(), previousUsage readCpuUsage(), startedAt currentTimeMillis, sleep 200 millis, cpu sampleCpu(), usage readCpuUsage(), elapsedMicros currentTimeMillis-startedAt *1000, totalDelta cpu.total-previous.total, idleDelta cpu.idle-previous.idle, cpuCount cpu.count, hostUtilization previous.count==cpu.count && totalDelta>0 && idleDelta>=0 ? min 1 max 0 1-idleDelta/totalDelta : null, cpuUtilization hostUtilization
- if cpuMax: capacity min Number(cpuMax[1])/Number(cpuMax[2]) cpu.count, cpuCount max 1 floor capacity, cgroupIdle previousUsage!==null && usage!==null && elapsed>0 ? capacity - (usage-previous)/elapsed : null, hostIdle hostUtilization null? null : cpu.count*(1-hostUtilization), idle cgroupIdle null||hostIdle null ? cgroupIdle??hostIdle : min, cpuUtilization idle null? null : min1 max0 1-idle/capacity
- totalMemoryBytes totalmem(), availableMemoryBytes freemem(), linux meminfo linuxMemAvailableBytes available, darwin vm_stat spawner string make /usr/bin/vm_stat ignore stderr ignore timeout 1 sec orElse "" darwinAvailableMemory
- memoryMax cgroup? cgroupNumber readFile cgroup/memory.max /^(\d+)$/m : null
- memoryCurrent max null? null : cgroupNumber readFile memory.current /^(\d+)$/m
- if max!==null && current!==null totalMemoryBytes min total memoryMax, reclaimable cgroupNumber readFile memory.stat /^inactive_file (\d+)$/m ??0, availableMemoryBytes min available memoryMax-(current-reclaimable)
- return sampledAt toEpochMillis now, cpuUtilization, cpuCount, availableMemoryBytes min total max 0 available, totalMemoryBytes
- cache make capacity 1 lookup _key host => sample timeToLive 5 seconds
- return HostResources.of read Cache.get host
- layer Layer.effect HostResources make

## Tests
HostResources.test.ts 7 cases: reports CPU quota usage of cgroup (cpuCount 1 cpuUtilization 0.75 with cpu.max 100000 100000 usage 5000000->5150000), reports memory against memory.max (total GiB available GiB-500MiB with reclaimable), counts busy host against idle quota-limited cgroup (host 90% busy quota 2 CPU, utilization 0.6), samples CPUs pinned to by id not by os.cpus index (Cpus_allowed_list 4, cpu4 saturated), keeps host memory when memory.current unreadable, keeps host values when no limits (cpuCount 8 utilization 0.25 available 2GiB), falls back to host load when cpu.stat unreadable (cpuCount 2 utilization 0.6)

## Rust plan
- File rust/crates/ortresd/src/resource_monitor/host_resources.rs
- HostResourcesSnapshot sampled_at cpu_utilization Option f64 cpu_count available total
- parse_cpu_list list &str => Option HashSet usize: cpus Set for range split "," match /^(\d+)(?:-(\d+))?$/ trim, if !match return None, for cpu Number match1..match2??match1 add
- pinned_cpu stat &str allowed &HashSet usize => Option CpuSample {idle total count}: cpu idle total count 0, for [, id, fields] stat matchAll /^cpu(\d+) (.+)$/gm, if !allowed has id continue, counters fields trim split /\s+/ map Number, at index => counters[index]??0, idle at3+at4 total idle+at0+at1+at2+at5+at6+at7, count++
- read_cpu => {idle total count}: cpus NodeOS.cpus reduce sum idle total user nice sys idle irq, count length
- cgroup_number text &str pattern &str => Option u64: exec [1] => Number or None
- make Effect.fn: fs FileSystem Platform spawner ChildProcessSpawner, readFile path => readFileString orElse ""
- sample async fn: cgroupPath linux? /^0::(\/.*)$/m exec readFile /proc/self/cgroup [1] : None, cgroup cgroupPath? /sys/fs/cgroup + cgroupPath replace /$/ , cpuMax cgroup? /^(\d+) (\d+)$/ exec readFile cgroup/cpu.max trim : None, readCpuUsage cpuMax? map readFile cgroup/cpu.stat => cgroupNumber stat /^usage_usec (\d+)$/m : None, allowedCpus linux? parseCpuList /^Cpus_allowed_list:\s*(\S+)$/m exec readFile /proc/self/status [1] ?? "" : None, sampleCpu allowed? map readFile /proc/stat => pinnedCpu stat allowed ?? readCpu() : readCpu(), previousCpu sampleCpu(), previousUsage readCpuUsage(), startedAt currentTimeMillis, sleep 200 millis, cpu sampleCpu(), usage readCpuUsage(), elapsedMicros currentTimeMillis-startedAt *1000, totalDelta cpu.total-previous.total, idleDelta cpu.idle-previous.idle, cpuCount cpu.count, hostUtilization previous.count==cpu.count && totalDelta>0 && idleDelta>=0 ? min 1 max 0 1-idleDelta/totalDelta : None, cpuUtilization hostUtilization, if cpuMax: capacity min Number(cpuMax[1])/Number(cpuMax[2]) cpu.count, cpuCount max 1 floor capacity, cgroupIdle previousUsage!=None && usage!=None && elapsed>0 ? capacity - (usage-previous)/elapsed : None, hostIdle hostUtilization None? None : cpu.count*(1-hostUtilization), idle cgroupIdle None||hostIdle None ? cgroupIdle??hostIdle : min, cpuUtilization idle None? None : min1 max0 1-idle/capacity, totalMemoryBytes totalmem(), availableMemoryBytes freemem(), linux meminfo linuxMemAvailableBytes available, darwin vm_stat spawner string make /usr/bin/vm_stat ignore stderr ignore timeout 1 sec orElse "" darwinAvailableMemory, memoryMax cgroup? cgroupNumber readFile cgroup/memory.max /^(\d+)$/m : None, memoryCurrent max None? None : cgroupNumber readFile memory.current /^(\d+)$/m, if max!=None && current!=None totalMemoryBytes min total memoryMax, reclaimable cgroupNumber readFile memory.stat /^inactive_file (\d+)$/m ??0, availableMemoryBytes min available memoryMax-(current-reclaimable), return sampledAt toEpochMillis now, cpuUtilization, cpuCount, availableMemoryBytes min total max 0 available, totalMemoryBytes, cache make capacity 1 lookup _key host => sample timeToLive 5 seconds return HostResources.of read Cache.get host layer Layer.effect HostResources make

## Files
- rust/crates/ortresd/src/resource_monitor/host_resources.rs and mod line in lib.rs/main.rs mod resource_monitor { host_resources }

## Self-check strings
- /sys/fs/cgroup exact
- /proc/self/cgroup exact /^0::(\/.*)$/m exact
- /sys/class/dmi/id? No that was previous, for this: /proc/self/status Cpus_allowed_list exact /^Cpus_allowed_list:\s*(\S+)$/m
- /proc/stat exact /^cpu(\d+) (.+)$/gm
- /proc/sys/kernel/osrelease? For hostResources not, but cpu.max ^(\d+) (\d+)$ exact, cpu.stat ^usage_usec (\d+)$ exact, memory.max ^(\d+)$ exact, memory.current ^(\d+)$ exact, memory.stat ^inactive_file (\d+)$ exact, MemAvailable etc
- 200 millis sleep exact
- 60 * 60_000? No

## Verification
cd rust
cargo fmt --check
cargo clippy --workspace -- -D warnings
cargo test -p ortresd -- host_resources

## Branch per rules
feat/2060-host-resources single issue only

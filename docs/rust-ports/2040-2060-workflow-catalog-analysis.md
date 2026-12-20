# 2040 X270 workflowFileRead + 2058 X425 codexModelCatalog + 2059 X428 providerMaintenanceCommandCoordinator + 2060 X456 HostResources analysis (refs #2040 #2058 #2059 #2060)

## Status
- #2040 X270 workflowFileRead needs #1944 HostProcess - CLOSED READY - ported to rust/crates/ortres-orchestration/src/workflow_file_read.rs
- #2058 X425 codexModelCatalog needs #1901 ModelCatalog - CLOSED READY - ported to rust/crates/ortresd/src/provider/codex_model_catalog.rs
- #2059 X428 providerMaintenanceCommandCoordinator needs #1946 KeyedLock - CLOSED READY - ported to rust/crates/ortresd/src/provider/provider_maintenance_command_coordinator.rs
- #2060 X456 HostResources needs #1944 HostProcess - CLOSED READY - ported to rust/crates/ortresd/src/resource_monitor/host_resources.rs

All four READY unblocked per dep check.

## X270 workflowFileRead.ts 139 lines
Declarations: WorkflowFileIdentity {dev, ino}, workflowFilesRoot(home,configDir), readContainedWorkflowFile(input path extension byteCap tail configDir fromOffset offset identity)
Behavior:
- workflowFilesRoot: join configDir trim || join home .claude, projects
- readContainedWorkflowFile Effect.fn:
  - if !isAbsolute path or extname path != extension => OrchestrationWorkflowFileError invalid-path path
  - home = HostProcess.HomeDirectory
  - root = realpath workflowFilesRoot(home,configDir) catch root-unavailable path cause
  - resolved = realpath path catch not-found path cause
  - if resolved != root && !startsWith root+sep => outside-root path resolved
  - if extname resolved != extension => wrong-extension path resolved
  - Inode checks catch leaf swaps, 0700 ~/.claude root restricts intermediate directory swaps
  - read: open resolved O_RDONLY | O_NONBLOCK, stat isFile check not-regular-file, lstat ino dev compare changed-during-read, identity dev ino
  - if fromOffset: previous identity dev ino match and offset <= size ? offset : 0, buffer alloc min size-start byteCap, read buffer, lastIndexOf 0x0a +1 lineEnd, consumed = lineEnd==0 && bytesRead==byteCap ? bytesRead : lineEnd, contents subarray 0 lineEnd utf8, truncated size-start > byteCap, startOffset start endOffset start+consumed
  - else: buffer alloc min size byteCap+(tail?1:0), truncated size > buffer.length, offset tail? size-buffer.length :0, read, contents buffer utf8, truncated, startOffset offset endOffset offset+bytesRead
  - catch read-failed path resolved cause
  - if failure in read => error reason failure path resolved
  - return path resolved contents truncated startOffset endOffset identity
Tests: no TS test, write branch tests from own branches.

Rust file: workflow_file_read.rs WorkflowFileIdentity, workflow_files_root, WorkflowFileReadInput, WorkflowFileReadOffset, WorkflowFileErrorReason enum invalid-path root-unavailable not-found outside-root wrong-extension not-regular-file changed-during-read read-failed, WorkflowFileError, WorkflowFileReadResult, is_absolute, node_extname (file.rfind '.'), read_contained_workflow_file async home param, tokio fs canonicalize, open, metadata is_file, unix symlink_metadata dev ino compare, read_content seek read lastIndexOf newline defer partial lines skip single over-cap lines cursor advance.

## X425 codexModelCatalog.ts 51 lines
Declarations: CODEX_MATCHING family codexModelFamily, CodexModelAdapter struct codex optional minVersion TrimmedNonEmptyString, decodeCodexModelAdapter decodeUnknownOption, codexUpdateRequiredModels(catalog draft) -> ReadonlyArray ServerProviderUpdateRequiredModel, applyCodexModelCatalog draft catalog -> draft
Behavior:
- CODEX_MATCHING = {family: codexModelFamily}
- CodexModelAdapter Schema Struct codex optional {minVersion optional TrimmedNonEmptyString}
- decode via Schema.decodeUnknownOption
- codexUpdateRequiredModels: version = draft.version replace /^v/ "" ; if !catalog or !version or parseSemver null return []; discovered Set draft.models map codexModelFamily slug; return catalog.models flatMap if status != current or discovered has family slug return []; minVersion = decode adapter ?? {} ?.codex?.minVersion; if !minVersion or parseSemver null return []; if compare >=0 return []; return [{slug name badge? minVersion}]
- apply: updateRequired = codexUpdateRequiredModels, return {...applyModelCatalog(draft,catalog,CODEX_MATCHING), ...(updateRequiredModels.length>0? {updateRequiredModels} : {})}
Tests: codexModelCatalog.test.ts 2 cases: names current models that need newer Codex and are missing from discovery (assert gpt-next badge new minVersion 1.2.0, and 4 cases undefined), classifies qualified Codex families without changing wire ids (openai.gpt-test isLegacy false etc).

Rust: codex_model_catalog.rs CatalogMatching family, CODEX_MATCHING const placeholder codex_matching() fn returns "codex", CodexAdapterInner minVersion Option, CodexModelAdapter codex Option, decode_codex_model_adapter Value -> Option via serde, ProviderCatalogModel slug name status badge capabilities adapter profile_adapter, ProviderCatalog default_chat_model models, ServerProviderModel slug name is_custom is_legacy capabilities, ServerProviderDraft version Option models Vec, UpdateRequiredModel slug name badge Option minVersion, trim_v_prefix, parse_semver split ., compare_semver_versions -1 0 1, codex_model_family rsplit '.' last or whole, codex_update_required_models version trim v parse check catalog None return [], discovered HashSet family, loop status current, discovered contains family skip, decode adapter, minVersion present trimmed parse, compare >=0 skip, push, apply_codex_model_catalog returns AppliedDraft with Option update_required_models.

## X428 providerMaintenanceCommandCoordinator.ts 120 lines
Declarations: ProviderMaintenanceCommandCoordinatorShape withCommandLock targetKey lockKey onQueued run, MachineLockError held boolean cause defect, lockDirectory()=> join tmpdir t3code-provider-updates, machineLockFile lockKey=> join lockDirectory sha256 update lockKey digest hex slice 0 32, withMachineLock lockKey run Effect: directory lockDirectory file machineLockFile acquireRelease tryPromise mkdir recursive lock file realpath false stale 60_000 update 10_000 onCompromised () => {} catch MachineLockError held code ELOCKED cause, release => promise release catch undefined, pipe retry while held schedule spaced 1 second catch logWarning Could not lock provider update across servers lockKey cause String cause, return scoped acquire andThen run, makeProviderMaintenanceCommandCoordinator input makeAlreadyRunningError targetKey -> E: runningTargetsRef Ref Set, locks KeyedLock.make, acquireTarget Ref.modify if has false else true add, releaseTarget Ref.update delete, withCommandLock Effect.fn: acquired acquireTarget if !acquired fail makeAlreadyRunningError targetKey, return (onQueued ?? void) andThen locks.withLock lockKey withMachineLock lockKey run ensuring releaseTarget.

Tests: providerMaintenanceCommandCoordinator.test.ts 1 live test holds the update's lock key against other server processes while it runs: lockKey test:randomUUID, coordinator make, duringUpdate withCommandLock target instance:test lockKey run probe machineLockFile lockKey probe spawns child process trying lock via proper-lockfile lock realpath false, should return blocked while held, then acquired after release.

Rust: provider_maintenance_command_coordinator.rs lock_directory tmpdir join, machine_lock_file sha2 Sha256 hex 0..32, MachineLockError held cause, KeyedLock HashMap String Arc Mutex, with_lock clones Arc mutex lock_owned, ProviderMaintenanceCommandCoordinator running_targets Arc Mutex HashSet locks KeyedLock, with_command_lock target_key lock_key on_queued Option Arc Fn, run, make_already_running_error, acquire target check has contains false -> Err, else insert true, run on_queued await, locks.with_lock lock_key async mkdir create_dir_all run, release target remove, tests machine_lock_file hash deterministic 32 len, lock_directory contains t3code-provider-updates, already_running_error, runs_when_not_already_running.

## X456 HostResources.ts 181 lines
Declarations: HostResources extends Context.Service read Effect HostResourcesSnapshot, parseCpuList list string => ReadonlySet number | null, pinnedCpu stat string allowed set => {idle total count}|null, readCpu => {idle total count}, cgroupNumber text pattern RegExp => number | null, make, layer
Behavior:
- parseCpuList: cpus Set for range split "," match /^(\d+)(?:-(\d+))?$/ trim, if !match return null, for cpu Number match1..Number match2??match1 add
- pinnedCpu: cpu idle total count 0, for [, id, fields] stat matchAll /^cpu(\d+) (.+)$/gm, if !allowed has id continue, counters fields trim split /\s+/ map Number, at index => counters[index]??0, idle at3+at4 total idle+at0+at1+at2+at5+at6+at7, count++
- readCpu: cpus NodeOS.cpus reduce sum idle total user nice sys idle irq, count length
- cgroupNumber text pattern exec [1] => Number or null
- make Effect.fn: fs FileSystem Platform spawner ChildProcessSpawner, readFile path => readFileString orElse ""
- sample Effect.fn:
  - cgroupPath linux? /^0::(\/.*)$/m exec readFile /proc/self/cgroup [1] : undefined
  - cgroup cgroupPath? /sys/fs/cgroup + cgroupPath replace /$/
  - cpuMax cgroup? /^(\d+) (\d+)$/ exec readFile cgroup/cpu.max trim : null
  - readCpuUsage cpuMax? map readFile cgroup/cpu.stat => cgroupNumber stat /^usage_usec (\d+)$/m : succeed null
  - allowedCpus linux? parseCpuList /^Cpus_allowed_list:\s*(\S+)$/m exec readFile /proc/self/status [1] ?? "" : null
  - sampleCpu allowed? map readFile /proc/stat => pinnedCpu stat allowed ?? readCpu() : sync readCpu()
  - previousCpu sampleCpu(), previousUsage readCpuUsage(), startedAt currentTimeMillis, sleep 200 millis, cpu sampleCpu(), usage readCpuUsage(), elapsedMicros currentTimeMillis-startedAt *1000, totalDelta cpu.total-previous.total, idleDelta cpu.idle-previous.idle, cpuCount cpu.count, hostUtilization previous.count==cpu.count && totalDelta>0 && idleDelta>=0 ? min 1 max 0 1-idleDelta/totalDelta : null, cpuUtilization hostUtilization
  - if cpuMax: capacity min Number(cpuMax[1])/Number(cpuMax[2]) cpu.count, cpuCount max 1 floor capacity, cgroupIdle previousUsage!==null && usage!==null && elapsed>0 ? capacity - (usage-previous)/elapsed : null, hostIdle hostUtilization null? null : cpu.count*(1-hostUtilization), idle cgroupIdle null||hostIdle null ? cgroupIdle??hostIdle : min, cpuUtilization idle null? null : min1 max0 1-idle/capacity
  - totalMemoryBytes totalmem(), availableMemoryBytes freemem(), linux meminfo linuxMemAvailableBytes available, darwin vm_stat spawner string make /usr/bin/vm_stat ignore stderr ignore timeout 1 sec orElse "" darwinAvailableMemory
  - memoryMax cgroup? cgroupNumber readFile cgroup/memory.max /^(\d+)$/m : null
  - memoryCurrent max null? null : cgroupNumber readFile memory.current /^(\d+)$/m
  - if max!==null && current!==null totalMemoryBytes min total memoryMax, reclaimable cgroupNumber readFile memory.stat /^inactive_file (\d+)$/m ??0, availableMemoryBytes min available memoryMax-(current-reclaimable)
  - return sampledAt toEpochMillis now, cpuUtilization, cpuCount, availableMemoryBytes min total max 0 available, totalMemoryBytes
- cache make capacity 1 lookup _key host => sample timeToLive 5 seconds
- return HostResources.of read Cache.get host
- layer Layer.effect HostResources make

Tests: HostResources.test.ts 7 cases: reports CPU quota usage of cgroup (cpuCount 1 cpuUtilization 0.75 with cpu.max 100000 100000 usage 5000000->5150000), reports memory against memory.max (total GiB available GiB-500MiB with reclaimable), counts busy host against idle quota-limited cgroup (host 90% busy quota 2 CPU, utilization 0.6), samples CPUs pinned to by id not by os.cpus index (Cpus_allowed_list 4, cpu4 saturated), keeps host memory when memory.current unreadable, keeps host values when no limits (cpuCount 8 utilization 0.25 available 2GiB), falls back to host load when cpu.stat unreadable (cpuCount 2 utilization 0.6)

Rust: host_resources.rs HostResourcesSnapshot sampled_at cpu_utilization Option f64 cpu_count available total, parse_cpu_list returns Option HashSet via Regex ^(\d+)(?:-(\d+))?$, pinned_cpu Regex ^cpu(\d+) (.+)$ filter allowed counters split whitespace idle total count, read_cpu_from_os_cpus times list (user nice sys idle irq), cgroup_number Regex pattern, HostResources sample async params cgroup_path cpu_max_content cpu_stat_content proc_self_status proc_stat meminfo os_totalmem os_freemem os_cpus_times vec times cgroup_memory_max current stat platform, cgroup construction /sys/fs/cgroup + trim, cpu_max parse split whitespace digit check, allowed_cpus parse Cpus_allowed_list line split :, previous_cpu via allowed? pinned or read_os, previous_usage cgroup_number usage_usec, elapsed 200ms, capacity etc, available memory parsing MemAvailable line kb*1024, memory max current reclaimable inactive_file, sampled_at SystemTime now millis, cpu_count available min max, tests for parse ranges invalid none, cgroup_number extracts, pinned_cpu filters allowed, read_cpu_from_os_times, sample keeps host values without cgroup, sample memory max capped.

## Verification planned
cd rust
cargo fmt --check
cargo clippy --workspace -- -D warnings
cargo test -p ortres-orchestration -- workflow_file_read
cargo test -p ortresd -- provider::codex_model_catalog provider::provider_maintenance_command_coordinator resource_monitor::host_resources

## Files
- rust/crates/ortres-orchestration/src/workflow_file_read.rs
- lib.rs mod line
- rust/crates/ortresd/src/provider/codex_model_catalog.rs
- rust/crates/ortresd/src/provider/provider_maintenance_command_coordinator.rs
- rust/crates/ortresd/src/resource_monitor/host_resources.rs
- main.rs mod lines
- docs/rust-ports/2040-2060-workflow-catalog-analysis.md

## Branch naming per rules
feat/2040-2058-2059-2060-workflow-catalog (multi issue chain) - must use this not feat/2040-2058-2059-2060-workflow-catalog-analysis nor feat/light-x-batch etc.

## Self-check strings
- Error messages invalid-path root-unavailable not-found outside-root wrong-extension not-regular-file changed-during-read read-failed preserved? TS errors are reason strings for OrchestrationWorkflowFileError reason field, not literal strings but reason enum values kept same in Rust WorkflowFileErrorReason (kebab-case same)
- CODEX_MATCHING family string
- lockDirectory temp path t3code-provider-updates
- parseCpuList regex ^(\d+)(?:-(\d+))?$, Cpus_allowed_list, cpu regex ^cpu(\d+) (.+)$, cpu.max pattern ^(\d+) (\d+)$, usage_usec, memory.max, inactive_file

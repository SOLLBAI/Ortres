# 2310 X87 ServerEnvironmentLabel analysis (refs #2310)

## Status
- #1944 X794 HostProcess CLOSED READY (Platform, Hostname, Environment)
- #2244 X325 processRunner 1-409 CLOSED READY (ProcessRunner)

All READY unblocked.

## Declarations in scope 226 lines environment/ServerEnvironmentLabel.ts
- ResolveServerEnvironmentLabelInput cwdBaseName string
- ServerEnvironmentLabelCommandProbe Literals macos-computer-name linux-pretty-hostname type
- ServerEnvironmentLabelFileError TaggedError ServerEnvironmentLabelFileError operation Literals inspect read path String cause Defect message Failed to ${operation} environment-label file at ${path}.
- ServerEnvironmentLabelCommandError TaggedError probe ServerEnvironmentLabelCommandProbe executable String argumentCount Number cause Defect message Failed to run environment-label probe '${probe}' with ${executable}.
- normalizeLabel value string|null|undefined => string|null trimmed && length>0 ? trimmed : null
- parseMachineInfoValue raw string key string => string|null for line split \r?\n trim length 0 or startsWith # or !startsWith `${key}=` continue value slice key.length+1 trim if (starts with " and ends with ") or (starts with ' and ends with ') return normalizeLabel value slice 1 -1 return normalizeLabel value return null
- readLinuxMachineInfo Effect.fn readLinuxMachineInfo fs FileSystem FileSystem exists /etc/machine-info mapError cause => ServerEnvironmentLabelFileError operation inspect path machineInfoPath cause flatMap exists ? readFileString machineInfoPath mapError cause => FileError operation read path machineInfoPath cause : succeed null catchTags ServerEnvironmentLabelFileError logDebug message annotateLogs operation path cause as null
- runFriendlyLabelCommand Effect.fn runFriendlyLabelCommand input probe ServerEnvironmentLabelCommandProbe command string args readonly string[] processRunner ProcessRunner processRunner.run command args timeout 5 seconds timeoutBehavior timedOutResult mapError cause => ServerEnvironmentLabelCommandError probe executable argumentCount cause asSome catchTags CommandError logDebug message annotateLogs probe executable argumentCount cause as none, if Option.isNone result || result.value.code !==0 return null return normalizeLabel result.value.stdout
- resolveFriendlyHostLabel Effect.fn resolveFriendlyHostLabel platform HostProcess.Platform if platform darwin return runFriendlyLabelCommand probe macos-computer-name command scutil args [--get ComputerName] if platform linux machineInfo normalizeLabel yield* readLinuxMachineInfo if machineInfo prettyHostname parseMachineInfoValue machineInfo PRETTY_HOSTNAME if prettyHostname return prettyHostname return runFriendlyLabelCommand probe linux-pretty-hostname command hostnamectl args [--pretty] return null
- isWsl Effect.fn isWsl if Platform !== linux return false fileSystem FileSystem readFileString /proc/sys/kernel/osrelease orElseSucceed "" return kernelRelease toLowerCase includes microsoft
- Comment Names this environment instead of the machine, e.g. for staged demos and scenario captures.
- labelOverride Config.String ORTRES_ENVIRONMENT_LABEL pipe Config.option map Option.flatMap label => Option.fromNullishOr normalizeLabel label
- resolveServerEnvironmentLabel Effect.fn resolveServerEnvironmentLabel input ResolveServerEnvironmentLabelInput override yield* labelOverride orElseSucceed none if Option.isSome override return override.value friendlyHostLabel yield* resolveFriendlyHostLabel if friendlyHostLabel return friendlyHostLabel hostname normalizeLabel yield* HostProcess.Hostname if hostname // WSL inherits Windows hostname, so qualify it to tell two environments apart. if yield* isWsl() distro normalizeLabel (yield* HostProcess.Environment).WSL_DISTRO_NAME return distro ? ${hostname} WSL (${distro}) : ${hostname} WSL return hostname return normalizeLabel input.cwdBaseName ?? "T3 environment"

## Tests: No TS test, write branch tests from own branches per issue – test normalizeLabel, parseMachineInfoValue, labelOverride, file error message, command error message, probe as_str, resolve override takes precedence, fallback to cwdBaseName, fallback to T3 environment when cwd empty, uses hostname, WSL qualifies hostname, isWsl non-linux false etc.

## Rust plan
- File rust/crates/ortresd/src/environment/server_environment_label.rs
- ResolveServerEnvironmentLabelInput cwd_base_name String
- ServerEnvironmentLabelCommandProbe enum MacosComputerName LinuxPrettyHostname as_str macos-computer-name linux-pretty-hostname
- ServerEnvironmentLabelFileError operation path cause message Failed to {operation} environment-label file at {path}.
- ServerEnvironmentLabelCommandError probe executable argument_count cause message Failed to run environment-label probe '{probe}' with {executable}.
- normalize_label Option str => Option String trim empty None else Some trimmed
- parse_machine_info_value raw key => Option String for line split \r or \n trim empty or startsWith # or !startsWith key= continue value slice key.len+1 trim if startsWith " and endsWith " or ' and endsWith ' return normalize_label slice 1 -1 return normalize_label value return None
- read_linux_machine_info async Path exists /etc/machine-info if not exists None else read_to_string catch log debug message annotate logs operation read path cause as None
- ProcessResult code stdout, run_friendly_label_command probe command args => Option String ProcessRunner equivalent tokio process Command args output status code !=0 None else normalize_label stdout, catch log debug
- resolve_friendly_host_label platform &str => Option String if darwin run scutil --get ComputerName if linux machine_info normalize_label read_linux_machine_info prettyHostname parse_machine_info_value PRETTY_HOSTNAME if pretty return pretty return run_friendly_label_command hostnamectl --pretty else None
- is_wsl platform &str => bool if platform != linux false else read /proc/sys/kernel/osrelease orElse "" to_lowercase contains microsoft
- Comment Names this environment instead of the machine, e.g. for staged demos and scenario captures.
- label_override_from_env env_value Option &str => Option String normalize_label
- resolve_server_environment_label input ResolveServerEnvironmentLabelInput env_override Option String platform &str hostname Option String wsl_distro_name Option String => String if override Some return override, friendly host label if Some return, hostname normalize if Some // WSL inherits... if is_wsl distro normalize Some? format Horst WSL (distro) : Horst WSL else hostname, normalize_label cwd_base_name ?? T3 environment

## Files
- rust/crates/ortresd/src/environment/server_environment_label.rs and mod line in lib.rs/main.rs #[path = "environment/server_environment_label.rs"] mod server_environment_label;

## Self-check strings
- Failed to ${operation} environment-label file at ${path}. exact message
- Failed to run environment-label probe '${probe}' with ${executable}. exact
- macos-computer-name exact, linux-pretty-hostname exact
- /etc/machine-info exact, PRETTY_HOSTNAME exact
- scutil exact, --get ComputerName exact, hostnamectl --pretty exact
- /proc/sys/kernel/osrelease exact, microsoft exact (lowercase check)
- ORTRES_ENVIRONMENT_LABEL exact
- WSL inherits the Windows hostname, so qualify it to tell the two environments apart. exact comment
- Names this environment instead of the machine, e.g. for staged demos and scenario captures. exact comment
- Server startup waits on this; hostnamectl can block on D-Bus when hostnamed is down. exact comment
- T3 environment exact fallback

## Verification
cd rust
cargo fmt --check
cargo clippy --workspace -- -D warnings
cargo test -p ortresd

## Branch per rules
feat/2310-server-env-label single issue only

# 2308 X74 SimlockDeviceHost 1-457 analysis (refs #2308)

## Status
BLOCKED:
- #1775 X59 AgentDeviceTarget CLOSED READY (writeAgentDeviceConfig)
- #1777 X62 DeviceHost CLOSED READY
- #2244 X325 processRunner CLOSED READY (ProcessRunner)
- #1859 X473 settingsSecretValue CLOSED READY (requireSettingsSecret)
- #1937 X787 SecretResolver CLOSED READY
- #1944 X794 HostProcess CLOSED READY (Environment)
- #1021 F7 ServerConfig OPEN BLOCKED - config.ts ServerConfig stateDir etc

1 dep OPEN => BLOCKED per issue rules.

## Declarations in scope 1-457
- CATALOG_TTL_MS 60000
- REQUEST_TIMEOUT Duration.seconds 15
- Comment The gateway queues a lease request for up to five minutes when every device is busy.
- OPEN_TIMEOUT Duration.minutes 7
- COMMAND_TIMEOUT Duration.minutes 2
- Comment Renewal keeps a watched but idle device. It sends no ttlMs: Simlock then keeps lease's own length, while one above gateway's lease.maxTtlMs is refused rather than shortened.
- RENEW_INTERVAL Duration.minutes 2
- STREAM_PATH /^\/vendor\/serve-sim\/helper\/([^/]+)\/stream\.avcc$/
- INPUT_PATH /vendor/serve-sim/helper/ws
- Catalog Schema Struct platforms Array Struct platform String modelRuntimes Record String Array String modelClasses optional Record String String modelWorkers optional Record String Array String
- decodeCatalog decodeUnknownEffect Catalog
- decodeSessionRecord decodeUnknownEffect fromJsonString Struct leaseId String
- CliFailure Struct error Struct message String hint optional String logPath optional String details optional Unknown comment An open bag; line holds daemon's raw response when agent-device could not parse it.
- responseLine details unknown typeof details object && details !== null && line in details && typeof details.line string ? details.line : undefined
- decodeCliFailure decodeUnknownOption fromJsonString CliFailure
- describeCliFailure error Type message hint line ? The daemon answered: ${truncate line 300} : undefined logPath ? Log: ${logPath} : undefined filter undefined join space
- Lease interface leaseId string platform DevicePlatform name string version string session string dir string configPath string installDirectory string token string comment The token lease was opened with; ending it must not depend on reading secret again.
- catalogId platform DevicePlatform model string => `simlock:${platform}:${model}`
- parseCatalogId id string => match /^simlock:(ios|android):(.+)$/ exec id ? {platform match[1] as DevicePlatform model match[2]!} : null
- platformVersion platform DevicePlatform runtime string|undefined => `${platform===ios ? iOS : Android}${runtime ? ` ${runtime}` : ""}`
- AGENT_DEVICE_PATH /v1/agent-device
- sameOrigin left string right string try new URL left origin === new URL right origin catch false
- Doc The gateway and token this machine's agent-device uses, from agent-device's own remote-daemon variables, which Simlock tells its clients to set. Null unless they point at a Simlock gateway.
- machineSimlockToken environment NodeJS.ProcessEnv => base environment.AGENT_DEVICE_DAEMON_BASE_URL trim replace /+$ "" agentToken environment.AGENT_DEVICE_DAEMON_AUTH_TOKEN trim if !base?.endsWith AGENT_DEVICE_PATH || !agentToken return null gatewayUrl base.slice 0 -AGENT_DEVICE_PATH.length return URL.canParse gatewayUrl ? {gatewayUrl agentToken} : null
- Doc The saved token, else this machine's agent-device token; each only for gateway it belongs to, so URL being edited never receives either. A saved secret reference that cannot be read fails instead of falling back to machine's token.
- resolveSimlockToken Effect.fn SimlockDeviceHost.resolveToken secrets SecretResolver Service gatewayUrl string saved gatewayUrl string agentToken SettingsSecretValue | undefined environment NodeJS.ProcessEnv if saved?.agentToken && sameOrigin saved.gatewayUrl gatewayUrl return {agentToken yield* requireSettingsSecret secrets saved.agentToken source settings as const} machine machineSimlockToken environment return machine && sameOrigin machine.gatewayUrl gatewayUrl ? {agentToken machine.agentToken source env as const} : null
- Doc What went wrong talking to a gateway, without gateway's own text.
- describeGatewayFailure cause unknown gatewayUrl string tokenOwner string => if Cause.isTimeoutError cause return Could not reach the Simlock gateway at ${gatewayUrl}. if !HttpClientError.isHttpClientError cause return The Simlock gateway at ${gatewayUrl} sent an answer T3 could not read. if cause.reason._tag StatusCodeError status cause.reason.response.status return status 401 || 403 ? The Simlock gateway refused the agent token for ${tokenOwner}. : The Simlock gateway at ${gatewayUrl} answered HTTP ${status}. return cause.reason._tag TransportError ? Could not reach the Simlock gateway at ${gatewayUrl}. : The Simlock gateway at ${gatewayUrl} sent an answer T3 could not read.
- decodeIdentity decodeUnknownEffect Struct name String role String
- Doc Who the gateway says a token is, via GET /v1/identity.
- simlockIdentity Effect.fn SimlockDeviceHost.identity gatewayUrl string agentToken string => http HttpClient.HttpClient return http execute get ${gatewayUrl.replace /\/$/ ""}/v1/identity pipe bearerToken agentToken pipe flatMap filterStatusOk flatMap response.json flatMap decodeIdentity scoped timeout REQUEST_TIMEOUT
- Doc T3's own agent-device CLI, installed on first use.
- AgentDeviceCli Effect {nodePath string entryPath string} DeviceHostError | NodeRuntimeUnavailableError
- make Effect.fn SimlockDeviceHost.make config SimlockDeviceHostConfig agentDeviceCli AgentDeviceCli => http HttpClient FileSystem Path runner ProcessRunner ServerConfig ServerConfig services context FileSystem Path environment HostProcess.Environment secrets SecretResolver hostId config.id gateway config.gatewayUrl replace /\/$/ "" agentDeviceUrl ${gateway}/v1/agent-device hostDir path.join server.stateDir device simlock hostId leases Map leaseId Lease starting 0 Bumped by every stop so an open that finishes after one returns its lease instead of keeping it. stops 0 slotLock Semaphore.make 1 keepAlive FiberMap.make catalog at devices at number devices ReadonlyArray HostDevice | null = null platforms ReadonlyArray DevicePlatformAvailability = [] ready DeviceHostReady | null = null cli nodePath entryPath | null = null unavailable reason string cause? => DeviceHostUnavailableError hostId hostLabel config.label reason cause, currentToken resolveSimlockToken secrets config.gatewayUrl config environment mapError error => unavailable error.message cause flatMap token ? succeed token.agentToken : fail unavailable Add an agent token for ${label} in Settings., request agentToken string method GET|POST|DELETE route string body? Record string unknown => http execute method GET ? get ${gateway}${route} : POST ? post ${gateway}${route} bodyJsonUnsafe body ?? {} : delete ${gateway}${route} pipe bearerToken agentToken pipe flatMap filterStatusOk flatMap json scoped timeout REQUEST_TIMEOUT, agentEnvironment NodeJS.ProcessEnv fromEntries entries ...environment ELECTRON_RUN_AS_NODE 1 AGENT_DEVICE_NO_UPDATE_NOTIFIER 1 NO_COLOR 1 FORCE_COLOR 0 filter name !/^AGENT_DEVICE_(DAEMON_BASE_URL|DAEMON_AUTH_TOKEN|CONFIG|STATE_DIR|SESSION)$/ test name

Up to 1-457 includes initial make setup, catalog fetch, platform mapping, etc remainder beyond 457 includes openLease, release, renewLoop etc not in scope for this part.

## Tests
SimlockDeviceHost.test.ts: port every case – tests for catalogId, parseCatalogId, platformVersion, sameOrigin, machineSimlockToken, resolveSimlockToken, describeGatewayFailure, simlockIdentity, etc.

## Rust plan when unblocked
File rust/crates/ortresd/src/device/simlock_device_host/mod.rs:
- This TS file is split into parts, part 1 mod.rs holds shared types and mod lines – use what part 1 defines
- Need constants CATALOG_TTL_MS 60000, REQUEST_TIMEOUT 15 secs, OPEN_TIMEOUT 7 mins comment gateway queues lease request for up to five minutes when every device is busy, COMMAND_TIMEOUT 2 mins, RENEW_INTERVAL 2 mins comment Renewal keeps a watched but idle device..., STREAM_PATH regex ^/vendor/serve-sim/helper/([^/]+)/stream\.avcc$, INPUT_PATH /vendor/serve-sim/helper/ws, Catalog struct platforms Vec platform modelRuntimes Record String Vec String modelClasses optional Record String String modelWorkers optional Record String Vec String, decodeCatalog, decodeSessionRecord fromJsonString leaseId, CliFailure struct error message hint logPath details Unknown comment open bag line holds daemon's raw response, responseLine details unknown typeof details object && line in details && string ? line : undefined, decodeCliFailure fromJsonString CliFailure, describeCliFailure error.message hint line ? The daemon answered: ${truncate line 300} : undefined logPath ? Log: ${logPath} : undefined filter undefined join space, Lease struct leaseId platform name version session dir configPath installDirectory token comment token lease was opened with; ending it must not depend on reading secret again, catalogId platform model => simlock:platform:model, parseCatalogId id => regex ^simlock:(ios|android):(.+)$ match, platformVersion platform runtime => iOS/Android + runtime, AGENT_DEVICE_PATH /v1/agent-device, sameOrigin left right try URL origin === origin catch false, machineSimlockToken env AGENT_DEVICE_DAEMON_BASE_URL trim replace /+$ AGENT_DEVICE_DAEMON_AUTH_TOKEN trim if !base endsWith AGENT_DEVICE_PATH || !agentToken null gatewayUrl base slice -AGENT_DEVICE_PATH.length URL.canParse gatewayUrl ? {gatewayUrl agentToken} : null, resolveSimlockToken Effect.fn secrets gatewayUrl saved gatewayUrl agentToken SettingsSecretValue env if saved agentToken && sameOrigin saved.gatewayUrl gatewayUrl return agentToken requireSettingsSecret source settings, machine machineSimlockToken env return machine && sameOrigin machine.gatewayUrl gatewayUrl ? agentToken machine agentToken source env : null, describeGatewayFailure cause gatewayUrl tokenOwner => Could not reach..., The Simlock gateway at ... sent answer T3 could not read., refused agent token for owner, answered HTTP status, TransportError vs other, decodeIdentity name role, simlockIdentity gatewayUrl agentToken http execute get gatewayUrl replace /$/ + /v1/identity pipe bearerToken filterStatusOk json decodeIdentity scoped timeout REQUEST_TIMEOUT, AgentDeviceCli etc make fn etc up to 457.

- Dependencies: ServerConfig stateDir (needs #1021), HostProcess Environment (CLOSED), SecretResolver (CLOSED), DeviceHost (CLOSED), etc

## Files allowed
- rust/crates/ortresd/src/device/simlock_device_host/mod.rs and mod line only after #1021 merged

## Self-check for BLOCKED doc
- Note blocked by #1021 ServerConfig
- Only docs file created, no Rust file, respecting BLOCKED rule
- Strings exact: /v1/agent-device, Could not reach the Simlock gateway at ${gatewayUrl}., The Simlock gateway at ... sent an answer T3 could not read., etc exact

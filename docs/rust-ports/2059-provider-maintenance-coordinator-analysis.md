# 2059 X428 providerMaintenanceCommandCoordinator analysis (refs #2059)

## Status
- #1946 X791 KeyedLock CLOSED READY (KeyedLock)

READY unblocked.

## Declarations in scope 120 lines provider/providerMaintenanceCommandCoordinator.ts
- ProviderMaintenanceCommandCoordinatorShape withCommandLock targetKey lockKey onQueued? () => Effect void never run () => Effect void
- MachineLockError TaggedError MachineLockError held boolean cause Defect message Machine lock is held by another process. etc
- lockDirectory () => path.join tmpdir t3code-provider-updates
- machineLockFile lockKey string => path.join lockDirectory createHash sha256 update lockKey digest hex slice 0 32
- withMachineLock lockKey string run () => Effect void Effect.acquireRelease tryPromise mkdir lockDirectory recursive realpath lockDirectory false stale 60_000 update 10_000 onCompromised () => {} catch cause => if MachineLockError.isMachineLockError cause && cause.held => retry while held schedule spaced 1 second else catch logWarning Could not lock provider update across servers lockKey cause String cause, return scoped acquire andThen run
- makeProviderMaintenanceCommandCoordinator Effect.fn ProviderMaintenanceCommandCoordinator.make input makeAlreadyRunningError targetKey string => E => Effect {runningTargetsRef Ref Set string locks KeyedLock.make} acquireTarget Ref.modify targetKey => if has targetKey [false Set] else [true Set add targetKey] releaseTarget Ref.update Set delete targetKey withCommandLock Effect.fn ProviderMaintenanceCommandCoordinator.withCommandLock targetKey string lockKey string onQueued? () => Effect void never run () => Effect void => gen acquired acquireTarget if !acquired fail makeAlreadyRunningError targetKey return (yield* onQueued ?? Effect.void) andThen locks.withLock lockKey withMachineLock lockKey run ensuring releaseTarget

## Tests
providerMaintenanceCommandCoordinator.test.ts: port every case – test holds the update's lock key against other server processes while it runs: lockKey test:randomUUID, coordinator make, duringUpdate withCommandLock target instance:test lockKey run probe machineLockFile lockKey probe spawns child process trying lock via proper-lockfile lock realpath false, should return blocked while held, then acquired after release.

## Rust plan
- File rust/crates/ortresd/src/provider/provider_maintenance_command_coordinator.rs
- lock_directory () => PathBuf tmpdir join t3code-provider-updates
- machine_lock_file lockKey &str => PathBuf join lockDirectory sha256 hex 0..32
- MachineLockError held bool cause String message Machine lock is held...
- KeyedLock struct inner Arc Mutex HashMap String Arc Mutex, with_lock key String run async Fn -> T => mutex lock_owned run
- ProviderMaintenanceCommandCoordinator running_targets Arc Mutex HashSet String locks KeyedLock with_command_lock target_key lock_key on_queued Option Arc Fn -> Pin Box Future Output () run Fn -> Future Output T makeAlreadyRunningError Fn String -> E => Result T E acquire target check has contains false -> Err already running, on_queued await, locks.with_lock lock_key async mkdir create_dir_all run, release target remove
- mod registrations lib.rs main.rs provider { provider_maintenance_command_coordinator }

## Self-check strings
- t3code-provider-updates exact lockDirectory
- sha256 hex slice 0 32 exact machineLockFile
- Machine lock is held by another process. exact message
- Could not lock provider update across servers exact warning

## Verification
cd rust
cargo fmt --check
cargo clippy --workspace -- -D warnings
cargo test -p ortresd -- provider_maintenance_command_coordinator

## Branch per rules
feat/2059-provider-maintenance-coordinator single issue only

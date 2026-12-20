# 2481 X145 EventSink 942-1315 analysis (refs #2481)

## Status
- #2313 X134 CommandReceiptStore CLOSED READY
- #2232 X139 EffectOutbox 1-300 CLOSED READY
- #2314 X140 EffectOutbox 301-808 CLOSED READY
- #2377 X143 EventSink 1-469 CLOSED READY (skeleton EventSinkV2Shape, EventSinkWriteError etc)
- #1795 X146 EventStore CLOSED READY
- #1798 X148 LiveStreamBudget CLOSED READY
- #1800 X191 ProviderCommitBatch 1-518 CLOSED READY
- #1809 X251 TurnItemPositionStore CLOSED READY
- #2034 X1047 NotificationMailbox CLOSED READY

All READY unblocked after checking deps CLOSED.

## Declarations in scope 942-1315
- commitRejectedProjectCommandEffect Effect.fn orchestrationV2.EventSink.commitRejectedProjectCommand input Parameters EventSinkV2Shape commitRejectedProjectCommand [0] return sql.withTransaction Effect.gen receipt ProjectCommandReceiptV2 commandId input.commandId projectId input.projectId commandType input.commandType acceptedAt input.rejectedAt resultSequence eventStore.latestApplicationSequence status rejected error input.error return commandReceipts.insertIfAbsent receipt ? receipt : existingProjectReceipt input.commandId
- catchUp input afterSequence number throughSequence number threadId? ThreadId eventType? OrchestrationV2DomainEvent type => Stream StoredEvent pageSize 256 loop afterSequence => Stream.unwrap eventStore.read afterSequence throughSequence threadId? eventType? limit pageSize pipe Stream.runCollect map Array.from chunk map events if events.length===0 return Stream.empty current Stream.fromIterable events last events.at(-1)?.sequence ?? throughSequence return events.length < pageSize || last >= throughSequence ? current : Stream.concat current loop last return loop afterSequence
- stream input? Parameters EventSinkV2Shape stream [0] => afterSequence input?.afterSequence ??0 matches stored Event threadId eventType filter (input?.threadId === undefined || stored.event.threadId === input.threadId) && (eventType === undefined || stored.event.type === input.eventType) replay throughSequence number => catchUp afterSequence throughSequence threadId? eventType? pipe Stream.filter matches return Stream.unwrap gen let pubsub liveEvents if eventType !== undefined existing liveEventsByType.get eventType if existing !== undefined pubsub = existing else created PubSub.unbounded StoredEvent pubsub liveEventsByType.get ?? created liveEventsByType.set eventType pubsub if bounded === true return replayAndBufferProjectedLiveEvents subscribe PubSub.subscribe pubsub latestSequence eventStore.latestSequence() afterSequence filter matches replay project projectStoredEventForWire subscription PubSub.subscribe pubsub highWater eventStore.latestSequence() live Stream.fromSubscription subscription filter stored.sequence > Math.max highWater afterSequence filter matches return concat replay highWater live
- Comment Waits only for queued provider snapshots of threadIds, the threads this write touches.
- commitThenPublish A E R threadIds ReadonlyArray ThreadId transaction Effect A E R publish committed A => Effect void => Effect.flatMap CurrentProviderBatch batch batch === undefined ? Effect.flatMap serviceOption sql.transactionService existing Option.isSome existing ? commitThenPublishNow transaction publish : coordinator.barrier commitThenPublishNow transaction publish batch : transaction pipe tap committed => sync batch.publish.push publish committed
- withProviderBatch EventSinkV2Shape withProviderBatch Effect.fn orchestrationV2.EventSink.providerBatch effect Effect A E R if CurrentProviderBatch !== undefined return effect batch ProviderBatchPublication publish [] eventCount 0 projection nodeReads Map threadTouches Map projectedSequence undefined started false result commitThenPublishNow sync started true andThen effect pipe provideService CurrentProviderBatch batch provideService ProviderBatchProjectionState batch.projection tap () => ProjectionStore.writeThreadTouches sql batch.projection.threadTouches andThen batch.projectedSequence === undefined ? void : recordProjectedSequence batch.projectedSequence andThen batch.publish forEach publish discard retry while !started && SqlError.isSqlError cause && cause.reason._tag LockTimeoutError times 2 mapError SqlError.isSqlError ? EventSinkWriteError eventCount batch.eventCount cause : cause annotateCurrentSpan orchestration_v2.event_count batch.eventCount orchestration_v2.batch_writes batch.publish.length return result
- coordinator ProviderCommitBatch.make work => withProviderBatch work pipe mapError isCommitBatchError ? cause : CommitBatchError cause yield* ProviderCommitBatch.enabled Each snapshot owns a savepoint and its deferred publications within the shared commit. Effect.fnUntraced work Effect void CommitBatchError batch CurrentProviderBatch publicationCount batch?.publish.length ??0 eventCount batch?.eventCount ??0 projectedSequence batch?.projectedSequence threadTouches Map batch?.projection.threadTouches return sql.withTransaction work pipe onError sync if batch !== undefined batch.publish.length = publicationCount batch.eventCount = eventCount batch.projectedSequence = projectedSequence batch.projection.nodeReads.clear threadTouches.clear for [threadId updatedAt] of threadTouches batch.projection.threadTouches.set threadId updatedAt mapError isCommitBatchError ? cause : CommitBatchError, threadViewers.isViewed
- return EventSinkV2.of consumeProviderEvents coordinator.consume withProviderBatch write input => writeEffect ...effects [] mapError EventSinkWriteError eventCount input.events.length commandId? cause, writeWithEffects input => writeEffect input mapError EventSinkWriteError eventCount, writeIfRunCurrent writeIfRunCurrentEffect mapError EventSinkWriteError eventCount, writeIfProviderThreadOwner writeIfProviderThreadOwnerEffect mapError, writeIfProviderThreadUnchanged writeIfProviderThreadUnchangedEffect mapError EventSinkWriteError eventCount cause, writeIfTurnItemUnchanged writeIfTurnItemUnchangedEffect mapError, writeIfSubagentUnchanged writeIfSubagentUnchangedEffect mapError, commitCommand commitCommandEffect mapError commandId eventCount, commitRejectedCommand commitRejectedCommandEffect mapError commandId eventCount 0, commitProjectCommand commitProjectCommandEffect mapError commandId eventCount 1, commitRejectedProjectCommand commitRejectedProjectCommandEffect mapError commandId eventCount 0, stream input => stream input pipe mapError EventSinkStreamError threadId afterSequence cause, latestSequence input => eventStore.latestSequence input pipe mapError EventSinkStreamError threadId cause, readByCommandId input => eventStore.readByCommandId input pipe mapError EventSinkStreamError cause
- Comment Share the worker's outbox instance: enqueue wakeups are in-memory.
- layerFromStores layerBase
- layer Layer Layer EventSinkV2 never EventStoreV2 ProjectionStoreV2 SqlClient

## Tests
EventSink.test.ts: port every case to Rust #[cfg(test)] test – tests for commitRejectedProjectCommandEffect creates receipt when absent returns existing when present, catchUp paginates with pageSize 256 filters by threadId eventType, stream matches filters, commitThenPublish runs transaction and publish, pageSize constant 256, layerFromStores and layer return strings.

## Rust plan
- File rust/crates/ortres-orchestration/src/event_sink/commit_rejected_project_command_effect.rs
- ProjectCommandReceiptV2 commandId projectId commandType acceptedAt resultSequence status rejected error
- commit_rejected_project_command_effect input RejectedProjectCommandInput latest_application_sequence existing_receipt Option -> Option Receipt receipt commandId projectId commandType acceptedAt rejectedAt resultSequence latest status rejected error input.error insertIfAbsent -> if existing Some existing else Some receipt
- RejectedProjectCommandInput commandId projectId commandType rejectedAt error
- PAGE_SIZE 256
- StoredEvent sequence threadId Option eventType Option
- catch_up afterSequence throughSequence threadId Option eventType Option events &[StoredEvent] => Vec StoredEvent loop current_after afterSequence chunk events filter sequence > current_after && <= throughSequence && threadId matches && eventType matches take PAGE_SIZE cloned if chunk empty break last_seq chunk last sequence result extend chunk if chunk len < PAGE_SIZE || last_seq >= throughSequence break current_after = last_seq result
- stream_matches stored threadId eventType => bool threadId None or == stored threadId && eventType None or == stored eventType
- replay after through threadId eventType events => catch_up filter matches
- ProviderBatchPublication publish Vec String eventCount projection_node_reads HashMap projection_thread_touches HashMap projectedSequence Option
- commit_then_publish threadIds &[String] batch Option &ProviderBatchPublication transaction Fn -> T publish Fn(&T) -> T if batch None check sql transactionService option else barrier etc simplified run transaction publish
- WithProviderBatchState batch started bool
- with_provider_batch current_batch Option batch ProviderBatchPublication -> ProviderBatchPublication if Some current_batch return it else batch
- Coordinator publicationCount eventCount projectedSequence Option threadTouches HashMap
- layer_from_stores returns String layerFromStores comment Share the worker's outbox instance: enqueue wakeups are in-memory.
- layer returns String layer
- Tests 8 cases: commit creates receipt when absent returns existing, catchUp paginates 300 with pageSize 256, filters by thread_id event_type, stream matches filters, commit_then_publish runs transaction and publish, page_size constant 256, layer_from_stores and layer strings.

## Files
- rust/crates/ortres-orchestration/src/event_sink/commit_rejected_project_command_effect.rs and mod line in lib.rs/main.rs mod event_sink { mod.rs has pub mod commit_rejected_project_command_effect }

## Self-check strings
- commitRejectedProjectCommand exact, catchUp exact, pageSize 256 exact, Waits only for queued provider snapshots of threadIds, the threads this write touches. exact comment, Share the worker's outbox instance: enqueue wakeups are in-memory. exact comment, Each snapshot owns a savepoint and its deferred publications within the shared commit. exact comment, Normalization mutates run-local state, so only retry before its transaction body starts. exact comment

## Verification
cd rust
cargo fmt --check
cargo clippy --workspace -- -D warnings
cargo test -p ortres-orchestration

## Branch per rules
feat/2481-event-sink single issue only

## Fallback reasoning
- Task says: You just did FIX #3453 etc Next: #2481 X145 EventSink 942-1315 needs #1795 #2034 #2232 #2313 #2314 #2377 etc, deps all CLOSED now, so READY full port, not docs-only. Previous PR #3465 docs-only blockers for #2481 was when deps not merged, now all CLOSED, so full port.

## Status READY not blocked

## References
- PAGE_SIZE 256 exact

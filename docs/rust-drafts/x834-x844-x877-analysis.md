# X834 #2117 X844 #2118 X877 #2124 light analysis (refs #2117 #2118 #2124)

## Status
- X834 orchestrationV2BoundedSnapshot 50 lines BLOCKED #1968 X835 orchestrationV2DedupedBodies restoreSnapshotBodies
- X844 remote 293 lines BLOCKED #1978 X1089 threadFindBlockTags? Actually threadFindBlockTags seems unrelated but spec says depends on that - may be placeholder, but still blocked
- X877 azureDevOpsIssueJson 301-443 BLOCKED #1984 X876 lines 1-300 shared types

All light analysis.

## X834 orchestrationV2BoundedSnapshot 50 lines

**Decls:** isLocalTimelineRow, omitLocalVisibleTurnItems, restoreLocalVisibleTurnItems, boundedSnapshotProjection

**Behavior:**
- isLocalTimelineRow(projection thread, row): row.visibility===local || row.sourceThreadId === projection.thread.id
- omitLocalVisibleTurnItems projection: omitted=0 loop visibleTurnItems if !isLocal skip, require object identity projection.turnItems[omitted] !== row.item return null (exact entry), omitted++ ; if omitted==0 return null else return {...projection turnItems slice omitted}
- restoreLocalVisibleTurnItems projection: local = visibleTurnItems filter isLocal map item; if length 0 return projection else {...projection turnItems [...local,...turnItems]}
- boundedSnapshotProjection snapshot {projection, turnItemsOmitLocalVisible?}: return restoreSnapshotBodies(snapshot.turnItemsOmitLocalVisible===true ? restoreLocalVisibleTurnItems(projection) : projection) comment Undoes both opt-in compactions; bodies carry their own markers so they need no flag. Import restoreSnapshotBodies from orchestrationV2DedupedBodies (#1968).

**Tests:** orchestrationV2BoundedSnapshot.test.ts port every case

**Rust:** orchestration_v2_bounded_snapshot.rs functions is_local_timeline_row, omit_local_visible_turn_items returns Option, restore, bounded_snapshot_projection with bool flag.

## X844 remote.ts 293 lines

**Decls:** PAIRING_TOKEN_PARAM token, PAIRING_SERVER_KEY_PARAM pk, HOSTED_PAIRING_HOST_PARAM host, HOSTED_PAIRING_LABEL_PARAM label, PAIRING_APP_LINK_PARAM pairingUrl, APP_LINK_PROTOCOL /^(?:ortres|t3code)(?:-[a-z]+)?:$/, PAIRING_LINK_SCHEME t3code comment Mobile builds before rename only open t3code:// links so pairing links keep scheme until builds gone, SUPPORTED_REMOTE_BACKEND_PROTOCOLS Set http: https: ws: wss:, readHashParams url=> URLSearchParams hash slice #, RemoteBackendUrlMissingError message Enter a backend URL., RemotePairingUrlInvalidError cause protocol optional message Pairing URL is invalid., RemoteBackendUrlInvalidError source direct-host|hosted-pairing-host cause protocol message Backend URL is invalid., RemotePairingTokenMissingError host message Pairing URL is missing its token., RemotePairingCodeMissingError host message Enter a pairing code., RemotePairingTargetError union 5 errors, hasSupportedRemoteBackendProtocol url.protocol set has, normalizeRemoteBaseUrl rawValue source: trimmed if !trimmed throw RemoteBackendUrlMissingError, withoutLeadingSlashes trimmed.replace /^\/+/ /, normalizedInput /^[a-zA-Z][a-zA-Z\d+-]*:\/\// test ? withoutLeadingSlashes : https://withoutLeadingSlashes, try URL catch throw RemoteBackendUrlInvalidError source cause, if !hasSupported throw with protocol, pathname / search "" hash "" return url, toHttpBaseUrl url => new URL toString if ws:->http: wss:->https: pathname / search hash "" toString, toWsBaseUrl http->ws https->wss similar, ResolvedRemotePairingTarget credential httpBaseUrl wsBaseUrl serverIdentityKey optional comment E2EE identity key pinned by pairing link, HostedPairingRequest host token label, getPairingTokenFromUrl url => hashToken readHashParams get token trim ?? "" if len>0 return else searchParams get token trim len>0 ? token:null, stripPairingTokenFromUrl new URL hashParams delete token hash toString delete searchParams token return, setPairingTokenOnUrl delete search token hash = new URLSearchParams [[token,credential]] toString return, getPairingServerKeyFromUrl private similar hash then search, setPairingServerKeyOnUrl delete search token hash set key, readHostedPairingRequest url host searchParams host trim token from getPairingToken label host token label, if !host||!token null else host token label, buildPairingAppLink pairingUrl => `${PAIRING_LINK_SCHEME}://pair?` + URLSearchParams pairingUrl, readPairingAppLink value parseUrl null? null, APP_LINK_PROTOCOL test protocol host pair check pathname "" or / else searchParams pairingUrl trim || null, resolveRemotePairingTarget input pairingUrl host pairingCode: pairingUrl trim if len>0 try URL catch throw PairingUrlInvalid cause, if !hasSupported throw with protocol, hostedPairingRequest = readHostedPairingRequest url if exists => hostedBackendUrl normalizeRemoteBaseUrl host hosted-pairing-host => credential token httpBaseUrl toHttp ws toWs serverIdentityKey getPairingServerKey? else direct pairing: credential = getPairingToken ?? "" if !credential throw RemotePairingTokenMissing host url.host return credential httpBaseUrl toHttp ws toWs serverIdentityKey?, else host trim pairingCode trim if !host throw BackendUrlMissing, normalizedHost normalize direct-host, if !pairingCode throw PairingCodeMissing host normalizedHost.host return credential pairingCode http ws.

**Tests:** remote.test.ts many cases.

**Rust:** remote.rs constants exact, errors TaggedError mapping, functions normalize etc.

**Blocked #1978** (maybe transitive but spec says)

## X877 azureDevOpsIssueJson.ts 301-443

**Decls lines 301-443:** toReactions content decodeCommentsJson comment FieldChange Update decodeUpdatesPage decodeUpdateEntry decodeIdentityValue identityLogin decoded decodeUpdatesJson update fields changedDate createdAt events add state was now title tags before after assigned before after pullRequestNumberOf match

**Behavior 301-443:**
- toReactions raw Comment reactions: flatMap reaction type lower CONTENT_BY_REACTION content undefined or count <=0 [] else {content count reaction.count actors [] comment Azure counts reactions and says whether reader is among them but names nobody viewersHasReacted isCurrentUserEngaged ?? false}
- decodeCommentsJson raw string Result map decodeCommentsPage => comments flatMap entry decodeCommentEntry failure or isDeleted true [] else {id String id author toActor createdBy body text ?? "" createdAt createdDate url null reactions toReactions reactions} nextCursor trimmed continuationToken
- FieldChange oldValue Unknown newValue Unknown, Update id Int revisedDate String revisedBy optional NullOr Identity fields optional NullOr Record String FieldChange, decodeUpdatesPage decodeJsonResult struct value optional NullOr Array Unknown, decodeUpdateEntry decodeUnknownExit Update, decodeIdentityValue decodeUnknownExit IdentityValue, identityLogin value Unknown decodeIdentityValue success? toActor login ?? null else null
- decodeUpdatesJson raw closed ClosedStates Result map decodeUpdatesPage => count length value length events flatMap entry decodeUpdateEntry failure or id==1 [] (first revision skip), id revisedBy revisedDate fields ?? {}, changedDate fields System.ChangedDate newValue string ? changedDate: revisedDate createdAt, events [], add kind detail pushes {id update-${id}-${events.length} kind actor toActor revisedBy createdAt detail}, state fields System.State old string new string => was toIssueState old closed now toIssueState new closed add was.category==now.category? state-changed : now.category closed? closed : reopened detail now.name, title fields System.Title old/new string => add renamed trimmed newValue, tags System.Tags before toLabels old string? after toLabels new string? loop before not in after => unlabeled tag.name after not before => labeled, assigned System.AssignedTo before identityLogin oldValue after identityLogin newValue if != and not null add unassigned/assigned detail login
- pullRequestNumberOf relation rel ArtifactLink else null match regex /^vstfs:\/\/\/Git\/PullRequestId\/(.+)$/ exec url if null null else number decodeURIComponent match[1] split / at -1 number string test /^[1-9]\d{0,9}$/ => Number else null
Comment: A relation that links a pull request as Azure spells it vstfs:///Git/PullRequestId/{project}/{repo}/{id}

**Deps:** needs #1984 first 300 lines shared types IssueReaction IssueComment FieldChange etc CONTENT_BY_REACTION toActor toLabels toIssueState trimOptional etc

**Rust:** to_reactions.rs file as spec inside folder server_azure_dev_ops_issue_json need to use mod types, exact logic.

**Tests:** no TS test write branch tests

**Verify:** cd rust; cargo fmt --check; clippy workspace -D warnings; cargo test -p ortresd

## Checklist
- [x] Read sources 50/293/143 lines
- [x] Identify blocked #1968 #1978 #1984
- [x] Document exact error messages strings etc for Rust port

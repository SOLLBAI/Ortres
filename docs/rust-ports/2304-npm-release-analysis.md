# 2304 X47 npmRelease analysis (refs #2304)

## Status
BLOCKED:
- #2244 X325 processRunner 1-409 CLOSED READY
- #1953 X803 cliRelease CLOSED READY
- #2120 X847 shell 1-304 CLOSED READY
- #2188 X848 shell 305-604 OPEN BLOCKED
- #2189 X849 shell 605-926 OPEN BLOCKED
- #2190 X850 shell 927-1236 CLOSED READY
- #2191 X851 shell 1237-1390 OPEN BLOCKED

3 deps OPEN => BLOCKED per issue rules.

## Declarations in scope 141 lines apps/server/src/cloud/npmRelease.ts
- Version Schema.String.check isPattern /^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$/
- Manifest Struct version Version t3code optionalKey Unknown
- Comment npm prints a bare version string when the release has no t3code field.
- decodeManifest decodeUnknownOption fromJsonString Union [Manifest, Tuple([Manifest]), Version]
- decodeError decodeUnknownOption fromJsonString Struct error Struct code String
- decodeInput decodeUnknownEffect ServerNpmReleaseInput
- NpmRelease Context.Service ortres/cloud/npmRelease get (input ServerNpmReleaseInput) => Effect ServerNpmRelease | null ServerNpmReleaseError
- toRelease spec string json string: decoded getOrUndefined decodeManifest json, manifest = typeof decoded string ? {version: decoded} : decoded && (version in decoded ? decoded : decoded[0]), if !manifest || (spec !== latest && spec !== nightly && manifest.version !== spec) return Effect.fail ServerNpmReleaseError reason npm returned invalid release metadata., databaseMigration npmReleaseDatabaseMigration manifest, return succeed {version manifest.version ...(databaseMigration === undefined ? {} : {databaseMigration})}
- make Effect.fn NpmRelease.make gen runner ProcessRunner.ProcessRunner http HttpClient.HttpClient lookupPublic Effect.fn NpmRelease.lookupPublic spec string: unreachable ServerNpmReleaseError reason npm is not installed and the public npm registry could not be reached., json = gen response http.get https://registry.npmjs.org/${CLI_RELEASE_NPM_PACKAGE}/${spec} if status 404 return Option.none<string>() if status <200 or >=300 return unreachable return Option.some response.text pipe timeout Duration.seconds 15 mapError => unreachable, return isNone json ? null : toRelease spec json.value
- Comment npm loads whole package history per lookup, so burst of specs must not spawn one each.
- npmPermits Semaphore.make 2
- cache Cache.make capacity 32 timeToLive Duration.minutes 1 lookup Effect.fn NpmRelease.lookup spec string: Without npm there is no configured registry to honor, so use public one. npmPath resolveCommandPath npm if null return lookupPublic spec, output npmPermits withPermits 1 runner.run command npmPath args [view --global --json `${CLI_RELEASE_NPM_PACKAGE}@${spec}` version t3code] timeout Duration.seconds 15 maxOutputBytes 256*1024 pipe tapError logInfo npm release lookup failed tag _tag mapError => ServerNpmReleaseError reason npm could not complete the lookup., if timedOut || stdoutTruncated || stdoutInvalidUtf8 return ServerNpmReleaseError reason npm returned an incomplete response., if code !==0 error getOrUndefined decodeError stdout if error?.error.code === E404 return null logInfo npm release lookup failed exitCode code npmErrorCode error?.error.code return ServerNpmReleaseError reason npm could not read release metadata., return toRelease spec stdout
- return NpmRelease.of get Effect.fn NpmRelease.get input spec = decodeInput input mapError => ServerNpmReleaseError reason Invalid release version or track., return Cache.get cache spec
- layer Layer.effect NpmRelease make pipe Layer.provide [ProcessRunner.layer FetchHttpClient.layer]

## Tests
npmRelease.test.ts: port every case to Rust #[cfg(test)] test

## Rust plan when unblocked
File rust/crates/ortresd/src/cloud/npm_release.rs:
- Version regex ^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$
- Manifest struct version t3code Option Unknown
- decodeManifest fromJsonString Union Manifest Tuple Manifest Version -> Option
- decodeError fromJsonString error code
- decodeInput ServerNpmReleaseInput effect
- NpmRelease service struct get fn(input) -> Result Option ServerNpmRelease Error
- toRelease spec json string -> Result Release Error invalid release metadata
- make async fn runner ProcessRunner http HttpClient lookupPublic spec -> Result Option Release, json handling 404 None <200 >=300 unreachable Error npm is not installed and the public npm registry could not be reached. timeout 15 sec
- npm loads whole package history per lookup burst must not spawn one each -> Semaphore 2 permits
- Cache capacity 32 timeToLive 1 minute lookup fn spec -> Without npm no configured registry so public one, npmPath resolveCommandPath npm if null lookupPublic, output permits withPermits 1 runner.run command npmPath args view --global --json package@spec version t3code timeout 15 sec maxOutputBytes 256*1024 tapError logInfo npm release lookup failed tag _tag mapError npm could not complete the lookup, timedOut stdoutTruncated stdoutInvalidUtf8 -> incomplete response, code !=0 decodeError E404 return null logInfo exitCode npmErrorCode -> could not read release metadata, toRelease spec stdout
- get fn spec decodeInput mapError Invalid release version or track, Cache.get cache spec
- layer effect NpmRelease make provide ProcessRunner.layer FetchHttpClient.layer
- Use CLI_RELEASE_NPM_PACKAGE constant from cliRelease crate, npmReleaseDatabaseMigration function
- Use resolveCommandPath from shell crate (needs #2188 etc)
- Verification cargo fmt --check clippy --workspace -D warnings cargo test -p ortresd

## Files allowed
- rust/crates/ortresd/src/cloud/npm_release.rs and mod line in lib.rs/main.rs only after deps merged

## Self-check for BLOCKED doc
- Note blocked by shell issues #2188/#2189/#2191
- Only docs file created, no Rust file, respecting BLOCKED rule
- Strings exact: npm returned invalid release metadata., npm is not installed and the public npm registry could not be reached., npm could not complete the lookup., npm returned an incomplete response., npm could not read release metadata., Invalid release version or track., npm release lookup failed, https://registry.npmjs.org/${CLI_RELEASE_NPM_PACKAGE}/${spec}, view --global --json version t3code, E404, etc exact

## Verification for docs-only
No cargo commands needed, blocked.

## Branch per rules
feat/2304-npm-release single issue only

# 2022 X4 SkillLibrary analysis (refs #2022)

## Status
- #1944 X794 HostProcess CLOSED READY (Platform)

READY unblocked.

## Declarations in scope 350 lines agentAssets/SkillLibrary.ts
- Comment @effect-diagnostics nodeBuiltinImport:off -- Standalone CLI library: no Effect runtime is involved.
- FRONTMATTER_PATTERN /^---\r?\n([\s\S]*?)\r?\n---(?:\r?\n|$)/
- LIBRARY_DIRECTORY_NAME library
- LIBRARY_SKILLS_DIRECTORY_NAME skills
- SKILL_FILE_NAME SKILL.md
- LibrarySkill interface name string description string|null directory string comment Directory name on disk, used as the link name in a harness.
- SkillSyncOutcome linked ReadonlyArray string unchanged ReadonlyArray string removed ReadonlyArray string skipped ReadonlyArray {name string reason string}
- librarySkillsDirectory baseDirectory string => NodePath.join baseDirectory LIBRARY_DIRECTORY_NAME LIBRARY_SKILLS_DIRECTORY_NAME
- slugOf value string => string trim toLowerCase replace [^a-z0-9._-]+ with - replace ^[-.]+|[-.]+$ with ""
- Comment A library folder name as the scanner reports it: one path segment, used unchanged.
- exactSkillName value string => string name value.trim() if name === "" || name === "." || name === ".." || name.includes "/" || name.includes "\\" throw Error Invalid skill folder name: ${value} return name
- slugifySkillName value string => string slugOf value || skill
- Comment The first candidate that has a readable slug. A name with no Latin letters or digits (CJK, for instance) gets a short hash, so two such skills don't both become `skill`.
- skillSlug candidates ReadonlyArray string => string for candidate of candidates slug slugOf candidate if slug !== "" return slug hash NodeCrypto.createHash sha256 update candidates[0] ?? "" digest hex return `skill-${hash.slice 0 8}`
- parseSkillFrontmatter contents string => {name? string description? string} match FRONTMATTER_PATTERN exec contents.replace /^\uFEFF/ "" if !match return {} parsed unknown try parseYamlDocument match[1] ?? "" catch return {} if parsed null or typeof object or Array return {} fields {name? description?} for key of ["name" "description"] as const value unknown Reflect.get parsed key if typeof value string && value.trim !== "" fields[key]=value return fields
- readFileOrNull path string => Promise string|null try readFile path utf8 catch return null
- readLibrarySkill directory string => Promise LibrarySkill|null contents readFileOrNull join directory SKILL_FILE_NAME if null return null frontmatter parseSkillFrontmatter contents return name NodePath.basename directory description frontmatter.description?.trim() || null directory
- listLibrarySkills baseDirectory string => Promise ReadonlyArray LibrarySkill root librarySkillsDirectory baseDirectory let entries try readdir root withFileTypes true catch return [] skills LibrarySkill[] for entry of entries if !entry.isDirectory continue skill readLibrarySkill join root entry.name if skill !== null skills.push skill return skills.sort left right left.name.localeCompare right.name
- Comment True when path is strictly below root; both should already be real paths.
- isPathInside root string path string => boolean relative NodePath.relative root path return relative !== "" && !relative.startsWith ".." && !NodePath.isAbsolute relative
- importLibrarySkill input baseDirectory string sourceDirectory string name? string|undefined force? boolean Comment Keep the given folder name exactly, as the scanner reports a slug. exactName? boolean => Promise LibrarySkill contents readFileOrNull join sourceDirectory SKILL_FILE_NAME if null throw Error No SKILL_FILE_NAME in sourceDirectory frontmatter parseSkillFrontmatter contents name input.exactName === true ? exactSkillName input.name ?? frontmatter.name ?? NodePath.basename NodePath.resolve sourceDirectory : skillSlug [...(input.name===undefined?[]:[input.name]) ...(frontmatter.name===undefined?[]:[frontmatter.name]) NodePath.basename NodePath.resolve sourceDirectory] destination join librarySkillsDirectory baseDirectory name if !(force===true) existing readFileOrNull join destination SKILL_FILE_NAME if existing !== null throw Error Skill ${name} already exists. Replace it or remove it first. Comment Copy beside the skills folder, then swap in, so a failed import leaves nothing behind and a forced import from the destination itself still has its source while copying. staging join dirname librarySkillsDirectory baseDirectory `.import-${randomUUID}` try The library owns real files rather than links into a checkout that may move, but a link must never pull in a file from outside the skill or send the copy around a cycle. sourceRoot realpath sourceDirectory catch resolve sourceDirectory copySkillTree sourceDirectory staging {sourceRoot directoriesOnPath Set} rm destination recursive force true mkdir dirname destination recursive true rename staging destination finally rm staging recursive force true return {name description frontmatter.description?.trim() || null directory destination}
- removeLibrarySkill input baseDirectory string name string Comment Match the folder name exactly, as the scanner reports a slug. exactName? boolean => Promise boolean directory join librarySkillsDirectory baseDirectory input.exactName===true ? exactSkillName name : slugifySkillName name skill readLibrarySkill directory if null return false rm directory recursive force true return true
- Comment A link this sync made: one resolving into the library, or one into a library/skills folder that has since moved, so a dangling link from an old location is still cleaned up.
- pointsIntoLibrary linkPath string libraryReal string => Promise boolean target readlink linkPath catch null if null return false resolved resolve dirname linkPath target real realpath resolved catch null if real !== null && isPathInside libraryReal real return true parent dirname resolved return basename parent === LIBRARY_SKILLS_DIRECTORY_NAME && basename dirname parent === LIBRARY_DIRECTORY_NAME
- Comment Copies a skill as real files, treating each entry on its own. A link is only read when it points inside the skill, and a directory already on the current path is not entered again, so neither an outside file nor a self-referencing link reaches the library.
- copySkillTree source string destination string state {sourceRoot string directoriesOnPath Set string} => Promise void stats lstat source if isSymbolicLink resolved realpath source catch null if resolved null || (resolved !== sourceRoot && !isPathInside sourceRoot resolved) return copySkillTree resolved destination state return if isDirectory real realpath source catch source if directoriesOnPath has real return directoriesOnPath.add real try mkdir destination recursive true for entry of readdir source copySkillTree join source entry join destination entry state finally directoriesOnPath.delete real return if isFile copyFile source destination
- linkTargetsSource linkPath string sourceDirectory string => Promise boolean try target readlink linkPath resolved resolve dirname linkPath target [linkReal sourceReal] Promise.all realpath resolved catch resolved realpath sourceDirectory catch sourceDirectory return linkReal === sourceReal catch false
- Comment Links every library skill into a harness skills directory. Only entries this library owns are replaced or removed; a real skill the person installed by hand is left untouched.
- syncSkillsToDirectory input baseDirectory string targetDirectory string => Promise SkillSyncOutcome libraryDirectory librarySkillsDirectory baseDirectory mkdir targetDirectory recursive true libraryReal realpath libraryDirectory catch libraryDirectory skills listLibrarySkills baseDirectory linked string[] unchanged string[] removed string[] skipped Array {name string reason string} for skill of skills target join targetDirectory skill.name let stats try lstat target catch stats null if stats null symlink skill.directory target Platform.defaultValue() === win32 ? junction : dir linked.push skill.name continue if !stats.isSymbolicLink skipped.push {name skill.name reason a real directory already exists} continue if linkTargetsSource target skill.directory unchanged.push skill.name continue if !pointsIntoLibrary target libraryReal skipped.push {name skill.name reason a link to another directory already exists} continue rm target force true symlink skill.directory target Platform.defaultValue() === win32 ? junction : dir linked.push skill.name let targetEntries try readdir targetDirectory withFileTypes true catch targetEntries [] libraryNames Set skills.map skill name for entry of targetEntries if libraryNames has entry.name continue target join targetDirectory entry.name let stats try lstat target catch continue if !stats.isSymbolicLink continue if !pointsIntoLibrary target libraryReal continue rm target force true removed.push entry.name return {linked unchanged removed skipped}

## Tests
SkillLibrary.test.ts: port every case – tests for librarySkillsDirectory, slugifySkillName, exactSkillName, skillSlug, parseSkillFrontmatter, isPathInside, listLibrarySkills, importLibrarySkill, removeLibrarySkill, syncSkillsToDirectory etc.

## Rust plan
- File rust/crates/ortresd/src/agent_assets/skill_library.rs
- LIBRARY_DIRECTORY_NAME library, LIBRARY_SKILLS_DIRECTORY_NAME skills, SKILL_FILE_NAME SKILL.md
- LibrarySkill name description Option directory, SkillSyncOutcome linked unchanged removed skipped Vec SkippedSkill name reason
- library_skills_directory base_directory &str => PathBuf join LIBRARY LIBRARY_SKILLS
- slug_of value &str => String trim toLowerCase replace [^a-z0-9._-]+ with - replace ^[-.]+|[-.]+$ with "" (collapse consecutive -)
- exact_skill_name value &str => Result String Error if empty . .. contains / or \ throw Error Invalid skill folder name: value
- slugify_skill_name value &str => String slug_of value || skill
- Comment The first candidate that has a readable slug. A name with no Latin letters or digits (CJK, for instance) gets a short hash, so two such skills don't both become `skill`.
- skill_slug candidates &[String] => String for candidate slug slug_of if !empty return slug hash sha256 update candidates[0] ?? "" digest hex skill-{hash 0 8}
- parse_skill_frontmatter contents &str => Frontmatter name Option description Option match FRONTMATTER_PATTERN exec contents.replace BOM \uFEFF if !match return {} parsed unknown try parseYamlDocument match[1] ?? "" catch {} if null or object or Array return {} fields name description for key name description value Reflect.get parsed key typeof string && trim != "" fields[key]=value return fields (simplified via line parsing)
- read_file_or_null path &str => Option String read_to_string ok
- read_library_skill directory &str => Option LibrarySkill contents read_file_or_null join directory SKILL_FILE_NAME if None return None frontmatter parse contents name basename directory description frontmatter.description trim || None directory
- list_library_skills base_directory &str => Vec LibrarySkill root library_skills_directory base entries read_dir root withFileTypes true catch return [] skills Vec for entry if !is_dir continue skill read_library_skill join root entry.name if Some push return sorted name localeCompare (Rust sort by name)
- Comment True when path is strictly below root; both should already be real paths.
- is_path_inside root &str path &str => bool relative strip_prefix root relative != "" && !startsWith .. && !isAbsolute relative
- import_library_skill input ImportInput base_directory source_directory name Option force Option exact_name Option bool => Result LibrarySkill contents read_file_or_null join sourceDirectory SKILL_FILE_NAME if None Error No SKILL_FILE_NAME in sourceDirectory frontmatter parse contents name exactName true ? exact_skill_name input.name ?? frontmatter.name ?? basename resolve sourceDirectory : skill_slug [...input.name frontmatter.name basename resolve sourceDirectory] destination join library_skills_directory baseDirectory name if !(force true) existing read_file_or_null join destination SKILL_FILE_NAME if Some Error Skill {name} already exists. Replace it or remove it first. Comment Copy beside the skills folder, then swap in, so a failed import leaves nothing behind and a forced import from the destination itself still has its source while copying. staging join dirname library_skills_directory baseDirectory .import-{uuid} try The library owns real files rather than links into a checkout that may move, but a link must never pull in a file from outside the skill or send the copy around a cycle. sourceRoot realpath sourceDirectory catch resolve sourceDirectory copy_skill_tree sourceDirectory staging {sourceRoot directoriesOnPath Set} rm destination recursive force mkdir dirname destination recursive rename staging destination finally rm staging recursive force return {name description frontmatter.description trim || null directory destination}
- remove_library_skill base_directory name exact_name Option bool => Result bool directory join library_skills_directory baseDirectory exactName true ? exact_skill_name name : slugify_skill_name name skill read_library_skill directory if None false rm directory recursive force true true
- Comment A link this sync made: one resolving into the library, or one into a library/skills folder that has since moved, so a dangling link from an old location is still cleaned up.
- points_into_library linkPath &str libraryReal &str => bool target readlink linkPath catch None if None false resolved resolve dirname linkPath target real realpath resolved catch None if real Some && is_path_inside libraryReal real true parent dirname resolved basename parent == LIBRARY_SKILLS_DIRECTORY_NAME && basename dirname parent == LIBRARY_DIRECTORY_NAME
- Comment Copies a skill as real files, treating each entry on its own. A link is only read when it points inside the skill, and a directory already on the current path is not entered again, so neither an outside file nor a self-referencing link reaches the library.
- copy_skill_tree source &str destination &str state sourceRoot &str directoriesOnPath &mut HashSet String => Result () stats lstat source if isSymbolicLink resolved realpath source catch None if resolved None || (resolved != sourceRoot && !is_path_inside sourceRoot resolved) return copy_skill_tree resolved destination state return if isDirectory real realpath source catch source if directoriesOnPath has real return directoriesOnPath add real try mkdir destination recursive for entry readdir source copy_skill_tree join source entry join destination entry state finally delete real return if isFile copyFile source destination
- link_targets_source linkPath &str sourceDirectory &str => bool try target readlink linkPath resolved resolve dirname linkPath target [linkReal sourceReal] Promise.all realpath resolved catch resolved realpath sourceDirectory catch sourceDirectory return linkReal == sourceReal catch false
- Comment Links every library skill into a harness skills directory. Only entries this library owns are replaced or removed; a real skill the person installed by hand is left untouched.
- sync_skills_to_directory base_directory target_directory &str => SkillSyncOutcome libraryDirectory library_skills_directory baseDirectory mkdir targetDirectory recursive libraryReal realpath libraryDirectory catch libraryDirectory skills list_library_skills baseDirectory linked unchanged removed skipped for skill of skills target join targetDirectory skill.name let stats try lstat target catch stats None if None symlink skill.directory target Platform.defaultValue() win32 ? junction : dir linked.push skill.name continue if !stats.isSymbolicLink skipped push {name skill.name reason a real directory already exists} continue if link_targets_source target skill.directory unchanged.push skill.name continue if !points_into_library target libraryReal skipped push {name skill.name reason a link to another directory already exists} continue rm target force symlink skill.directory target Platform.defaultValue() win32 ? junction : dir linked.push skill.name let targetEntries try readdir targetDirectory withFileTypes true catch targetEntries [] libraryNames Set skills.map name for entry of targetEntries if libraryNames has entry.name continue target join targetDirectory entry.name let stats try lstat target catch continue if !stats.isSymbolicLink continue if !pointsIntoLibrary target libraryReal continue rm target force removed.push entry.name return {linked unchanged removed skipped}

## Files
- rust/crates/ortresd/src/agent_assets/skill_library.rs and mod line in lib.rs/main.rs mod agent_assets { skill_library }

## Self-check strings
- library, skills, SKILL.md exact constants
- Invalid skill folder name: ${value} exact error
- No ${SKILL_FILE_NAME} in ${sourceDirectory} exact
- Skill ${name} already exists. Replace it or remove it first. exact
- a real directory already exists exact reason
- a link to another directory already exists exact
- library owns real files rather than links into a checkout that may move, but a link must never pull in a file from outside the skill or send the copy around a cycle. exact comment
- A link this sync made: one resolving into the library, or one into a library/skills folder that has since moved, so a dangling link from an old location is still cleaned up. exact comment
- Copies a skill as real files, treating each entry on its own. A link is only read when it points inside the skill, and a directory already on the current path is not entered again, so neither an outside file nor a self-referencing link reaches the library. exact comment
- Links every library skill into a harness skills directory. Only entries this library owns are replaced or removed; a real skill the person installed by hand is left untouched. exact comment
- Copy beside the skills folder, then swap in, so a failed import leaves nothing behind and a forced import from the destination itself still has its source while copying. exact comment
- The first candidate that has a readable slug. A name with no Latin letters or digits (CJK, for instance) gets a short hash, so two such skills don't both become `skill`. exact comment
- A library folder name as the scanner reports it: one path segment, used unchanged. exact comment
- True when path is strictly below root; both should already be real paths. exact comment
- Match the folder name exactly, as the scanner reports a slug. exact comment for removeLibrarySkill exactName
- Keep the given folder name exactly, as the scanner reports a slug. exact comment for importLibrarySkill exactName

## Verification
cd rust
cargo fmt --check
cargo clippy --workspace -- -D warnings
cargo test -p ortresd

## Branch per rules
feat/2022-skill-library single issue only

## Note on worktree conflict
- Branch feat/2022-skill-library already exists? Check if taken. Current branch is feat/2022-skill-library per git branch --show-current, so not conflict. Previous branches 2310 2311 2321 had conflicts.

## Status READY not blocked docs-only


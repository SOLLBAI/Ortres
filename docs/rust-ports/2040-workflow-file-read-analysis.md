# 2040 X270 workflowFileRead analysis (refs #2040)

## Status
- #1944 X794 HostProcess CLOSED READY

READY unblocked.

## Declarations in scope 139 lines workflowFileRead.ts
- WorkflowFileIdentity dev number ino number
- workflowFilesRoot home string configDir? string => string join configDir?.trim() || join home .claude projects
- readContainedWorkflowFile Effect.fn orchestration.readContainedWorkflowFile input path string extension string byteCap number tail? boolean configDir? string fromOffset? {offset number identity WorkflowFileIdentity|null} => if !isAbsolute path || extname path !== extension return new OrchestrationWorkflowFileError reason invalid-path path input.path home yield* HostProcess.HomeDirectory root tryPromise realpath workflowFilesRoot home configDir catch cause => OrchestrationWorkflowFileError reason root-unavailable path input.path cause Resolve file itself; contained directories can still hold escaping symlinks. resolved tryPromise realpath input.path catch cause => OrchestrationWorkflowFileError reason not-found path input.path cause if resolved !== root && !resolved.startsWith `${root}${sep}` return new OrchestrationWorkflowFileError reason outside-root path resolved if extname resolved !== extension return new OrchestrationWorkflowFileError reason wrong-extension path resolved Inode checks catch leaf swaps, not intermediate directory swaps; the 0700 ~/.claude root restricts those to our uid. read tryPromise async handle open resolved O_RDONLY | O_NONBLOCK ??0 try stat handle.stat() if !isFile return {failure not-regular-file} pathStat lstat resolved if ino !== pathStat.ino || dev !== pathStat.dev return {failure changed-during-read} identity dev ino if fromOffset !== undefined previous fromOffset.identity start previous !== null && previous.dev === identity.dev && previous.ino === identity.ino && fromOffset.offset <= size ? fromOffset.offset :0 buffer alloc min size-start byteCap bytesRead handle.read buffer 0 buffer.length start read subarray 0 bytesRead // Defer partial lines; skip single over-cap lines so cursor can advance. lineEnd read.lastIndexOf 0x0a +1 consumed lineEnd===0 && bytesRead===byteCap ? bytesRead : lineEnd return contents subarray 0 lineEnd toString utf8 truncated size - start > byteCap startOffset start endOffset start+consumed identity, buffer alloc min size byteCap + (tail?1:0) truncated size > buffer.length offset tail ? size - buffer.length :0 bytesRead handle.read buffer 0 buffer.length offset return contents subarray 0 bytesRead toString utf8 truncated startOffset offset endOffset offset+bytesRead identity finally handle.close catch cause => OrchestrationWorkflowFileError reason read-failed path resolved cause if failure in read return new OrchestrationWorkflowFileError reason failure path resolved return path resolved contents read.contents truncated read.truncated startOffset read.startOffset endOffset read.endOffset identity read.identity

## Tests: No TS test, write branch tests from own branches per issue

## Rust plan
- File rust/crates/ortres-orchestration/src/workflow_file_read.rs
- WorkflowFileIdentity dev u64 ino u64
- workflow_files_root home &str config_dir Option &str => PathBuf base config_dir trim filter empty Some dir => PathBuf from dir else PathBuf from home join .claude join projects
- WorkflowFileReadInput path String extension String byte_cap usize tail bool config_dir Option String from_offset Option WorkflowFileReadOffset
- WorkflowFileReadOffset offset u64 identity Option WorkflowFileIdentity
- WorkflowFileErrorReason enum invalid-path root-unavailable not-found outside-root wrong-extension not-regular-file changed-during-read read-failed
- WorkflowFileError reason path cause Option String message reason for path
- WorkflowFileReadResult path String contents String truncated bool start_offset u64 end_offset u64 identity WorkflowFileIdentity
- is_absolute path &str => bool Path is_absolute, node_extname path &str => String file file_name rfind . dot !=0 return file[dot..] else empty
- read_contained_workflow_file async input WorkflowFileReadInput home &str => Result WorkflowFileReadResult WorkflowFileError invalid-path check is_absolute || node_extname != extension => invalid-path root_raw workflow_files_root home config_dir Option canonicalize root_raw map_err root-unavailable path input.path cause resolved canonicalize input.path map_err not-found path input.path cause if resolved != root && !startsWith root sep => outside-root path resolved if node_extname resolved != extension => wrong-extension path resolved open File open resolved map_err read-failed path resolved cause metadata file.metadata map_err read-failed is_file false => not-regular-file pathStat symlink_metadata resolved map_err read-failed dev ino compare != => changed-during-read identity dev ino return read_content file metadata.len input identity resolved_str, read_content async file File size u64 input identity resolved_str from_offset handling start previous identity dev ino match offset <= size ? offset :0 buffer alloc min size-start byte_cap read seek start read bytes_read line_end read.iter rposition 0x0a +1 consumed line_end==0 && bytes_read==byte_cap ? bytes_read : lineEnd contents from_utf8_lossy lineEnd min read slice truncated size-start > byteCap startOffset endOffset identity, buf_len min size byteCap + tail?1:0 truncated size > buf_len offset tail? size-buf_len:0 buffer alloc buf_len bytes_read read seek offset read contents from_utf8_lossy truncated startOffset offset endOffset offset+bytesRead identity
- Tests 6 cases workflow_files_root uses home .claude when config_dir empty trims config_dir, node_extname matches TS behavior .json empty hidden, is_absolute checks, invalid_path rejects relative, wrong-extension rejected, plus existing 6 cases from previous port

## Files
- rust/crates/ortres-orchestration/src/workflow_file_read.rs and mod line in lib.rs

## Self-check strings
- invalid-path exact reason, root-unavailable exact, not-found exact, outside-root exact, wrong-extension exact, not-regular-file exact, changed-during-read exact, read-failed exact
- Workflow file identity dev ino exact
- Defer partial lines; skip single over-cap lines so the cursor can advance. exact comment
- Only the cap signals truncation; a half-written last line does not. exact comment
- Inode checks catch leaf swaps, not intermediate directory swaps; the 0700 ~/.claude root restricts those to our uid. exact comment
- Resolve the file itself; contained directories can still hold escaping symlinks. exact comment

## Verification
cd rust
cargo fmt --check
cargo clippy --workspace -- -D warnings
cargo test -p ortres-orchestration -- workflow_file_read context_handoff_delivery

## Branch per rules
feat/2040-workflow-file-read single issue only

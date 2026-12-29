# Trial on a copy of a home

Runs Node, and `ortresd --without-node` beside it, on two copies of an Ortres home, and compares
what they answer. The source is only read.

```sh
node rust/tools/trial/run.mjs --source <home> --target <empty folder> --ortresd <path>
```

`ortresd` has to be a build in which sign-in without Node is open; another one ends as
`SignInShut`. Without `--ortresd` only Node runs. `--help` lists the options.

`<target>/report.json` holds counts and ids: no message, title, path or secret. The copies hold
every message and are deleted at the end, unless `--keep` is given. A run that is killed leaves
them in `<target>/copies`.

`upgrade.aboutMs` is the first start less the second. On a small database it is lost in the noise and
can be negative; both starts are in the report.

## What is held back

No server has an option for this, so the copy and its surroundings are changed before a server
starts:

| What                         | How                                                                                   |
| ---------------------------- | ------------------------------------------------------------------------------------- |
| Schedules                    | turned off, with no next run                                                          |
| Webhooks                     | waiting calls deleted, addresses and secrets replaced by random ones                  |
| Relay and tunnel             | the credentials of Ortres Connect are never copied, and its settings are off          |
| Peer links                   | deleted, and their secrets are never copied                                           |
| Clients                      | sessions, pairing links and devices deleted                                           |
| Agents that go on with work  | waiting effects marked as failed, resumes after a usage limit removed, all agents off |
| Workflows, cleanup, git pull | settings off                                                                          |
| Folders of projects          | renamed to folders below `<target>/nowhere`, which do not exist                       |
| The rest of the network      | a proxy that is closed, a git that reaches no remote, no keys in the environment      |
| Programs that are signed in  | an empty home folder                                                                  |

The start is refused if the copy still holds a row that could act. The proxy and the empty home
are not a sandbox: a program that ignores both is not stopped by them.

The events of a copy still name the real folders. The report counts under `realFolders` how many
projects and threads have one again after the run, and is not `ok` if any has.

## What it cannot tell

Attachments, themes, agent profiles, caches and the database of the first version are not copied.
Threads with unfinished work and those still waiting for their import are left out of the
comparison of contents, because each server changes them at its own time.

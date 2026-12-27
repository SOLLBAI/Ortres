//! The shell parsing, on inputs whose answers come from the TypeScript functions run in Node.

use std::sync::Arc;

use super::super::ShellCommands;
use super::super::test_hosts::TestHosts;

const PULL_1: &str = "https://github.com/o/r/pull/1";

/// Inputs, and whether they link the one pull request they print.
const INPUTS: [(&str, bool); 53] = [
    ("FOO=1 BAR='x y' gh pr create", true),
    ("FOO=1 BAR=2 gh pr create", true),
    ("env GH_TOKEN=x timeout\u{a0}60 gh pr create", true),
    ("echo gh pr create", false),
    ("(gh pr create)", true),
    ("{ gh pr create; }", true),
    ("x=$(gh pr create); echo $x", true),
    ("echo `gh pr create`", false),
    ("if true; then gh pr create; fi", true),
    ("undo gh pr create", false),
    ("gh pr create&& echo done", true),
    ("gh pr create|tee log", true),
    ("gh pr created", false),
    ("gh pr new\n", true),
    ("gh\u{85}pr create", false),
    ("gh\u{feff}pr create", true),
    ("cat <<EOF\ngh pr create\nEOF", false),
    ("cat <<EOF\ngh pr create\n EOF \ngh pr create", true),
    ("cat <<EOF\ngh pr create\nEOFX\ngh pr create", false),
    ("cat <<EOF\nEOF\ngh pr create\nEOF\ngh pr create", true),
    ("cat <<EOF && gh pr create\nbody\nEOF", false),
    ("cat <<\"EOF\"\nit's\nEOF\ngh pr create", true),
    ("cat <<'EOF\"\nit\nEOF\ngh pr create", true),
    ("cat <<-\t EOF\n\tx\n\tEOF\ngh pr create", true),
    ("cat <<A\n<<B\nA\ngh pr create\nB", true),
    ("echo a#b; gh pr create # 'note", true),
    ("echo '# x'; gh pr create #1", true),
    ("echo it's; gh pr create", true),
    ("echo \"a \\\" ; gh pr create \" b", false),
    ("bash -c 'gh pr create'", true),
    ("bash -c gh pr create", false),
    ("/bin/sh -lc 'gh pr create -t '\"'\"'hi'\"'\"", true),
    ("zsh -lc \"gh pr create -b \\\"\\$x\\\"\"", true),
    ("fish -c 'gh pr create'", false),
    ("gh pr create; sh -c 'gh pr view 1'", false),
    ("gh pr view 12; gh pr create", true),
    ("gh pr view 1; gh pr create", false),
    ("gh pr view=1; gh pr create", false),
    ("gh pr view x1; gh pr create", true),
    ("gh pr view 1.; gh pr create", true),
    ("gh pr view '1'; gh pr create", false),
    ("gh pr view #1\ngh pr create", false),
    ("echo a\\;1; gh pr create", true),
    ("gh pr create && gh api x", false),
    ("gh pr create && gh apis x", true),
    ("gh pr create && glab  mr\tlist", false),
    ("gh pr create && echo 'gh pr list'", true),
    ("gh pr create && gh search prs", false),
    ("  bash -lc  \"gh pr create\"", true),
    ("bash\u{a0}-lc 'gh pr create'", true),
    ("\u{e9}do gh pr create", true),
    ("\u{e9}=1 gh pr create", false),
    ("gh pr create \"open", true),
];

/// Inputs, what they print and the numbers they link.
const OUTPUTS: [(&str, &str, &[u64]); 10] = [
    (
        "for b in a c; do gh pr create -H $b; done",
        "https://github.com/o/r/pull/1\nhttps://github.com/o/r/pull/2",
        &[],
    ),
    ("gh pr create", "  https://github.com/o/r/pull/1\t", &[1]),
    ("gh pr create", "see https://github.com/o/r/pull/1", &[]),
    ("gh pr create", "https://github.com/o/r/pull/1 done", &[]),
    ("gh pr create", "x\rhttps://github.com/o/r/pull/1\r\n", &[1]),
    (
        "gh pr create",
        "x\u{2028}https://github.com/o/r/pull/1",
        &[1],
    ),
    ("gh pr create", "\u{a0}https://github.com/o/r/pull/1", &[]),
    (
        "gh pr create",
        "https://github.com/o/r/pull/1\nhttps://github.com/o/r/pull/1",
        &[1],
    ),
    (
        "gh pr create",
        "https://github.com/o/r/pull/1\nhttps://github.com/o/r/pull/1/files",
        &[1],
    ),
    (
        "gh pr create && glab mr create",
        "https://gitlab.com/o/r/-/merge_requests/2\nhttps://github.com/o/r/pull/1",
        &[2, 1],
    ),
];

const PUSHES: [(&str, bool); 22] = [
    ("git push", true),
    ("git -C a -c b=c push origin", true),
    ("git  push;", true),
    ("git push-all", false),
    ("echo git push", false),
    ("git commit -m 'git push'", false),
    ("x=1 git push", true),
    ("gh stack push", true),
    ("gh stack  submit --auto", true),
    ("gh stack pushed", false),
    ("cafe stack submit", true),
    ("cafe stack push", false),
    ("jj git push", true),
    ("jj push", false),
    ("bash -lc \"git push\"", true),
    ("true && time git push", true),
    ("git -C 'a b' push", true),
    ("git --no-pager push", false),
    ("nohup git push&", true),
    ("git push|cat", true),
    ("(git push)", true),
    ("git\npush", true),
];

fn created(input: &str, output: &str) -> Vec<u64> {
    let commands = ShellCommands::new(Arc::new(TestHosts)).unwrap();
    let created = commands.change_requests_created_by(input, output);
    let numbers = created.iter().map(|created| created["number"].as_u64());
    numbers.map(Option::unwrap).collect()
}

#[test]
fn finds_the_change_requests_a_command_created_as_node_does() {
    for (input, is_linked) in INPUTS {
        assert_eq!(
            created(input, PULL_1).len(),
            usize::from(is_linked),
            "{input:?}"
        );
    }
    for (input, output, linked) in OUTPUTS {
        assert_eq!(created(input, output), linked, "{input:?} {output:?}");
    }
}

#[test]
fn finds_the_pushes_node_finds() {
    let commands = ShellCommands::new(Arc::new(TestHosts)).unwrap();
    for (input, is_push) in PUSHES {
        assert_eq!(commands.is_push_command(input), is_push, "{input:?}");
    }
}

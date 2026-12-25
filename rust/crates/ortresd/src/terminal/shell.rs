//! Which shells a terminal tries, and in which order (`terminal/Manager.ts`).

/// Windows PowerShell 5.1 and 7 decode what programs print with the console code page, which is
/// often OEM 437 and mangles UTF-8.
const POWERSHELL_UTF8_SETUP: &str =
    "[Console]::OutputEncoding = $OutputEncoding = [System.Text.UTF8Encoding]::new()";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellCandidate {
    pub shell: String,
    pub args: Vec<String>,
}

impl ShellCandidate {
    /// `formatShellCandidate`.
    pub fn display(&self) -> String {
        if self.args.is_empty() {
            return self.shell.clone();
        }
        format!("{} {}", self.shell, self.args.join(" "))
    }
}

/// A variable of the server's environment, which Windows names without regard to case.
pub fn environment_value<'a>(
    env: &'a [(String, String)],
    name: &str,
    windows: bool,
) -> Option<&'a str> {
    let found = env.iter().find(|(key, _)| {
        if windows {
            key.eq_ignore_ascii_case(name)
        } else {
            key == name
        }
    });
    found.map(|(_, value)| value.as_str())
}

/// `normalizeShellCommand`: the program of a `SHELL` value that may carry flags or quotes.
fn normalize(value: &str, windows: bool) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    if windows {
        return Some(trimmed.to_owned());
    }
    for quote in ['"', '\''] {
        if let Some(rest) = trimmed.strip_prefix(quote)
            && let Some((inner, after)) = rest.split_once(quote)
            && (after.is_empty() || after.starts_with(char::is_whitespace))
        {
            return (!inner.is_empty()).then(|| inner.to_owned());
        }
    }
    if trimmed.starts_with('/') && trimmed.contains(char::is_whitespace) {
        // Unquoted paths are ambiguous: the longest existing file wins over reading flags.
        let ends = (trimmed.char_indices())
            .filter(|(_, character)| character.is_whitespace())
            .map(|(index, _)| index);
        let ends: Vec<usize> = ends.chain([trimmed.len()]).collect();
        for end in ends.into_iter().rev() {
            let candidate = trimmed.get(..end).unwrap_or_default().trim_end();
            if std::fs::metadata(candidate).is_ok_and(|metadata| metadata.is_file()) {
                return Some(candidate.to_owned());
            }
        }
    }
    let flags = (trimmed.char_indices()).find(|(index, character)| {
        let rest = trimmed.get(*index..).unwrap_or_default();
        character.is_whitespace() && rest.trim_start().starts_with('-')
    });
    let program = flags.map_or(trimmed, |(index, _)| {
        trimmed.get(..index).unwrap_or(trimmed).trim_end()
    });
    let program = program.strip_prefix(['"', '\'']).unwrap_or(program);
    let program = program.strip_suffix(['"', '\'']).unwrap_or(program);
    (!program.is_empty()).then(|| program.to_owned())
}

fn candidate(command: &str, platform: &str) -> ShellCandidate {
    let windows = platform == "win32";
    let separators: &[char] = &['/', '\\'];
    let name = command.rsplit(separators).find(|part| !part.is_empty());
    let name = name.unwrap_or(command).to_lowercase();
    let args: &[&str] = match name.as_str() {
        "pwsh.exe" | "powershell.exe" if windows => {
            &["-NoLogo", "-NoExit", "-Command", POWERSHELL_UTF8_SETUP]
        }
        "bash.exe" | "bash" if windows => &["--login", "-i"],
        "zsh" if !windows => &["-o", "nopromptsp"],
        // Login shells load ~/.bash_profile, matching the start of a macOS terminal.
        "bash" if platform == "darwin" => &["-l"],
        _ => &[],
    };
    ShellCandidate {
        shell: command.to_owned(),
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
    }
}

/// `resolveShellCandidates`. `preferred` replaces the user's shell; `terminal_shell` is
/// `ORTRES_TERMINAL_SHELL`, the path of a program, so spaces belong to it.
pub fn shell_candidates(
    platform: &str,
    env: &[(String, String)],
    preferred: Option<&str>,
    terminal_shell: Option<&str>,
) -> Vec<ShellCandidate> {
    let windows = platform == "win32";
    let value = |name| environment_value(env, name, windows);
    let preferred = match preferred {
        Some(shell) => shell,
        None if windows => "pwsh.exe",
        None => value("SHELL").unwrap_or("bash"),
    };
    let configured = terminal_shell
        .map(str::trim)
        .filter(|shell| !shell.is_empty());
    let mut commands: Vec<Option<String>> =
        vec![configured.map(str::to_owned), normalize(preferred, windows)];
    if windows {
        let root = ["SystemRoot", "windir"]
            .iter()
            .filter_map(|name| value(name))
            .map(str::trim)
            .find(|root| !root.is_empty())
            .unwrap_or("C:\\Windows")
            .trim_end_matches(['\\', '/']);
        commands.extend([
            Some("pwsh.exe".to_owned()),
            Some(format!(
                "{root}\\System32\\WindowsPowerShell\\v1.0\\powershell.exe"
            )),
            Some("powershell.exe".to_owned()),
            value("ComSpec").map(str::to_owned),
            Some(format!("{root}\\System32\\cmd.exe")),
            Some("cmd.exe".to_owned()),
        ]);
    } else {
        commands.push(value("SHELL").and_then(|shell| normalize(shell, windows)));
        let fallbacks = ["/bin/zsh", "/bin/bash", "/bin/sh", "zsh", "bash", "sh"];
        commands.extend(fallbacks.map(|shell| Some(shell.to_owned())));
    }
    let mut candidates: Vec<ShellCandidate> = Vec::new();
    for command in commands.into_iter().flatten() {
        if command.is_empty() {
            continue;
        }
        let candidate = candidate(&command, platform);
        if !candidates
            .iter()
            .any(|seen| seen.display() == candidate.display())
        {
            candidates.push(candidate);
        }
    }
    candidates
}

/// `isRetryableShellSpawnError`: the next shell is tried when this one is not there.
pub fn is_retryable_spawn_error(cause: &str) -> bool {
    let cause = cause.to_lowercase();
    [
        "posix_spawnp failed",
        "enoent",
        "not found",
        "file not found",
        "no such file",
    ]
    .iter()
    .any(|words| cause.contains(words))
}

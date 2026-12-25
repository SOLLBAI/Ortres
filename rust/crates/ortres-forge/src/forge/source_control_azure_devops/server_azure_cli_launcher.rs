#![allow(dead_code)]

//! Ported from `packages/source-control-azure-devops/src/server/azureCliLauncher.ts`.

use std::path::Path;

pub type AzureCliInstaller = String;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AzureCliInstall {
    pub interpreter: String,
    pub installer: AzureCliInstaller,
}

const INSTALLERS_BY_LAUNCHER_DIRECTORY: [(&str, &str); 2] = [("wbin", "MSI"), ("bin", "ZIP")];

fn win32_basename(path: &str) -> String {
    let trimmed = path.trim_end_matches(['\\', '/']);
    match trimmed.rfind(['\\', '/']) {
        Some(index) => trimmed[index + 1..].to_owned(),
        None => trimmed.to_owned(),
    }
}

fn win32_dirname(path: &str) -> String {
    let trimmed = path.trim_end_matches(['\\', '/']);
    if trimmed.is_empty() {
        return ".".to_owned();
    }
    match trimmed.rfind(['\\', '/']) {
        Some(index) => {
            let parent = &trimmed[..index];
            if parent.is_empty() {
                "\\".to_owned()
            } else if parent.len() == 2 && parent.as_bytes()[1] == b':' {
                let mut root = parent.to_owned();
                root.push('\\');
                root
            } else {
                parent.to_owned()
            }
        }
        None => ".".to_owned(),
    }
}

fn win32_join(parts: &[&str]) -> String {
    let mut joined = String::new();
    for part in parts {
        if part.is_empty() {
            continue;
        }
        if !joined.is_empty() {
            let joined_ends = joined.ends_with('\\') || joined.ends_with('/');
            let part_starts = part.starts_with('\\') || part.starts_with('/');
            if joined_ends && part_starts {
                joined.push_str(part.trim_start_matches(['\\', '/']));
                continue;
            }
            if !joined_ends && !part_starts {
                joined.push('\\');
            }
        }
        joined.push_str(part);
    }
    joined.replace('/', "\\")
}

fn win32_extname(path: &str) -> String {
    let base = win32_basename(path);
    match base.rfind('.') {
        Some(index) if index > 0 => base[index..].to_owned(),
        _ => String::new(),
    }
}

pub fn azure_cli_install(
    launcher_path: &str,
    path_exists: Option<&dyn Fn(&str) -> bool>,
) -> Option<AzureCliInstall> {
    let extension = win32_extname(launcher_path).to_lowercase();
    if extension != ".cmd" && extension != ".bat" {
        return None;
    }
    let launcher_directory = win32_dirname(launcher_path);
    let launcher_folder = win32_basename(&launcher_directory).to_lowercase();
    let mut installer: Option<&str> = None;
    for (directory, candidate) in INSTALLERS_BY_LAUNCHER_DIRECTORY {
        if directory == launcher_folder.as_str() {
            installer = Some(candidate);
            break;
        }
    }
    let installer = installer?;
    let install = win32_dirname(&launcher_directory);
    let cli_package = win32_join(&[install.as_str(), "Lib", "site-packages", "azure", "cli"]);
    let default_path_exists = |file_path: &str| Path::new(file_path).exists();
    let path_exists = path_exists.unwrap_or(&default_path_exists);
    if !path_exists(&cli_package) {
        return None;
    }
    let interpreter = win32_join(&[install.as_str(), "python.exe"]);
    if path_exists(&interpreter) {
        Some(AzureCliInstall {
            interpreter,
            installer: installer.to_owned(),
        })
    } else {
        None
    }
}

pub struct AzureCliInstallLocation;

impl AzureCliInstallLocation {
    pub fn default_value() -> fn(&str) -> Option<AzureCliInstall> {
        |launcher_path| azure_cli_install(launcher_path, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cli_package(root: &str) -> String {
        format!("{root}\\Lib\\site-packages\\azure\\cli")
    }

    fn paths(entries: &[String]) -> impl Fn(&str) -> bool + '_ {
        move |file_path: &str| entries.iter().any(|entry| entry == file_path)
    }

    #[test]
    fn runs_the_msi_launchers_interpreter() {
        let msi_root = r"C:\Program Files\Microsoft SDKs\Azure\CLI2";
        let entries = vec![format!("{msi_root}\\python.exe"), cli_package(msi_root)];
        let exists = paths(&entries);
        assert_eq!(
            azure_cli_install(&format!("{msi_root}\\wbin\\az.cmd"), Some(&exists)),
            Some(AzureCliInstall {
                interpreter: format!("{msi_root}\\python.exe"),
                installer: "MSI".to_owned(),
            })
        );
    }

    #[test]
    fn runs_the_zip_launchers_interpreter() {
        let zip_root = r"D:\azure-cli";
        let entries = vec![format!("{zip_root}\\python.exe"), cli_package(zip_root)];
        let exists = paths(&entries);
        assert_eq!(
            azure_cli_install(&format!("{zip_root}\\bin\\az.cmd"), Some(&exists)),
            Some(AzureCliInstall {
                interpreter: format!("{zip_root}\\python.exe"),
                installer: "ZIP".to_owned(),
            })
        );
    }

    #[test]
    fn leaves_anything_that_is_not_the_azure_cli_alone() {
        let msi_root = r"C:\Program Files\Microsoft SDKs\Azure\CLI2";
        let zip_root = r"D:\azure-cli";
        let always_exists = |_: &str| true;
        assert_eq!(
            azure_cli_install(&format!("{zip_root}\\bin\\az.exe"), Some(&always_exists)),
            None
        );
        assert_eq!(
            azure_cli_install(
                &format!("{zip_root}\\azure-cli\\az.cmd"),
                Some(&always_exists)
            ),
            None
        );
        let only_python = vec![format!("{zip_root}\\python.exe")];
        let exists = paths(&only_python);
        assert_eq!(
            azure_cli_install(&format!("{zip_root}\\bin\\az.cmd"), Some(&exists)),
            None
        );
        let only_package = vec![cli_package(msi_root)];
        let exists = paths(&only_package);
        assert_eq!(
            azure_cli_install(&format!("{msi_root}\\wbin\\az.cmd"), Some(&exists)),
            None
        );
    }
}

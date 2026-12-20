#![allow(dead_code)]
//! Ported from `apps/server/src/vcs/VcsDriverRegistry.ts`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// `DETECTION_CACHE_CAPACITY`.
const DETECTION_CACHE_CAPACITY: usize = 2_048;

/// `DETECTION_CACHE_TTL`: Detection costs three git processes per cwd; cached hits still stat disk, so TTL bounds only undetectable changes.
const DETECTION_CACHE_TTL: Duration = Duration::from_secs(5 * 60);

/// `VcsDriverKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VcsDriverKind {
    Git,
}

impl std::fmt::Display for VcsDriverKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            VcsDriverKind::Git => write!(f, "git"),
        }
    }
}

/// `VcsRepositoryIdentity` (simplified - the actual type is in contracts).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VcsRepositoryIdentity {
    pub root_path: String,
    pub metadata_path: Option<String>,
}

/// `VcsError` (simplified).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VcsError {
    pub operation: String,
    pub kind: String,
    pub detail: String,
}

/// `VcsUnsupportedOperationError`.
pub fn vcs_unsupported_operation_error(
    operation: &str,
    kind: &str,
    detail: &str,
) -> VcsError {
    VcsError {
        operation: operation.to_string(),
        kind: kind.to_string(),
        detail: detail.to_string(),
    }
}

/// `VcsDriverResolveInput`.
#[derive(Debug, Clone, PartialEq)]
pub struct VcsDriverResolveInput {
    pub cwd: String,
    pub requested_kind: Option<VcsDriverKindOrAuto>,
}

/// `VcsDriverKind | "auto"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VcsDriverKindOrAuto {
    Git,
    Auto,
}

impl std::fmt::Display for VcsDriverKindOrAuto {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            VcsDriverKindOrAuto::Git => write!(f, "git"),
            VcsDriverKindOrAuto::Auto => write!(f, "auto"),
        }
    }
}

/// `VcsDriverHandle`.
#[derive(Debug, Clone)]
pub struct VcsDriverHandle {
    pub kind: VcsDriverKind,
    pub repository: VcsRepositoryIdentity,
    pub driver: VcsDriver,
}

/// `VcsDriver.VcsDriver["Service"]` (simplified trait).
#[derive(Debug, Clone)]
pub struct VcsDriver {
    // In a real implementation, this would be a trait object or enum
    // For this port, we'll keep it simple
}

impl VcsDriver {
    pub fn detect_repository(&self, cwd: &str) -> Result<Option<VcsRepositoryIdentity>, VcsError> {
        // Simplified implementation - would call actual git detection
        let git_dir = Path::new(cwd).join(".git");
        if git_dir.exists() {
            Ok(Some(VcsRepositoryIdentity {
                root_path: cwd.to_string(),
                metadata_path: Some(".git".to_string()),
            }))
        } else {
            Ok(None)
        }
    }
}

/// `detectionCacheKey`.
fn detection_cache_key(cwd: &str, requested_kind: &VcsDriverKindOrAuto) -> String {
    format!("{}\0{}", requested_kind, cwd)
}

/// `parseDetectionCacheKey`.
fn parse_detection_cache_key(key: &str) -> (String, VcsDriverKindOrAuto) {
    let separator_index = key.find('\0').unwrap_or(0);
    let requested_kind_str = &key[..separator_index];
    let cwd = key[separator_index + 1..].to_string();
    
    let requested_kind = match requested_kind_str {
        "git" => VcsDriverKindOrAuto::Git,
        _ => VcsDriverKindOrAuto::Auto,
    };
    
    (cwd, requested_kind)
}

/// Cache entry for detection results.
#[derive(Debug, Clone)]
struct CacheEntry {
    handle: Option<VcsDriverHandle>,
    git_entries: Vec<bool>,
    timestamp: Instant,
}

/// `VcsDriverRegistry` service.
pub struct VcsDriverRegistry {
    drivers: HashMap<VcsDriverKind, VcsDriver>,
    detection_cache: HashMap<String, CacheEntry>,
    project_config: ProjectConfig,
}

/// `VcsProjectConfig` (simplified - actual implementation is in separate module).
pub struct ProjectConfig {
    // Placeholder for project config service
}

impl ProjectConfig {
    pub fn resolve_kind(
        &self,
        input: &VcsDriverResolveInput,
    ) -> Result<VcsDriverKindOrAuto, VcsError> {
        // Simplified - would read from project config
        Ok(input.requested_kind.unwrap_or(VcsDriverKindOrAuto::Auto))
    }
}

impl VcsDriverRegistry {
    /// Create a new VcsDriverRegistry.
    pub fn new(git_driver: VcsDriver, project_config: ProjectConfig) -> Self {
        let mut drivers = HashMap::new();
        drivers.insert(VcsDriverKind::Git, git_driver);

        Self {
            drivers,
            detection_cache: HashMap::new(),
            project_config,
        }
    }

    /// `get`: Get a driver by kind.
    pub fn get(&self, kind: VcsDriverKind) -> Result<&VcsDriver, VcsError> {
        self.drivers.get(&kind).ok_or_else(|| {
            vcs_unsupported_operation_error(
                "VcsDriverRegistry.get",
                &kind.to_string(),
                &format!("No {} VCS driver is registered.", kind),
            )
        })
    }

    /// `detectWithDriver`: Internal helper to detect with a specific driver.
    fn detect_with_driver(
        &self,
        kind: VcsDriverKind,
        driver: &VcsDriver,
        cwd: &str,
    ) -> Result<Option<VcsDriverHandle>, VcsError> {
        let repository = driver.detect_repository(cwd)?;
        
        match repository {
            Some(repo) => Ok(Some(VcsDriverHandle {
                kind,
                repository: repo,
                driver: driver.clone(),
            })),
            None => Ok(None),
        }
    }

    /// `detectResolvedKind`: Internal helper to detect with resolved kind.
    fn detect_resolved_kind(
        &self,
        cwd: &str,
        requested_kind: &VcsDriverKindOrAuto,
    ) -> Result<Option<VcsDriverHandle>, VcsError> {
        match requested_kind {
            VcsDriverKindOrAuto::Git => {
                let driver = self.get(VcsDriverKind::Git)?;
                self.detect_with_driver(VcsDriverKind::Git, driver, cwd)
            }
            VcsDriverKindOrAuto::Auto => {
                // Try git by default
                let driver = self.get(VcsDriverKind::Git)?;
                self.detect_with_driver(VcsDriverKind::Git, driver, cwd)
            }
        }
    }

    /// `foldersBelowRoot`: Symlinks can put cwd outside root; then inspect cwd alone.
    fn folders_below_root(&self, cwd: &str, root_path: &str) -> Vec<PathBuf> {
        let cwd_path = Path::new(cwd);
        let root_path_buf = Path::new(root_path).to_path_buf();
        
        match cwd_path.strip_prefix(&root_path_buf) {
            Ok(relative) => {
                let mut folders = Vec::new();
                let mut current = cwd_path.to_path_buf();
                
                // Build list from cwd up to root
                folders.push(current.clone());
                
                let depth = relative.components().count();
                for _ in 0..depth {
                    if let Some(parent) = current.parent() {
                        current = parent.to_path_buf();
                        folders.push(current.clone());
                    } else {
                        break;
                    }
                }
                
                folders
            }
            Err(_) => {
                // Not relative to root, inspect cwd alone
                vec![cwd_path.to_path_buf()]
            }
        }
    }

    /// `readDiskState`: Read git entries and repository on disk status.
    fn read_disk_state(
        &self,
        cwd: &str,
        repository: &VcsRepositoryIdentity,
    ) -> Result<(Vec<bool>, bool), VcsError> {
        let folders = self.folders_below_root(cwd, &repository.root_path);
        
        // Check .git in each folder
        let git_entries: Vec<bool> = folders
            .iter()
            .map(|folder| folder.join(".git").exists())
            .collect();
        
        // Check repository on disk
        let repository_on_disk = if let Some(ref metadata_path) = repository.metadata_path {
            let metadata_full_path = Path::new(cwd).join(metadata_path);
            Path::new(cwd).exists() && metadata_full_path.exists()
        } else {
            Path::new(cwd).exists()
        };
        
        Ok((git_entries, repository_on_disk))
    }

    /// `detect`: Detect VCS repository with caching.
    pub fn detect(
        &mut self,
        input: &VcsDriverResolveInput,
    ) -> Result<Option<VcsDriverHandle>, VcsError> {
        let requested_kind = self.project_config.resolve_kind(input)?;
        let key = detection_cache_key(&input.cwd, &requested_kind);
        
        // Check cache
        if let Some(entry) = self.detection_cache.get(&key) {
            // Check TTL
            if entry.timestamp.elapsed() < DETECTION_CACHE_TTL {
                if let Some(ref handle) = entry.handle {
                    // Verify disk state
                    let (git_entries, repository_on_disk) =
                        self.read_disk_state(&input.cwd, &handle.repository)?;
                    
                    if repository_on_disk
                        && git_entries.len() == entry.git_entries.len()
                        && git_entries
                            .iter()
                            .zip(entry.git_entries.iter())
                            .all(|(a, b)| a == b)
                    {
                        return Ok(Some(handle.clone()));
                    }
                }
            } else {
                // Expired, remove from cache
                self.detection_cache.remove(&key);
            }
        }
        
        // Detect fresh
        let handle = self.detect_resolved_kind(&input.cwd, &requested_kind)?;
        
        // Cache result
        let git_entries = if let Some(ref h) = handle {
            self.read_disk_state(&input.cwd, &h.repository)
                .map(|(entries, _)| entries)
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        
        self.detection_cache.insert(
            key,
            CacheEntry {
                handle: handle.clone(),
                git_entries,
                timestamp: Instant::now(),
            },
        );
        
        // Enforce cache capacity
        if self.detection_cache.len() > DETECTION_CACHE_CAPACITY {
            // Remove oldest entry (simplified LRU)
            if let Some(oldest_key) = self
                .detection_cache
                .iter()
                .min_by_key(|(_, entry)| entry.timestamp)
                .map(|(key, _)| key.clone())
            {
                self.detection_cache.remove(&oldest_key);
            }
        }
        
        Ok(handle)
    }

    /// `resolve`: Resolve VCS repository, failing if not found.
    pub fn resolve(
        &mut self,
        input: &VcsDriverResolveInput,
    ) -> Result<VcsDriverHandle, VcsError> {
        let detected = self.detect(input)?;
        
        if let Some(handle) = detected {
            return Ok(handle);
        }
        
        let requested_kind = input
            .requested_kind
            .unwrap_or(VcsDriverKindOrAuto::Auto);
        
        let kind_str = if requested_kind == VcsDriverKindOrAuto::Auto {
            "unknown"
        } else {
            &requested_kind.to_string()
        };
        
        let detail = if requested_kind == VcsDriverKindOrAuto::Auto {
            format!("No supported VCS repository was detected at {}.", input.cwd)
        } else {
            format!(
                "No {} repository was detected at {}.",
                requested_kind, input.cwd
            )
        };
        
        Err(vcs_unsupported_operation_error(
            "VcsDriverRegistry.resolve",
            kind_str,
            &detail,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_detection_cache_key() {
        let key = detection_cache_key("/path/to/cwd", &VcsDriverKindOrAuto::Git);
        assert_eq!(key, "git\0/path/to/cwd");
        
        let key = detection_cache_key("/path/to/cwd", &VcsDriverKindOrAuto::Auto);
        assert_eq!(key, "auto\0/path/to/cwd");
    }

    #[test]
    fn test_parse_detection_cache_key() {
        let (cwd, kind) = parse_detection_cache_key("git\0/path/to/cwd");
        assert_eq!(cwd, "/path/to/cwd");
        assert_eq!(kind, VcsDriverKindOrAuto::Git);
        
        let (cwd, kind) = parse_detection_cache_key("auto\0/path/to/cwd");
        assert_eq!(cwd, "/path/to/cwd");
        assert_eq!(kind, VcsDriverKindOrAuto::Auto);
    }

    #[test]
    fn test_vcs_driver_kind_display() {
        assert_eq!(VcsDriverKind::Git.to_string(), "git");
    }

    #[test]
    fn test_vcs_driver_kind_or_auto_display() {
        assert_eq!(VcsDriverKindOrAuto::Git.to_string(), "git");
        assert_eq!(VcsDriverKindOrAuto::Auto.to_string(), "auto");
    }

    #[test]
    fn test_registry_get_driver() {
        let driver = VcsDriver {};
        let project_config = ProjectConfig {};
        let registry = VcsDriverRegistry::new(driver, project_config);
        
        let result = registry.get(VcsDriverKind::Git);
        assert!(result.is_ok());
    }

    #[test]
    fn test_vcs_unsupported_operation_error() {
        let error = vcs_unsupported_operation_error(
            "VcsDriverRegistry.get",
            "git",
            "No git VCS driver is registered.",
        );
        
        assert_eq!(error.operation, "VcsDriverRegistry.get");
        assert_eq!(error.kind, "git");
        assert_eq!(error.detail, "No git VCS driver is registered.");
    }

    #[test]
    fn test_folders_below_root() {
        let driver = VcsDriver {};
        let project_config = ProjectConfig {};
        let registry = VcsDriverRegistry::new(driver, project_config);
        
        // Test with cwd inside root
        let folders = registry.folders_below_root("/root/subdir", "/root");
        assert!(!folders.is_empty());
        
        // Test with cwd outside root
        let folders = registry.folders_below_root("/other/path", "/root");
        assert_eq!(folders.len(), 1);
    }
}
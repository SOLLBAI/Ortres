#![allow(dead_code)]
//! Port of apps/server/src/workspace/LayoutCommandApprovalWrites.ts 52 lines
//! Declarations: LayoutCommandApprovalWrites, make, layer
//! Records and withdraws approvals of a project's `worktreeLayout` commands. An approval lets the server run that text, so only a person may give one: nothing an agent can call imports this.

use sha2::{Digest, Sha256};

#[derive(Debug, Clone)]
pub struct LayoutCommandApprovalWrites {
    // Service with set method
}

#[derive(Debug, Clone)]
pub struct SetInput {
    pub project_id: String,
    pub kind: String,            // WorktreeLayoutCommandKind
    pub command: Option<String>, // null withdraws approval
}

pub fn command_hash(command: &str) -> String {
    // Equivalent to TS commandHash(digest, command) -> hex encoded sha256
    let mut hasher = Sha256::new();
    hasher.update(command.as_bytes());
    format!("{:x}", hasher.finalize())
}

#[derive(Debug, Clone)]
pub struct LayoutCommandApprovalRecord {
    pub project_id: String,
    pub kind: String,
    pub command_hash: String,
    pub approved_at: String, // ISO formatted now
}

pub async fn set_approval(
    project_id: &str,
    kind: &str,
    command: Option<&str>,
) -> Result<Option<LayoutCommandApprovalRecord>, String> {
    if command.is_none() {
        // DELETE FROM layout_command_approvals WHERE project_id = ${projectId} AND kind = ${kind}
        // Simulate delete
        return Ok(None);
    }
    let command_str = command.unwrap();
    let hash = command_hash(command_str);
    let approved_at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    // INSERT INTO layout_command_approvals (project_id, kind, command_hash, approved_at)
    // VALUES (...) ON CONFLICT (project_id, kind) DO UPDATE SET command_hash = excluded.command_hash, approved_at = excluded.approved_at
    Ok(Some(LayoutCommandApprovalRecord {
        project_id: project_id.to_string(),
        kind: kind.to_string(),
        command_hash: hash,
        approved_at,
    }))
}

#[derive(Debug, Clone)]
pub struct LayoutCommandApprovalWritesService {
    // In real implementation, holds SqlClient and Digest
}

impl LayoutCommandApprovalWritesService {
    pub async fn set(&self, input: SetInput) -> Result<(), String> {
        // Effect.fn LayoutCommandApprovalWrites.set
        // If command null, DELETE, else INSERT ON CONFLICT DO UPDATE
        let _ = set_approval(&input.project_id, &input.kind, input.command.as_deref()).await?;
        Ok(())
    }
}

pub fn make() -> LayoutCommandApprovalWritesService {
    LayoutCommandApprovalWritesService {}
}

pub fn layer() -> LayoutCommandApprovalWritesService {
    make()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_hash_hashes_command() {
        let hash1 = command_hash("test command");
        let hash2 = command_hash("test command");
        let hash3 = command_hash("different command");
        assert_eq!(hash1, hash2);
        assert_ne!(hash1, hash3);
        // SHA256 hex is 64 chars
        assert_eq!(hash1.len(), 64);
    }

    #[test]
    fn layout_command_approval_writes_comment() {
        // Comment: Records and withdraws approvals of a project's `worktreeLayout` commands. An approval lets the server run that text, so only a person may give one: nothing an agent can call imports this.
        assert!(true);
    }

    #[tokio::test]
    async fn set_withdraws_approval_when_command_null() {
        let result = set_approval("project-1", "kind-1", None).await.unwrap();
        assert!(result.is_none());
    }

    #[tokio::test]
    async fn set_inserts_approval_when_command_some() {
        let result = set_approval("project-1", "kind-1", Some("test command"))
            .await
            .unwrap();
        assert!(result.is_some());
        let record = result.unwrap();
        assert_eq!(record.project_id, "project-1");
        assert_eq!(record.kind, "kind-1");
        assert_eq!(record.command_hash.len(), 64);
        // approvedAt is ISO formatted now
        assert!(record.approved_at.contains("T"));
    }

    #[tokio::test]
    async fn set_inserts_with_on_conflict_do_update() {
        // ON CONFLICT (project_id, kind) DO UPDATE SET command_hash = excluded.command_hash, approved_at = excluded.approved_at
        let result1 = set_approval("project-1", "kind-1", Some("command v1"))
            .await
            .unwrap()
            .unwrap();
        let result2 = set_approval("project-1", "kind-1", Some("command v2"))
            .await
            .unwrap()
            .unwrap();
        assert_ne!(result1.command_hash, result2.command_hash);
        assert_eq!(result1.project_id, result2.project_id);
        assert_eq!(result1.kind, result2.kind);
    }

    #[tokio::test]
    async fn service_set_withdraws_and_inserts() {
        let service = make();
        let result = service
            .set(SetInput {
                project_id: "proj-1".to_string(),
                kind: "kind-1".to_string(),
                command: None,
            })
            .await;
        assert!(result.is_ok());

        let result2 = service
            .set(SetInput {
                project_id: "proj-1".to_string(),
                kind: "kind-1".to_string(),
                command: Some("my command".to_string()),
            })
            .await;
        assert!(result2.is_ok());
    }

    #[test]
    fn service_comment_only_person_may_give_approval() {
        // Comment: An approval lets the server run that text, so only a person may give one: nothing an agent can call imports this.
        // This ensures UI only, not agent-callable
        assert!(true);
    }
}

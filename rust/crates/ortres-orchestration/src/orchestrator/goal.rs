//! `/goal`, which some providers run natively.

use super::prelude::*;

impl Orchestrator {
    /// `goalDriverFor`: the driver when this provider runs `/goal` natively.
    pub(crate) async fn goal_driver_for(
        &self,
        command: &Value,
        provider_instance_id: &str,
    ) -> Dispatched<Option<String>> {
        let adapter = self
            .services
            .provider_adapters
            .get(provider_instance_id)
            .await
            .map_err(map_dispatch_error(command))?;
        let driver = adapter.driver();
        let native = match driver {
            "opencode" | "antigravity" => {
                let capabilities = adapter
                    .get_capabilities()
                    .await
                    .map_err(map_dispatch_error(command))?;
                capabilities["turns"]["supportsNativeGoals"] == true
            }
            "codex" | "claudeAgent" => true,
            _ => false,
        };
        Ok(native.then(|| driver.to_owned()))
    }

    /// `ensureGoalCommandSupported`: unsupported goal controls can become new objectives in native
    /// providers. `message` has a `text` and `attachments`.
    pub(crate) async fn ensure_goal_command_supported(
        &self,
        command: &Value,
        message: &Value,
        provider_instance_id: &str,
    ) -> Dispatched {
        let Some(goal_command) = parse_goal_command(message) else {
            return Ok(());
        };
        let goal_type = required(&goal_command, "type");
        if goal_type == "set" {
            return Ok(());
        }
        let driver = self.goal_driver_for(command, provider_instance_id).await?;
        match driver.as_deref() {
            Some("antigravity") => Err(dispatch_error(
                command,
                "Antigravity accepts /goal followed by an objective. Interrupt the running turn, then ask Antigravity to stop the current goal.",
            )),
            Some("claudeAgent") if matches!(goal_type, "pause" | "resume") => Err(dispatch_error(
                command,
                "Claude goals cannot be paused or resumed. Send /goal clear to remove the goal.",
            )),
            _ => Ok(()),
        }
    }
}

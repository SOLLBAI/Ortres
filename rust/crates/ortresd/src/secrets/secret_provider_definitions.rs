#![allow(dead_code, unused_imports)]

//! Port of `apps/server/src/secrets/secretProviderDefinitions.ts`.

pub use crate::forge::secret_provider_definitions::registry::built_in_secret_provider_definitions as secret_provider_definitions;
pub use crate::server_secret_resolver::built_in_secret_provider_driver_list;

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;

    use futures::future::BoxFuture;
    use pretty_assertions::assert_eq;
    use serde_json::{Value, json};

    use super::*;
    use crate::process_runner::{self, ChildProcessHandle, ChildProcessSpawner};

    struct NoProcess;

    impl ChildProcessSpawner for NoProcess {
        fn spawn(
            &self,
            _: String,
            _: Vec<String>,
            _: Option<String>,
            _: Option<HashMap<String, String>>,
            _: bool,
            _: bool,
            _: u64,
        ) -> BoxFuture<'static, Result<Arc<dyn ChildProcessHandle>, Value>> {
            panic!("no process is needed")
        }
    }

    // secretProviderDefinitions.test.ts:8. A definition holds closures, so what they answer is
    // compared.
    #[test]
    fn runs_a_driver_for_every_secret_provider_the_server_and_clients_read_in_their_order() {
        let drivers = {
            let runner = process_runner::make(Arc::new(NoProcess), "linux", HashMap::new(), None);
            built_in_secret_provider_driver_list(Arc::new(runner))
        };
        let definitions = &secret_provider_definitions.as_ref().unwrap().definitions;
        assert_eq!(drivers.len(), definitions.len());
        for (driver, expected) in drivers.iter().zip(definitions) {
            let actual = &driver.definition;
            assert_eq!(driver.kind, expected.kind);
            assert_eq!(actual.kind, expected.kind);
            assert_eq!(actual.label, expected.label);
            assert_eq!(actual.reference_placeholder, expected.reference_placeholder);
            assert_eq!(
                actual.invalid_reference_message,
                expected.invalid_reference_message
            );
            for reference in ["op://Private/OpenAI/credential", "--help", ""] {
                assert_eq!(
                    (actual.is_reference)(reference),
                    (expected.is_reference)(reference)
                );
            }
            for config in [json!({ "account": "my-account" }), json!({})] {
                assert_eq!(
                    (actual.config_schema)(&config),
                    (expected.config_schema)(&config)
                );
            }
        }
    }
}

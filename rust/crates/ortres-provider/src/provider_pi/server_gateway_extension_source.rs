// Registers a linked inference server as a Pi provider routed through T3's gateway. Pi resolves
// "$T3_GATEWAY_TOKEN" from the environment itself (1.5 provider-composer), so the token never
// lands in argv, settings, or ~/.pi.
pub const PI_T3_GATEWAY_EXTENSION_FILENAME: &str = "pi-t3-gateway-extension.ts";

pub const T3_GATEWAY_URL_ENV: &str = "T3_GATEWAY_URL";
pub const T3_GATEWAY_TOKEN_ENV: &str = "T3_GATEWAY_TOKEN";
pub const T3_GATEWAY_PROVIDER_ENV: &str = "T3_GATEWAY_PROVIDER";
pub const T3_GATEWAY_MODELS_ENV: &str = "T3_GATEWAY_MODELS";

/// Self-contained so it can sit in both T3's full extension and the gateway-only one.
pub const PI_T3_GATEWAY_PROVIDER_SNIPPET: &str = r#"function registerT3GatewayProvider(pi: ExtensionAPI) {
  const baseUrl = process.env["T3_GATEWAY_URL"];
  const name = process.env["T3_GATEWAY_PROVIDER"];
  const modelsJson = process.env["T3_GATEWAY_MODELS"];
  if (!baseUrl || !name || !modelsJson || !process.env["T3_GATEWAY_TOKEN"]) return;
  let models: unknown;
  try {
    models = JSON.parse(modelsJson);
  } catch {
    return;
  }
  if (!Array.isArray(models) || models.length === 0) return;
  pi.registerProvider(name, {
    baseUrl,
    apiKey: "$T3_GATEWAY_TOKEN",
    api: "openai-completions",
    models,
  });
}
"#;

pub const PI_T3_GATEWAY_EXTENSION_SOURCE: &str = r#"import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

function registerT3GatewayProvider(pi: ExtensionAPI) {
  const baseUrl = process.env["T3_GATEWAY_URL"];
  const name = process.env["T3_GATEWAY_PROVIDER"];
  const modelsJson = process.env["T3_GATEWAY_MODELS"];
  if (!baseUrl || !name || !modelsJson || !process.env["T3_GATEWAY_TOKEN"]) return;
  let models: unknown;
  try {
    models = JSON.parse(modelsJson);
  } catch {
    return;
  }
  if (!Array.isArray(models) || models.length === 0) return;
  pi.registerProvider(name, {
    baseUrl,
    apiKey: "$T3_GATEWAY_TOKEN",
    api: "openai-completions",
    models,
  });
}

export default function t3GatewayExtension(pi: ExtensionAPI) {
  registerT3GatewayProvider(pi);
}
"#;

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn exports_the_gateway_extension_filename_and_environment_names() {
        assert_eq!(
            PI_T3_GATEWAY_EXTENSION_FILENAME,
            "pi-t3-gateway-extension.ts"
        );
        assert_eq!(T3_GATEWAY_URL_ENV, "T3_GATEWAY_URL");
        assert_eq!(T3_GATEWAY_TOKEN_ENV, "T3_GATEWAY_TOKEN");
        assert_eq!(T3_GATEWAY_PROVIDER_ENV, "T3_GATEWAY_PROVIDER");
        assert_eq!(T3_GATEWAY_MODELS_ENV, "T3_GATEWAY_MODELS");
    }

    #[test]
    fn provider_snippet_reads_the_environment_and_registers_the_provider() {
        assert!(!PI_T3_GATEWAY_PROVIDER_SNIPPET.starts_with('\n'));
        assert!(
            PI_T3_GATEWAY_PROVIDER_SNIPPET
                .starts_with("function registerT3GatewayProvider(pi: ExtensionAPI) {\n")
        );
        assert!(PI_T3_GATEWAY_PROVIDER_SNIPPET.ends_with("}\n"));
        assert!(
            PI_T3_GATEWAY_PROVIDER_SNIPPET
                .contains(&format!("process.env[\"{T3_GATEWAY_URL_ENV}\"]"))
        );
        assert!(
            PI_T3_GATEWAY_PROVIDER_SNIPPET
                .contains(&format!("process.env[\"{T3_GATEWAY_PROVIDER_ENV}\"]"))
        );
        assert!(
            PI_T3_GATEWAY_PROVIDER_SNIPPET
                .contains(&format!("process.env[\"{T3_GATEWAY_MODELS_ENV}\"]"))
        );
        assert!(
            PI_T3_GATEWAY_PROVIDER_SNIPPET
                .contains(&format!("process.env[\"{T3_GATEWAY_TOKEN_ENV}\"]"))
        );
        assert!(
            PI_T3_GATEWAY_PROVIDER_SNIPPET
                .contains(&format!("apiKey: \"${T3_GATEWAY_TOKEN_ENV}\""))
        );
        assert!(PI_T3_GATEWAY_PROVIDER_SNIPPET.contains("api: \"openai-completions\""));
    }

    #[test]
    fn extension_source_imports_pi_snippet_and_default_exports_t3_gateway_extension() {
        let expected = format!(
            "import type {{ ExtensionAPI }} from \"@earendil-works/pi-coding-agent\";\n\n{}\nexport default function t3GatewayExtension(pi: ExtensionAPI) {{\n  registerT3GatewayProvider(pi);\n}}\n",
            PI_T3_GATEWAY_PROVIDER_SNIPPET
        );
        assert_eq!(PI_T3_GATEWAY_EXTENSION_SOURCE, expected);
    }
}

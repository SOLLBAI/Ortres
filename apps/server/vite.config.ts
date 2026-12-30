import "vite-plus/test/config";
import { defineConfig, mergeConfig } from "vite-plus";

import baseConfig from "../../vite.config.ts";

// The root config's `projects` route repo-root runs to package configs, including this one, and its
// workspace cache configuration is invalid on a package config.
const { projects: _rootTestProjects, ...baseTestConfig } = baseConfig.test ?? {};
const { run: _rootRunConfig, ...basePackageConfig } = baseConfig;

export default mergeConfig(
  { ...basePackageConfig, test: baseTestConfig },
  defineConfig({ test: { fileParallelism: false, hookTimeout: 120_000, testTimeout: 120_000 } }),
);

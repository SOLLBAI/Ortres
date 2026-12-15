import type { PackUserConfig } from "vite-plus/pack";

/**
 * V8 keeps the source of every loaded script for as long as it lives, at two bytes a character
 * once one character is outside Latin-1. Escaping those, and dropping JSDoc (the rest of the
 * non-ASCII text), keeps multi-MB bundles at one byte a character without minifying them.
 */
export const withOneByteSource = (config: PackUserConfig): PackUserConfig => {
  const output = config.outputOptions;
  if (typeof output === "function")
    throw new Error("withOneByteSource needs object outputOptions.");
  return {
    ...config,
    minify: {
      compress: false,
      mangle: false,
      codegen: { removeWhitespace: false, asciiOnly: true },
    },
    outputOptions: { ...output, comments: { legal: true, annotation: true, jsdoc: false } },
  };
};

import { fileURLToPath } from "node:url";
import { defineConfig } from "vitest/config";

export default defineConfig({
  // Skin tests import the skins' source, and the skins import the SDK by its package name.
  resolve: {
    alias: {
      "@bot-swarm/skin-sdk": fileURLToPath(
        new URL("./packages/skin-sdk/src/index.ts", import.meta.url),
      ),
    },
  },
  test: {
    environment: "happy-dom",
    setupFiles: ["packages/skin-sdk/tests/setup.ts"],
    include: [
      "packages/*/tests/**/*.test.{ts,tsx}",
      "apps/*/tests/**/*.test.ts",
    ],
  },
});

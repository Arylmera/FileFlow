import { defineConfig } from "vitest/config";
import react from "@vitejs/plugin-react";

// Apart from vite.config.ts, so the build of the app knows nothing about the tests.
export default defineConfig({
  plugins: [react()],
  test: {
    environment: "jsdom",
    include: ["src/**/*.test.{ts,tsx}"],
    setupFiles: ["src/test/setup.ts"],
    css: true, // a test reads App.css
    restoreMocks: true,
    maxWorkers: 2,
  },
});

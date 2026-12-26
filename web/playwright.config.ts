import { defineConfig, devices } from "@playwright/test";
import { CONTROLLER_CHANGES_PROJECT } from "./e2e/changes";

// These specs all create transactions in the Controller's single pending slot.
const controllerChanges = /(?:caddy|caddy-add-host|caddy-host-page|caddy-reverse-proxy|caddy-v2-fields|ingress-acl-changes|ingress-changes|ingress-gaps)\.spec\.ts$/;
// These specs save the same scanner settings.
const scannerSettings = /(?:scanner-saved-settings|settings-scanner)\.spec\.ts$/;
// A password change ends every session on the server, so this spec runs last and alone.
const endsAllSessions = /settings-password\.spec\.ts$/;
const chrome = devices["Desktop Chrome"];

export default defineConfig({
  testDir: "./tests/e2e",
  // On the slowest CI runner a passing test can take more than 30 s.
  timeout: 60_000,
  retries: 1,
  reporter: [["html", { outputFolder: "playwright-report", open: "never" }], ["list"]],
  use: {
    baseURL: process.env.PANOPTIKON_URL || "http://localhost:8080",
    // Recording every test takes almost half of the time on a slow runner. The
    // retry is recorded, so a test that fails once has a trace of its retry only.
    screenshot: "only-on-failure",
    video: "on-first-retry",
    trace: "on-first-retry",
    headless: true,
  },
  projects: [
    { name: "chromium", testIgnore: [controllerChanges, scannerSettings, endsAllSessions], use: chrome },
    { name: CONTROLLER_CHANGES_PROJECT, testMatch: controllerChanges, workers: 1, use: chrome },
    { name: "chromium-scanner-settings", testMatch: scannerSettings, workers: 1, use: chrome },
    {
      name: "chromium-ends-sessions",
      testMatch: endsAllSessions,
      dependencies: ["chromium", CONTROLLER_CHANGES_PROJECT, "chromium-scanner-settings"],
      use: chrome,
    },
  ],
});

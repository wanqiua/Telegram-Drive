import { defineConfig } from '@playwright/test';
import { createRequire } from 'node:module';

const require = createRequire(import.meta.url);
const { selectedProjects } = require('./scripts/e2e-build-provenance.cjs');
const activeProjects: string[] = selectedProjects();
const production = 'http://127.0.0.1:4174';
const development = 'http://127.0.0.1:4173';

// Tag the whole development spec; mixed specs tag only the fixture journeys.
// Both projects still discover every spec. Their complementary tag filters
// keep each original journey in exactly one mode.
const developmentTag = /@dev-fixture/;

export default defineConfig({
  testDir: './tests',
  fullyParallel: true,
  workers: 2,
  timeout: 60_000,
  forbidOnly: Boolean(process.env.CI),
  failOnFlakyTests: Boolean(process.env.CI),
  retries: process.env.CI ? 2 : 0,
  reporter: process.env.CI ? [['github'], ['html', { open: 'never' }]] : 'list',
  snapshotPathTemplate: '{testDir}/visual/__screenshots__/{arg}{ext}',
  expect: {
    toHaveScreenshot: {
      animations: 'disabled',
      maxDiffPixelRatio: 0.02,
    },
  },
  use: {
    browserName: 'chromium',
    colorScheme: 'dark',
    deviceScaleFactor: 1,
    locale: 'en-US',
    reducedMotion: 'reduce',
    trace: 'retain-on-failure',
    screenshot: 'only-on-failure',
    viewport: { width: 1280, height: 900 },
  },
  projects: [
    { name: 'production-journeys', grepInvert: developmentTag, use: { baseURL: production } },
    { name: 'dev-fixture', grep: developmentTag, use: { baseURL: development } },
  ],
  webServer: [
    ...(activeProjects.includes('production-journeys') ? [{
      command: 'node scripts/serve-e2e-production.cjs',
      url: production + '/_e2e/production-ready',
      reuseExistingServer: false,
    }] : []),
    ...(activeProjects.includes('dev-fixture') ? [{
      command: 'node scripts/serve-e2e-dev.cjs',
      url: development + '/',
      reuseExistingServer: false,
    }] : []),
  ],
});

import { defineConfig, devices } from '@playwright/test';

// Use a browser that is already on the machine, when one is named.
const chromium = { executablePath: process.env.CHROMIUM };

export default defineConfig({
  testDir: 'e2e',
  fullyParallel: true,
  retries: process.env.CI ? 1 : 0,
  reporter: process.env.CI ? 'github' : 'line',
  use: {
    baseURL: 'http://localhost:4173',
    trace: 'retain-on-failure',
  },
  projects: [
    {
      name: 'chromium',
      testIgnore: 'touch.spec.ts',
      use: { viewport: { width: 1440, height: 900 }, launchOptions: chromium },
    },
    {
      name: 'android',
      testMatch: 'touch.spec.ts',
      use: { ...devices['Pixel 7'], launchOptions: chromium },
    },
    {
      name: 'firefox',
      testIgnore: 'touch.spec.ts',
      use: { ...devices['Desktop Firefox'], viewport: { width: 1440, height: 900 } },
    },
    {
      name: 'webkit',
      testIgnore: 'touch.spec.ts',
      use: { ...devices['Desktop Safari'], viewport: { width: 1440, height: 900 } },
    },
    { name: 'iphone', testMatch: 'touch.spec.ts', use: { ...devices['iPhone 15'] } },
  ],
  webServer: {
    command: 'npm run build && npx vite preview --port 4173 --strictPort',
    url: 'http://localhost:4173',
    reuseExistingServer: !process.env.CI,
  },
});

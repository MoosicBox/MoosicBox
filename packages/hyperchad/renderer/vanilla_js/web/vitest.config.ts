import { defineConfig } from 'vitest/config';
import { playwright } from '@vitest/browser-playwright';

export default defineConfig({
    test: {
        projects: [
            {
                test: {
                    name: 'unit',
                    include: ['tests/unit/**/*.test.ts'],
                    environment: 'node',
                },
            },
            {
                test: {
                    name: 'browser',
                    include: ['tests/integration/**/*.test.ts'],
                    setupFiles: ['tests/setup.ts'],
                    browser: {
                        enabled: true,
                        // CI runners come with Chrome installed; using it avoids
                        // downloading Playwright's Chromium, whose CDN stalls
                        provider: playwright(
                            process.env.PLAYWRIGHT_CHANNEL
                                ? {
                                      launchOptions: {
                                          channel:
                                              process.env.PLAYWRIGHT_CHANNEL,
                                      },
                                  }
                                : {},
                        ),
                        instances: [{ browser: 'chromium' }],
                        headless: true,
                        screenshotFailures: false,
                    },
                    testTimeout: 30000,
                },
            },
        ],
    },
});

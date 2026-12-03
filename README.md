# DD-735 Before / After Screenshots

Synthetic fixture screenshots captured via Playwright (`mcr.microsoft.com/playwright:v1.64.1-noble`) in a temporary pod on the `droppen-dev` cluster namespace (deleted after capture).

- Surfaces: main screen top bar + alerts (`bar`), My Devices page top + alerts + device cards (`devices`)
- Viewports: desktop (`1440px`) and mobile (`390px`)
- Themes: `light` and `dark`
- Cases shown: named browser + named host, named browser + unnamed host fallback, password sign-in, sign-in method change, and pending passkey join (bare id, anti-spoofing)

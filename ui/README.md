# Desktop account menu

The main application ships a prebuilt Vue frontend. This small React island implements the supplied `UserProfileSidebar` and connects to the existing account controller; it does not own credentials or issue account commands itself.

## Paths and build

- Reusable component: `ui/components/ui/menu.tsx`; demo: `ui/components/ui/menu-demo.tsx`.
- `@/` resolves to `ui/`; `@/components/ui` and `@/lib/utils` match shadcn conventions.
- Styles: `ui/styles/account-menu.css`; tokens inherit the desktop theme.
- Runtime adapter: `ui/account-menu.tsx`; generated JS/CSS: `frontend/assets/linger-account-menu.*`.
- Controller and dialog lifecycle: `frontend/assets/linger-account.js` and `linger-auth.css`.

`components/ui` is the shared component source folder **inside the `ui` package**, rather than inside the prebuilt `frontend` directory. Tauri embeds that whole directory, so npm dependencies and editable React sources live outside it. Keeping the conventional folder and aliases lets future shadcn components resolve imports consistently.

```bash
cd ui
npm ci
npm run build:account-menu
```

The build runs strict TypeScript checking, bundles React/Motion/Lucide locally with esbuild, then compiles Tailwind 3 utilities. Commit generated assets and the lockfile together with source changes. No CDN scripts or external stock photos are required: the menu uses the application's bundled avatar. Motion respects reduced motion.

This package supplies React, TypeScript, Tailwind, `cn`, and `components.json` through [shadcn's manual setup](https://ui.shadcn.com/docs/installation/manual). Tailwind preflight is disabled and utilities are scoped under `.linger-account-menu-root` and `.linger-preview-rail-root`, preserving the existing Vue page's styles. Components needing extra tokens should define them in the scoped stylesheet.

For a separate new Vite project, start with `npm create vite@latest my-ui -- --template react-ts`, follow the [shadcn Vite setup](https://ui.shadcn.com/docs/installation/vite) to install/configure Tailwind and the `@` alias, then run `npx shadcn@latest init`. The current package already contains its manual configuration; rerunning initialization is unnecessary.

## Production behavior

The trigger shows only a 32px avatar in a 40px circular button in the bottom-left sidebar footer; hover or keyboard focus reveals the current account label and email. The session list reserves space for it. The profile header uses the current account's local label and email, or a logged-out state. The compact main card is approximately 240 × 207 CSS pixels, with a 32px avatar. It contains “账号”, “设置” and logout, with no explanatory footer below logout. Hovering, clicking or pressing Right on “账号” opens the saved-account submenu; “增加账号” is the last item in that list. On narrow screens the list expands inline. Left/Esc closes the submenu and returns focus to its parent; another Esc closes the profile card. A short pointer grace period lets the mouse cross the gap into the submenu. Settings uses the existing `linger:open-settings` event.

Saved accounts select through `mobile_account_switch`. Registration, reauthentication, notes, recovery, removal and logout keep their existing controller paths. The main card closes on an outside click and restores the actual opener. The native dialog supplies modal focus containment. A ResizeObserver keeps the trigger inside the sidebar. In the collapsed state, the trigger sits at the lower-left corner of the window.

The controller passes only account metadata and callbacks to React. It remains responsible for revision checks, busy state and backend errors. Failed switching retains the source account. No demo orders/favorites links or placeholder logout alerts are included in the production menu.

Validation: `tools/auth-gate-smoke.cjs` covers account operations, submenu behavior and menu interactions; `tools/account-profile-menu-smoke.cjs` checks the shipped Vue page with all seven themes, sidebar footer bounds, submenu bounds, real settings drawer, composer clearance, narrow bounds and reduced motion. Both run isolated Chrome, never native WebView viewport emulation.

## Collapsed desktop session rail

The shared component and its vertical/horizontal demo live in
`components/ui/preview-rail.tsx` and `components/ui/preview-rail-demo.tsx`.
The same `build:account-menu` command also bundles the session rail adapter
from `session-rail.tsx` into the desktop React asset. The desktop-specific
layout lives in `frontend/assets/linger-sidebar.css` at the repository root.

The Vue sidebar supplies its visible sessions, current selection and status
to the rail and handles session selection through its existing callback.
The preview opens beside the tick on hover or keyboard focus and stays
within the window. Short rails center vertically, and long rails scroll above
the account trigger. The current tick uses the theme accent at the resting
tick size. Unread and replying dots appear beside other sessions.

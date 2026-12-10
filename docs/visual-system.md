# Sigiro visual system

The shared source is `styles/sigiro-theme.css`. Dashboard `app/globals.css` and marketing `www/theme.css` adapt those semantic tokens to their existing components. Avoid independent route palettes or interaction implementations: dashboard controls, menus, selects, dialogs and waterfall interactions remain ui-sdk primitives.

## Public reference

This is an independent implementation informed by the rendered public Clean reference at affectUI, not an installation or reconstruction of paid components:

- https://www.affectui.com/screens/app-shell-flat
- https://www.affectui.com/blocks/metrics-dashboard
- https://www.affectui.com/components/data-table
- https://www.affectui.com/components/trace-waterfall

Live observations: Inter typography; 256px library navigation; neutral dark shell `#0c0c0d` and canvas `#121213`; 18px inset main-frame corners; light canvas `#fcfcfc` and shell `#f5f5f5`; public table preview uses 13px text, 36px header and 40px data rows. These measurements describe specific rendered examples, not universal component requirements. Reference previews can be scaled inside the public library page.

The dashboard maps this hierarchy to real telemetry: a workspace/navigation rail, inset application frame, route controls, service-health section heading, compact KPIs, a primary request chart and secondary latency/log charts. Its five KPIs and telemetry series intentionally differ from the reference sales demo. The Overview composition is capped at 1120px; data exploration routes retain their available workspace width. Mobile uses a wrapping navigation row, scrollable route links, two-column KPI cards and stacked charts.

Inter 400/500/600/700 Latin WOFF2 files are shared local build assets in `styles/fonts/`; their SIL Open Font License is adjacent. Relative CSS asset imports let both builds fingerprint and serve fonts without a third-party runtime dependency. Verify actual `document.fonts.ready`, loaded font faces and computed text styles rather than merely inspecting declarations.

## Validation

From `dashboard/`, with the local UI/API/OTLP previews already running:

```sh
pnpm exec tsc --noEmit
node --test tests/trace-waterfall.test.mjs tests/explorer-state.test.mjs tests/value.test.mjs tests/time-window.test.mjs
UI_ORIGIN=http://127.0.0.1:21995 SIGIRO_UI_EVIDENCE=../.gridlines/visual-system node tests/visual-system-real-browser.mjs
```

The visual-system sweep covers Overview, Logs, Traces, Profiles and SQL at 1440/390 widths in light/dark. It waits for fonts, checks document overflow, asserts an empty axe violation list, and captures screenshots plus the workspace menu. This is not exhaustive interactive coverage. The separate real-browser trace suite checks streaming, mobile waterfall/inspector, keyboard/focus, state retention and reduced motion; the asynchronous profile-label suite checks late select options.

Use only explicitly synthetic data in local evidence. A populated screenshot must wait for actual chart marks after asynchronous query and animation completion; a ready page or successful navigation alone does not establish a rendered chart. Do not hide long durations, fabricate deltas, or equate synthetic timing with production performance.

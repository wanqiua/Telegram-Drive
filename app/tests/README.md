# Browser end-to-end tests

Run `npm run test:e2e` (or `npm test`) from `app/`. Install Chromium first with
`npx playwright install chromium`; CI uses `--with-deps`. Failed runs retain a
screenshot and Playwright trace. CI also writes `playwright-report/`.
CI keeps diagnostic retries, but a test that only passes on retry still fails the run.

The joint entry point builds with `build:verify`, saves input/output SHA-256 proof
under `node_modules/.cache` and runs both projects. `production-journeys` serves
the verified `dist` at loopback 4174; `dev-fixture` serves Vite at loopback 4173.
Neither service reuses an existing instance. Missing, stale or modified output
is an explicit failure. No test-only proof or fixture enters the production build.

Use `npm run test:e2e:prepare` followed by `npm run test:e2e -- --prepared`
to reuse exactly the current verified artifacts. Add `--project=production-journeys`
or `--project=dev-fixture` for an independent mode; a development-only run needs
no production build. `--list` discovers both projects without building or serving.

All original 267 journeys remain assigned once (214 production, 53 development).
DEV gallery/a11y pages, source-module fixtures and source-load failure recovery
carry `@dev-fixture`; ordinary app journeys default to production. Mixed specs
tag individual registrations. `release-site.spec.ts` keeps its explicit 4173
mirror origin in the development project. The built language-catalog journey
shares the production server and still exercises every canonical language and
its existing failure/recovery controls. See [TESTING.md](../../TESTING.md) for
the complete mode inventory and host/device coverage boundaries.

`e2e/` drives the real app entry point and provider tree through authentication,
account retry and stale-result rejection, folder loading, sign-out recovery,
settings persistence, and image preview. Native commands and external services
are replaced at the Tauri boundary with deterministic browser fixtures. Assertions
check visible results after user actions, with boundary call inspection for
forbidden actions such as foreign-account queue operations or premature logout
cleanup. No real Telegram account, credential store or application
installer is contacted.

`visual/` retains the existing browser journeys for Android layout/navigation and
transfers, workspace collections and media galleries, storage cleanup, collision
choices, confirmation dialogs, accessibility and snapshots.
Some of these mount a development-only feature fixture rather than the whole app;
they supplement the complete app journeys and are not native-device E2E proof.

These browser runs do not establish native SQLite/locking behavior, cryptographic
correctness, real Telegram transfer reliability,
Android lifecycle/Keystore behavior. Those require the native E2E suite plus isolated device acceptance.
Do not replace missing native coverage with another browser stub or claim that a
passing browser suite proves the entire system defect-free.

New regression coverage should exercise an observable user journey. Keep build,
type, localization, configuration-policy and dependency checks as static validation;
do not introduce another unit runner or isolated function assertion suite.

## Consolidated browser journeys

| Former standalone coverage | Owning journey | Checks to retain |
| --- | --- | --- |
| All presets and Default Dark border (two registrations) | `settings-themes.spec.ts` base modes and presets | All 15 stable IDs, selected state, label contrast, Default Dark border and Sky after reload. Exercise manual Performance Mode on and off, plus the OS reduced-motion setting. |
| OS preference changes with a saved-off manual setting (one registration) | `motion-policy.spec.ts` saved Performance Mode | Wait two animation frames and verify the saved-off switch, persistence after restart and the separately exercised manually toggled-off state. |
| Rapid settings categories and immediate dismissal (one registration) | `settings-themes.spec.ts` rapid categories and nested explanation | Check exiting panes, input release on Done, reopening, Escape, nested explanation dismissal and return focus. |

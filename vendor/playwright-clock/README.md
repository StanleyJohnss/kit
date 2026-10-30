# Playwright clock 1.63.0

`clock.js` is the injected clock of Playwright 1.63.0 by Microsoft, unmodified: the string
`source` of `packages/playwright-core/src/generated/clockSource.ts`, which the npm package
playwright-core 1.63.0 carries on line 12023 of `lib/coreBundle.js`, unescaped. `kit shot`,
`kit probe`, `kit site check` and `kit render` embed it in the binary and run it in a page for
`--clock` and `[page] clock`, as Playwright's `clock.setFixedTime` does: kit wraps it the way
Playwright's `server/clock.ts` does (`module.exports.inject()(globalThis, browserName)` into
`globalThis.__pwClock`) and then calls `controller.setFixedTime`.

Playwright is under the Apache License 2.0 ([LICENSE](LICENSE), [NOTICE](NOTICE)). Its source is
at https://github.com/microsoft/playwright. To update it, take the same string from the new
version's `lib/coreBundle.js` (search for `clockSource.ts`), replace `clock.js`, `LICENSE` and
`NOTICE`, and change the version here.

# Repository Agent Rules

## Testing (mandatory)

- Everything in this project must be covered by autotests.
- Autotests must be working and correct. A test is considered working and correct only when it has been proven to fail for the right reason (red/green). A test that can never fail, or that always passes regardless of behavior, is not a working test and must not be kept.
- Prefer meaningful assertions over placeholders or tautologies. Tests must catch real regressions.
- When fixing a bug, add or adjust a test that fails before the fix and passes after it.
- Before committing test changes, run `scripts/verify-tests.ps1`. It mutates each guard, proves the test goes red, restores the source, and proves it goes green. A test that stays green under its mutation is not a working test.
- Keep tests deterministic: no flaky timing, no required external network/services unless explicitly isolated.

## Project rules

- Follow `CONTRIBUTING.md` (English, Conventional Commits, GPL-3.0-only).
- Do not bump version or publish a release unless explicitly requested.
- Keep `.dev-diary/` local and gitignored.
- While an action is in progress (stop/start/restart/create/remove/install/sync), every action button must be disabled. Never show a "Create container" prompt from a transient Docker snapshot during that action. Reuse the app's busy state (`pending_action`, install/sync flags) for every new button.
- Changing a preset stages the config for the Save buttons and shows a restart prompt on the Overview; it must not recreate or restart the container automatically.
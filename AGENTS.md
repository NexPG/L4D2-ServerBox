# Repository Agent Rules

## Releases (mandatory)

- Never create a tag, GitHub release, or upload release assets unless the user explicitly asks for a release in the current turn.
- A request to bump the version, build an artifact, or prepare release notes is not permission to publish.
- If the user has not said "publish" or "release", stop and ask.

## Changelogs and release notes

- Do not include commit hashes or commit numbers in changelogs or release notes.
- Do not ask for feedback, stars, test reports, or "let us know" in changelogs or release notes.
- Describe the changes only.

## Testing (mandatory)

- Everything in this project must be covered by autotests.
- Cover every new behavior and bug fix in the same change, not as a follow-up. Aim for full coverage of user-visible behavior so the product stays high quality and regressions are caught early.
- When a behavior is hard to test directly (UI, Docker, timing), extract the decision or formatting into a pure function and test that instead of leaving the behavior untested.
- Autotests must be working and correct. A test is considered working and correct only when it has been proven to fail for the right reason (red/green). A test that can never fail, or that always passes regardless of behavior, is not a working test and must not be kept.
- Prefer meaningful assertions over placeholders or tautologies. Tests must catch real regressions.
- When fixing a bug, add or adjust a test that fails before the fix and passes after it.
- Before committing test changes, run `scripts/verify-tests.ps1`. It mutates each guard, proves the test goes red, restores the source, and proves it goes green. A test that stays green under its mutation is not a working test.
- Keep tests deterministic: no flaky timing, no required external network/services unless explicitly isolated.

## Project rules

- Follow `CONTRIBUTING.md` (English, Conventional Commits, GPL-3.0-only).
- Do not bump the version or publish a release, tag, or release asset unless explicitly requested.
- Keep `.dev-diary/` local and gitignored.
- While an action is in progress (stop/start/restart/create/remove/install/sync), every action button must be disabled. Never show a "Create container" prompt from a transient Docker snapshot during that action. Reuse the app's busy state (`pending_action`, install/sync flags) for every new button.
- Changing a preset stages the config for the Save buttons and shows a restart prompt on the Overview; it must not recreate or restart the container automatically.
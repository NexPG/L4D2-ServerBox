# Contributing & Project Rules

## Language

**Everything in this repository is in English**: source code, identifiers,
comments, documentation, UI strings, issue titles, pull requests and commit
messages. The only exception is the local, gitignored `.dev-diary/` folder,
which is personal working notes and is never published.

## License header

All new source files must carry the GPL-3.0 notice:

```text
// Copyright (C) 2026 NexPG
// SPDX-License-Identifier: GPL-3.0-only
```

Use the appropriate comment syntax per language. Do not add "or later" —
this project is GPL-3.0-only.

## Commits: Conventional Commits (mandatory)

Format:

```text
<type>(<optional scope>): <short imperative description>

[optional body]

[optional footer(s)]
```

Rules:

- Subject in English, imperative mood, lowercase start, max 72 characters,
  no trailing period.
- One logical change per commit.
- Breaking changes use `!` after type/scope **and** a `BREAKING CHANGE:` footer.

Allowed types:

| Type | Use for |
| --- | --- |
| `feat` | New user-facing feature |
| `fix` | Bug fix |
| `docs` | Documentation only |
| `style` | Formatting only (no behaviour change) |
| `refactor` | Code restructuring without behaviour change |
| `perf` | Performance improvement |
| `test` | Adding or fixing tests |
| `build` | Build system / dependency changes |
| `ci` | CI configuration changes |
| `chore` | Maintenance, repository bootstrap, miscellaneous |

Suggested scopes: `core`, `docker`, `addons`, `config`, `ui`, `tauri`, `docs`,
`ci`, `deps`, `release`, `server-image`.

Examples:

```text
feat(addons): sync enabled VPKs from local game folder
fix(docker): handle Docker Desktop not running
docs: add architecture overview
refactor(core)!: change server profile schema
```

Merge strategy: squash merges on GitHub; the squashed commit message must also
follow Conventional Commits. Rebase feature branches onto `main` before PR.

## Branches

- `main` — protected, always buildable, tagged releases only.
- `feat/<short-slug>`, `fix/<short-slug>`, `docs/<short-slug>`, `chore/<short-slug>`.

## Code quality

- Rust: `cargo fmt --all` and `cargo clippy --all-targets -- -D warnings` must pass.
- TypeScript: Prettier + ESLint must pass (`npm run lint`, `npm run format:check`).
- Tests: `cargo test --workspace` must pass.
- Never commit secrets, real RCON passwords, Steam tokens, or personal paths.
- Keep the developer diary out of git - it is ignored intentionally.

## Testing rules (mandatory)

- **Everything must be covered by autotests.** New behavior and bug fixes must ship with tests; existing untested behavior should get tests when touched.
- **Autotests must be working and correct.** A test is considered working and correct only when it has been proven to fail for the right reason (red/green). A test that can never fail, or that always passes regardless of behavior, is not a working test and must not be kept.
- **Prefer meaningful assertions.** Tests must assert observable behavior, outputs, state changes, or errors. Do not write placeholder, tautological, or snapshot-only tests that cannot catch regressions.
- **Keep tests deterministic.** Avoid timing flakiness, external network dependencies, and machine-specific assumptions unless explicitly isolated and justified. Use fixtures, temp dirs, and mocks/fakes where appropriate.
- **Prove regressions.** When fixing a bug, add or adjust a test that fails before the fix and passes after it.
- **Prove the test can fail.** Run `scripts/verify-tests.ps1` before committing test changes. It mutates each guard, requires the targeted test to go red, restores the source, and requires it to go green.

## Pull requests
3. Keep commits clean — squash fixup commits before requesting review.

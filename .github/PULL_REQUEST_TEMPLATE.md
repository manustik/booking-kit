## Summary

<!-- What does this PR change and why? -->

## Related issue

<!-- Closes #123 / Refs #456 -->

## Type of change

- [ ] Bug fix (non-breaking)
- [ ] Feature (non-breaking)
- [ ] Breaking change (public API or behaviour)
- [ ] Documentation, CI or tooling only

## Checklist

- [ ] I read `CONTRIBUTING.md` and my change follows the ground rules.
- [ ] Commits are signed off under the DCO (`git commit -s`).
- [ ] Tests added or updated; store changes pass `booking-conformance`.
- [ ] `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`,
      `cargo test --workspace` and docs with `RUSTDOCFLAGS="-D warnings"` pass locally.
- [ ] Docs updated (`docs/*.md`, rustdoc) when behaviour or public API changed.
- [ ] PR title follows Conventional Commits (release-plz generates `CHANGELOG.md` from it).
- [ ] No secrets, credentials, personal data or `unsafe` were introduced.
- [ ] If the public API changed: semver impact and migration notes are described above.

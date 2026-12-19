## Summary

What does this PR change and why?

## Type

- [ ] Bug fix
- [ ] Feature / capability
- [ ] Docs / packaging / CI
- [ ] Refactor / tests only

## Tests run

- [ ] `cargo fmt --check`
- [ ] `cargo clippy --all-targets -- -D warnings`
- [ ] `cargo test --locked`
- [ ] `./target/release/uh eval --json`
- [ ] Manual smoke (describe):

## Checklist

- [ ] Added/updated tests for behavior changes (offline, scripted servers, temp dirs)
- [ ] Updated README / docs / CHANGELOG / AIB as needed
- [ ] No real API keys, secrets, or personal machine paths added
- [ ] Trust/sandbox/approval behavior considered and documented if changed
- [ ] Dashboard JS syntax checked (`node --check` on extracted script) if UI changed

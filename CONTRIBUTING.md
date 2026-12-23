# Working on Brain

Run `nix develop` for the pinned tools. Without Nix, use Rust 1.91+ with
rustfmt and Clippy, a C compiler, Git, Node 24+, Java 21 and curl.

```sh
scripts/setup-hooks    # optional, enables this clone's pre-commit hook
scripts/check          # format check, Clippy, Rust and Pi tests, then TLC
```

The hook checks staged files and skips TLC. The first full run downloads
the checksum-verified TLC jar. Use `cargo fmt` and `nix fmt` to format.
Limits, lifetimes, recognized phrases and the text of the contract live in
`src/policy.rs`. After changing one, regenerate `docs/contracts.md` with
`BRAIN_BLESS=1 cargo test --test policy`. A test that proves a clause carries
a `// policy: <id>` comment.

Stage new files before running `nix flake check` for the release build,
packaged CLI and Home Manager activation tests.

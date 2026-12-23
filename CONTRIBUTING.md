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

## Publishing a release

Run `cargo publish --locked --dry-run` from a clean checkout and check that
the repository secret `CARGO_REGISTRY_TOKEN` can publish the crate. Push
the release commit to main, then push a tag of the form `vX.Y.Z` matching
the version in `Cargo.toml`.

The Release workflow checks all four archives before publishing to GitHub
Releases and crates.io in separate jobs. Keep the Rust target triple in
each archive name and the executable named `brain` at its root so mise can
select and run it.

Once the release is available, check the install in a clean mise environment
with `mise use -g github:thehumanworks/brain` and `mise exec -- brain --version`.

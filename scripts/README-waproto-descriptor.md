# Waproto descriptor preparation experiment

Run from the repository root before the first offline build:

```text
rustc scripts/prepare-waproto-descriptor.rs -o /tmp/foundation-prepare-waproto-descriptor
/tmp/foundation-prepare-waproto-descriptor
```

The tool downloads the fixed crates.io package, checks the package license and
the descriptor SHA-256, and writes only the generated descriptor into an
ignored local resource. The build checks the descriptor hash and requires a
single registry-sourced waproto 0.8.0 in the lockfile. The build itself does
not access the network. This is an experiment and still requires integration
with the dependency migration and its release/build workflows.

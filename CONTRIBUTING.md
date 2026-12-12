# Contributing

Before opening a pull request, run the lint and dependency policy checks:

```bash
cargo clippy --workspace -- -D warnings
cargo deny check
```

The build requires GTK4, libadwaita, Blueprint Compiler, and `glib-compile-resources`.

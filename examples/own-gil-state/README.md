# Packet counts in two interpreters

Two logical nodes in one process store packets by ID. Each node imports the same Rust extension in its own interpreter. The extension holds one Python dictionary per module instance. Packet IDs and values are integers. Both nodes can store packet 1 with different values. The caller reads the size of each dictionary as an integer. [Example](packet_counts.py) · [Rust extension](../../tests/test_utils/owned_state.rs)

## Run it

Use a conventional CPython 3.14 build and Cargo. From the PyO3 repository root, run the following in PowerShell. This creates an importable extension in the example's build directory for this Python session.

```powershell
$env:PYO3_PYTHON = (py -3.14 -c "import sys; print(sys.executable)")
$target = "examples/own-gil-state/target"
cargo build --manifest-path examples/own-gil-state/Cargo.toml --target-dir $target
Copy-Item "$target/debug/owned_state.dll" "$target/debug/owned_state.pyd"
$env:PYTHONPATH = (Resolve-Path "$target/debug").Path
& $env:PYO3_PYTHON examples/own-gil-state/packet_counts.py
```

On Linux or macOS, build an importable `owned_state.so` for the same Python. Set `PYTHONPATH` to its containing directory, then run `python3.14 examples/own-gil-state/packet_counts.py`. [Platform-specific build instructions](../../guide/src/building-and-distribution.md#manual-builds)

```text
Packet counts before restart: A has 1 and B has 2.
Packet counts after A restarts: A has 0 and B has 2.
Packet counts after the next delivery: A has 1 and B has 3.
```

Closing A destroys its interpreter. Its replacement imports a new module instance. B stays alive through both operations. Each call runs on the calling thread. This example checks module state across a restart. [CPython interpreter API](https://docs.python.org/3.14/library/concurrent.interpreters.html#interpreter-objects)

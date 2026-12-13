# Verify module state across an interpreter restart

The restart test creates two CPython interpreters in one process. Each has its own global interpreter lock (GIL) and imports the same small Rust extension. Each module instance owns one Python object. The test destroys the first interpreter, checks that its module was freed, then creates a replacement. The second interpreter must still return the exact object it held before the restart.

## Run the checks

From the PyO3 checkout, select a conventional CPython 3.12, 3.13, or 3.14 installation with development libraries. On Windows, put its directory first on the DLL search path. For a standard Python 3.13 installation, run these PowerShell commands.

```powershell
$env:PYO3_PYTHON = Join-Path $env:LOCALAPPDATA 'Programs\Python\Python313\python.exe'
$env:PATH = "$(Split-Path -Parent $env:PYO3_PYTHON);$env:PATH"
cargo test -p pyo3 --test test_subinterpreter_state
cargo test -p pyo3 --test test_subinterpreter_import
```

Expect **one passed test from each command**. Each test owns the Python runtime in its own executable. A result of `0 passed` means the selected build skipped the case. Leave Python assertions enabled.

## What to look for

The first command exercises every row below. The Rust test manages interpreter lifetimes. The Python checks run inside the selected interpreter. [Restart test](test_subinterpreter_state.rs) · [Python checks](test_utils/subinterpreter_state.py)

| Edge case | How the test checks it |
| --- | --- |
| Two live interpreters | Give the first object the label `first` and the second `survivor`. Revisit both and check each object's identity and label. |
| Initialization fails | A factory raises `ValueError`. The caller sees that error and can try again on the same module. |
| Initialization calls itself | A factory asks for the same value before it has finished. The inner call raises `RuntimeError`. A later independent call succeeds. |
| Repeated lookup | Count successful factory calls. Two requests return the same object after exactly one successful call. Importing the module again also returns the original module. |
| One interpreter ends | Count module destructor calls in Rust. The count rises from zero to one when the first interpreter ends. Read the survivor's object before creating the replacement. |
| Repeated restart | Create and destroy two replacements in succession. Each starts empty, accepts its own label, and leaves the survivor's object intact. |
| Two modules in one interpreter | Keep the original module alive, remove its import-cache entry, and import again. The second module gets a separate value. |
| The module owns the last reference | Drop the caller's reference, run garbage collection, and read the same object back through the module. |
| The value points back to the module | Make a reference cycle, release both objects, and run garbage collection. Weak references to both must report that the objects are gone. |
| The stored value is `None` | Store `None`, then supply a factory that would raise if called. The second lookup returns `None`. |

The second command checks ordinary `#[pymodule]` extensions. On the builds above, a checked shared-GIL interpreter tries the first import before the main interpreter has used the extension. The main interpreter then imports it and stores a marker. Checked shared-GIL, own-GIL, and unchecked shared-GIL interpreters each try twice. Every rejected import must raise `ImportError`, leave the import cache empty, and skip the Rust initializer. The main module still has its original marker and its initializer has run once. Finally, the test removes the main import-cache entry, makes the next Rust initializer raise `ValueError`, and retries. The error must reach Python, the failed module must leave the import cache, and the retry must return a fresh module. [Import test](test_subinterpreter_import.rs)

## What the result covers

The positive fixture registers a built-in extension using CPython's multi-phase module definition. Its Python-callable function uses PyO3 and stores one owned reference in CPython's per-module memory. The module tells the garbage collector how to visit and release that reference. The low-level declaration applies only to this fixture. [CPython module isolation](https://docs.python.org/3.14/howto/isolating-extensions.html)

Ordinary PyO3 modules declare their restriction through CPython's module slot on supported builds. A separate owner check covers imports when an embedder disables the slot check. After one interpreter claims the module, another receives an import error. The legacy Windows stable ABI targeting Python 3.9 lacks the interpreter-ID check used here. General extension opt-in, foreign-thread attachment, deferred reference release, free-threaded builds, and the Python 3.15 export path need separate runtime coverage.

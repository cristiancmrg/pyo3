# Verify an own-GIL extension

The `owned_state` example is a Rust extension declared with `#[pymodule(unsafe(own_gil))]`. Each imported module owns one Python object. That object can hold many fields. The library also has one Rust integer shared by all its module instances. The tests check each kind of state before and after an interpreter ends. [Extension source](test_utils/owned_state.rs) · [Build manifest](../examples/own-gil-state/Cargo.toml) · [Opt-in contract](../guide/src/module.md#an-audited-module-with-its-own-gil)

## Run on Windows

From the PyO3 repository root, open PowerShell. Select a conventional CPython 3.12, 3.13 or 3.14 installation with its development libraries. This example selects 3.13 with the Windows Python launcher. You can also set `PYO3_PYTHON` to the full path to your Python executable.

```powershell
$env:PYO3_PYTHON = py -3.13 -c "import sys; print(sys.executable)"
$env:PATH = "$(Split-Path -Parent $env:PYO3_PYTHON);$env:PATH"
Remove-Item Env:PYO3_TEST_OWN_GIL_EXTENSION_DIR -ErrorAction SilentlyContinue
cargo test -p pyo3 --test test_subinterpreter_state --test test_subinterpreter_callbacks --test test_subinterpreter_import
```

Cargo tests the registered built-in extension, callback ownership and the import restriction for ordinary modules. Each of the three test binaries must report one passing test on a supported build. A count of zero means the corresponding cases did not run. Leave Python assertions enabled so CPython executes the checks inside each interpreter.

To repeat the state and restart checks with the same Rust extension loaded from disk, build the example and give the state test its import directory. On Windows, Python imports the compiled DLL with a `.pyd` filename. The test verifies the loader and must again report one passing test.

```powershell
$target = Join-Path $PWD 'target/own-gil-example'
cargo build --manifest-path examples/own-gil-state/Cargo.toml --target-dir $target
Copy-Item "$target/debug/owned_state.dll" "$target/debug/owned_state.pyd" -Force
$env:PYO3_TEST_OWN_GIL_EXTENSION_DIR = Join-Path $target 'debug'
try {
    cargo test -p pyo3 --test test_subinterpreter_state
} finally {
    Remove-Item Env:PYO3_TEST_OWN_GIL_EXTENSION_DIR
}
```

## Module state, retry, and cleanup

The Rust test controls when interpreters start and end. The Python assertions run inside each interpreter. [Lifecycle test](test_subinterpreter_state.rs) · [Python checks](test_utils/subinterpreter_state.py)

| Case | How to tell it works |
| --- | --- |
| Two live interpreters | Store objects labelled `first` and `survivor`. Each interpreter retrieves its own original object and label. |
| Repeated reads | Two requests run the successful factory once. An ordinary reimport returns the original module. |
| Failed factory | A factory raises `ValueError`. Python receives that error. The same module can try again. On builds that unwind, a Rust factory in the helper module also panics. Python receives `BaseException` and the slot accepts a retry. |
| Recursive or overlapping factories | A factory calls back into its own slot. Separately, a Python thread pauses inside a factory while another thread requests the value. The competing request gets `RuntimeError`. After the first thread finishes, both callers can retrieve the published value. |
| Wrong module definition | Pass the example module to a helper that requests another extension's native storage. It gets `TypeError`. Direct wrapping of the helper's own registered module returns its current interpreter's instance. |
| Teardown | Put a Rust drop marker on the first stored value. Its count rises from zero to one when the first interpreter ends. Check the survivor's object before creating a replacement. |
| Two successive restarts | Each replacement starts empty and creates a new value. The survivor still returns its original object after both replacements exit. |
| Failed extension import | Temporarily remove the default factory used by the real Rust module initializer. Import raises `AttributeError` and leaves no cache entry. Restore the factory and import again. The new module works and the original instance remains usable. |
| Separate modules in one interpreter | Keep the original module alive and import a second instance after removing the import-cache entry. Each owns a different value. |
| Last reference and cycles | Release the caller's reference and collect garbage. The module still returns the same value. Then point that value back to its module, release both, and collect again. Weak references show that both objects were released. |
| Default and empty-looking values | Calling without a factory creates a namespace. A factory returning `None` runs once. Later requests return the cached `None`. |

## Handoff and sharing variables

A Rust producer sends a target interpreter ID, an optional signed integer, and a reply channel. The thread that owns the interpreters calls Python. It copies the integer result into the reply and releases the Python reference before switching interpreters. The test uses CPython's interpreter IDs to distinguish a live interpreter from a replacement. [Handoff test](test_utils/subinterpreter_handoff.rs)

| Case | Expected observation |
| --- | --- |
| Copy a value between interpreters | The first interpreter's list sums to `-1`. Send that sum to the survivor and add `43` there. The survivor's list sums to `42`. The source still sums to `-1`. |
| Copy into a replacement | Its new list starts empty. Copy the survivor's `42` and add `43`. The replacement reads `85` and the survivor still reads `42`. |
| Address an ended interpreter | The producer receives an error for the retired ID. A following request to a live interpreter succeeds. Both replacement generations exercise this check. |
| Deliberately share Rust data | One interpreter adds `10` to the library's atomic counter and the other adds `32`. Both live interpreters and both replacements read `42`. Python lists stay in their own module's storage. |

## Callback and ordinary-module controls

The callback test leaves a main-interpreter object awaiting release after an unattached Rust thread drops its handle. Subinterpreter callbacks detach, resume, and exit. The object's weak reference stays live until a main-interpreter callback drains the queue. A bad integer argument raises `TypeError`. On builds that unwind, a Rust panic reaches Python with its original message as `PanicException` in the main interpreter and the built-in `BaseException` in an opted-in subinterpreter. [Callback test](test_subinterpreter_callbacks.rs)

The ordinary import test checks extensions that use the default `#[pymodule]` declaration. Strict interpreters reject the import before the Rust initializer runs. Once the main interpreter owns an ordinary module, a second interpreter with compatibility checks disabled also rejects it. The main interpreter keeps its original value and can retry a deliberately failed import. The legacy Windows stable ABI targeting Python 3.9 lacks the interpreter-ID check used for this fallback. [Import test](test_subinterpreter_import.rs)

The tested opt-in targets conventional CPython 3.12–3.14 with the full C API. It requires an audit of every callback and dependency. Foreign-thread attachment and detached release of subinterpreter-owned Python objects need separate ownership support. [CPython module isolation](https://docs.python.org/3.14/howto/isolating-extensions.html)

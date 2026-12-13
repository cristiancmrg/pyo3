#![cfg(all(
    feature = "macros",
    not(any(Py_LIMITED_API, PyPy, GraalPy, RustPython))
))]

use std::ffi::CStr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

#[cfg(Py_3_12)]
use pyo3::ffi;
use pyo3::prelude::*;

#[path = "test_utils/subinterpreters.rs"]
mod subinterpreters;

static INITIALIZATIONS: AtomicUsize = AtomicUsize::new(0);
static FAIL_NEXT_IMPORT: AtomicBool = AtomicBool::new(false);

#[pyfunction]
fn wrap_guarded_module(py: Python<'_>) -> Py<PyModule> {
    pyo3::wrap_pymodule!(guarded_extension)(py)
}

#[pymodule]
fn guarded_extension(module: &Bound<'_, PyModule>) -> PyResult<()> {
    INITIALIZATIONS.fetch_add(1, Ordering::Relaxed);
    if FAIL_NEXT_IMPORT.swap(false, Ordering::Relaxed) {
        return Err(pyo3::exceptions::PyValueError::new_err(
            "initializer failed",
        ));
    }
    module.add_function(wrap_pyfunction!(wrap_guarded_module, module)?)
}

const CHECK_REJECTION: &CStr = cr#"
import sys
for attempt in range(2):
    try:
        import guarded_extension
    except ImportError as error:
        assert 'subinterpreter' in str(error), str(error)
    else:
        raise AssertionError('ordinary PyO3 module loaded in a subinterpreter')
    assert 'guarded_extension' not in sys.modules
"#;

#[test]
fn ordinary_module_rejected_before_its_initializer_runs() -> Result<(), String> {
    pyo3::append_to_inittab!(guarded_extension);
    let runtime = subinterpreters::Runtime::initialize();
    #[cfg(Py_3_12)]
    let checked_shared = || ffi::PyInterpreterConfig {
        gil: ffi::PyInterpreterConfig_SHARED_GIL,
        ..ffi::_PyInterpreterConfig_INIT
    };

    // A checked interpreter must reject the module even when it imports first.
    #[cfg(Py_3_12)]
    {
        let first = runtime.new_interpreter(checked_shared())?;
        first.run(CHECK_REJECTION)?;
        assert_eq!(INITIALIZATIONS.load(Ordering::Relaxed), 0);
    }

    runtime.run(
        cr#"
import guarded_extension
original = guarded_extension
marker = guarded_extension.marker = object()
"#,
    )?;
    #[cfg(Py_3_12)]
    for (label, config) in [
        ("checked shared GIL", checked_shared()),
        ("own GIL", ffi::_PyInterpreterConfig_INIT),
        // Legacy configs still check extensions on free-threaded CPython.
        #[cfg(not(Py_GIL_DISABLED))]
        (
            "unchecked shared GIL",
            ffi::_PyInterpreterConfig_LEGACY_INIT,
        ),
    ] {
        let sub = runtime.new_interpreter(config)?;
        sub.run(CHECK_REJECTION)
            .map_err(|error| format!("{label}: {error}"))?;
        assert_eq!(INITIALIZATIONS.load(Ordering::Relaxed), 1, "{label}");
    }
    #[cfg(not(Py_3_12))]
    {
        let legacy = runtime.new_legacy_interpreter()?;
        legacy.run(CHECK_REJECTION)?;
    }
    runtime.run(
        cr#"
import guarded_extension
assert guarded_extension is original
assert guarded_extension.marker is marker
"#,
    )?;
    assert_eq!(INITIALIZATIONS.load(Ordering::Relaxed), 1);
    // A failed execution in the owning interpreter must allow a clean retry.
    FAIL_NEXT_IMPORT.store(true, Ordering::Relaxed);
    runtime.run(
        cr#"
import sys
del sys.modules['guarded_extension']
try:
    import guarded_extension
except ValueError as error:
    assert str(error) == 'initializer failed'
else:
    raise AssertionError('the initializer error was lost')
assert 'guarded_extension' not in sys.modules
import guarded_extension
assert guarded_extension is not original
assert original.marker is marker
"#,
    )?;
    assert_eq!(INITIALIZATIONS.load(Ordering::Relaxed), 3);
    runtime.run(
        cr#"
import types
wrapped = guarded_extension.wrap_guarded_module()
factory = types.SimpleNamespace
try:
    del types.SimpleNamespace
    assert guarded_extension.wrap_guarded_module() is wrapped
finally:
    types.SimpleNamespace = factory
"#,
    )?;
    Ok(())
}

#![cfg(all(
    feature = "macros",
    wip_feature_std,
    Py_3_12,
    panic = "unwind",
    not(any(
        Py_3_15,
        Py_LIMITED_API,
        Py_GIL_DISABLED,
        PyPy,
        GraalPy,
        RustPython,
        pyo3_disable_reference_pool
    ))
))]

use pyo3::ffi;
use pyo3::prelude::*;

#[path = "test_utils/subinterpreters.rs"]
mod subinterpreters;

// Only imported in the main interpreter. Dropping its last Rust reference on
// an unattached thread exercises ordinary PyO3's deferred-release contract.
#[pymodule]
mod main_callbacks {
    use super::*;

    #[pyfunction]
    fn defer(value: Py<PyAny>) {
        std::thread::spawn(move || drop(value)).join().unwrap();
    }

    #[pyfunction]
    fn enter() {}
}

#[pymodule(
    // SAFETY: all Python values stay with their owner and the detached
    // closure uses no Python state. No user-defined type is cached.
    unsafe(own_gil)
)]
mod isolated_callbacks {
    use super::*;

    #[pyfunction]
    fn fail_in_rust() {
        panic!("test panic from Rust")
    }

    #[pyfunction]
    fn call(callback: &Bound<'_, PyAny>) -> PyResult<()> {
        callback.call0()?;
        Ok(())
    }

    #[pyfunction]
    fn resume(py: Python<'_>) {
        py.detach(|| ());
    }

    #[pyfunction]
    fn as_integer(value: i32) -> i32 {
        value
    }
}

#[test]
fn callbacks_translate_panics_and_leave_deferred_drops_with_the_owner() -> Result<(), String> {
    pyo3::append_to_inittab!(main_callbacks);
    pyo3::append_to_inittab!(isolated_callbacks);
    let runtime = subinterpreters::Runtime::initialize();
    runtime.run(
        cr#"
import weakref
import main_callbacks
from isolated_callbacks import fail_in_rust
try:
    fail_in_rust()
except BaseException as error:
    assert type(error).__name__ == 'PanicException' and str(error) == 'test panic from Rust'
else:
    raise AssertionError('missing panic exception in main')
class MainValue: pass
value = MainValue()
pending = weakref.ref(value)
main_callbacks.defer(value)
del value
assert pending() is not None, 'expected a reference pending release in main'
"#,
    )?;
    {
        let first = runtime.new_interpreter(ffi::_PyInterpreterConfig_INIT)?;
        first.run(
            cr#"
from isolated_callbacks import as_integer, call, fail_in_rust, resume
try:
    as_integer(object())
except TypeError as error:
    assert "while processing 'value'" in error.__notes__
else:
    raise AssertionError('invalid argument was accepted')
try:
    call(fail_in_rust)
except BaseException as error:
    assert type(error) is BaseException and str(error) == 'test panic from Rust'
else:
    raise AssertionError('missing panic exception in first interpreter')
resume()
"#,
        )?;
    }
    let replacement = runtime.new_interpreter(ffi::_PyInterpreterConfig_INIT)?;
    replacement.run(
        cr#"
from isolated_callbacks import call, fail_in_rust, resume
try:
    call(fail_in_rust)
except BaseException as error:
    assert type(error) is BaseException and str(error) == 'test panic from Rust'
else:
    raise AssertionError('missing panic exception in replacement interpreter')
resume()
"#,
    )?;
    runtime.run(
        cr#"
assert pending() is not None, 'a subinterpreter drained the main release queue'
main_callbacks.enter()
assert pending() is None, 'main callback did not drain its release queue'
"#,
    )
}

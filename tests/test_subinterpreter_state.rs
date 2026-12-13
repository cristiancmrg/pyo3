#![cfg(all(
    feature = "macros",
    Py_3_12,
    not(any(Py_3_15, Py_LIMITED_API, Py_GIL_DISABLED, PyPy, GraalPy, RustPython))
))]

use std::sync::atomic::{AtomicUsize, Ordering};

use pyo3::ffi;
use pyo3::prelude::*;
use pyo3::types::PyCapsule;

#[path = "test_utils/owned_state.rs"]
mod example;
use example::owned_state;

#[path = "test_utils/subinterpreters.rs"]
mod subinterpreters;

#[path = "test_utils/subinterpreter_handoff.rs"]
mod subinterpreter_handoff;

static FREED_VALUES: AtomicUsize = AtomicUsize::new(0);

#[pyfunction]
fn drop_marker(py: Python<'_>) -> PyResult<Bound<'_, PyCapsule>> {
    PyCapsule::new_with_value_and_destructor(py, 1_u8, c"state_checks.marker", |_, _| {
        FREED_VALUES.fetch_add(1, Ordering::Relaxed);
    })
}

#[pyfunction]
fn read_probe_state<'py>(module: &Bound<'py, PyModule>) -> PyResult<Bound<'py, PyAny>> {
    pyo3::pymodule_state!(state_checks, module, || Ok(module
        .py()
        .None()
        .into_bound(module.py())))
}

#[cfg(all(wip_feature_std, panic = "unwind"))]
#[pyfunction(pass_module)]
fn panic_in_factory(module: &Bound<'_, PyModule>) -> PyResult<()> {
    pyo3::pymodule_state!(state_checks, module, || panic!("test factory unwound"))?;
    Ok(())
}

#[pyfunction(pass_module)]
fn wrapped_identity(module: &Bound<'_, PyModule>) -> PyResult<bool> {
    let wrapped = state_checks::_PYO3_DEF.make_module(module.py())?;
    Ok(module.is(wrapped.bind(module.py())))
}

#[pymodule(
    // SAFETY: the destructor touches only an atomic counter. Python arguments
    // and return values stay attached to their owning interpreter.
    unsafe(own_gil)
)]
fn state_checks(module: &Bound<'_, PyModule>) -> PyResult<()> {
    module.add_function(wrap_pyfunction!(drop_marker, module)?)?;
    module.add_function(wrap_pyfunction!(read_probe_state, module)?)?;
    #[cfg(all(wip_feature_std, panic = "unwind"))]
    module.add_function(wrap_pyfunction!(panic_in_factory, module)?)?;
    module.add_function(wrap_pyfunction!(wrapped_identity, module)?)
}

#[test]
fn restarting_one_interpreter_preserves_the_other_modules_state() -> Result<(), String> {
    if std::env::var_os("PYO3_TEST_OWN_GIL_EXTENSION_DIR").is_none() {
        pyo3::append_to_inittab!(owned_state);
    }
    pyo3::append_to_inittab!(state_checks);
    let runtime = subinterpreters::Runtime::initialize();
    let setup = ffi::c_str!(include_str!("test_utils/subinterpreter_state.py"));
    let first = runtime.new_interpreter(ffi::_PyInterpreterConfig_INIT)?;
    let survivor = runtime.new_interpreter(ffi::_PyInterpreterConfig_INIT)?;
    first.run(setup)?;
    first.run(c"remember('first'); original.marker = state_checks.drop_marker()")?;
    survivor.run(setup)?;
    survivor.run(c"remember('survivor')")?;
    let mut retired_id = subinterpreter_handoff::check(&first, &survivor)?;
    first.run(c"check('first')")?;
    survivor.run(c"check('survivor')")?;
    assert_eq!(FREED_VALUES.load(Ordering::Relaxed), 0);
    drop(first);
    assert_eq!(
        FREED_VALUES.load(Ordering::Relaxed),
        1,
        "ending the first interpreter must release its module's value"
    );

    survivor.run(c"check('survivor')")?;
    for _ in 0..2 {
        let replacement = runtime.new_interpreter(ffi::_PyInterpreterConfig_INIT)?;
        replacement.run(setup)?;
        replacement.run(c"remember('replacement'); check('replacement')")?;
        retired_id =
            subinterpreter_handoff::check_after_restart(&replacement, &survivor, retired_id)?;
        replacement.run(c"check_collection(); check('replacement')")?;
        survivor.run(c"check('survivor')")?;
    }
    survivor.run(c"check('survivor')")?;
    runtime.run(c"import sys; assert 'owned_state' not in sys.modules")
}

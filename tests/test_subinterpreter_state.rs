#![cfg(all(
    feature = "macros",
    Py_3_12,
    not(any(Py_3_15, Py_LIMITED_API, Py_GIL_DISABLED, PyPy, GraalPy, RustPython))
))]

use std::ffi::{c_int, c_void};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::{mem, ptr};

use pyo3::exceptions::PyRuntimeError;
use pyo3::ffi;
use pyo3::prelude::*;

#[path = "test_utils/subinterpreters.rs"]
mod subinterpreters;

// CPython zero-initializes this storage separately for each module instance.
// Only this GIL-enabled fixture uses it, with its owning interpreter attached.
#[repr(C)]
struct State {
    value: *mut ffi::PyObject,
    initializing: bool,
}

// Counts destructor calls without keeping any interpreter objects alive.
static FREED_MODULES: AtomicUsize = AtomicUsize::new(0);

#[pyfunction(pass_module)]
fn get_or_init<'py>(
    module: &Bound<'py, PyModule>,
    factory: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    // SAFETY: check the definition before interpreting the module's storage.
    let state = unsafe {
        if ffi::PyModule_GetDef(module.as_ptr()) != &raw mut DEFINITION {
            return Err(PyRuntimeError::new_err("unexpected module definition"));
        }
        ffi::PyModule_GetState(module.as_ptr()).cast::<State>()
    };
    if state.is_null() {
        return Err(PyRuntimeError::new_err("module state is unavailable"));
    }
    // SAFETY: the module argument keeps the allocation alive. Take a new reference
    // before returning a cached object. Keep no Rust borrow across a Python call.
    unsafe {
        if let Some(value) = Bound::from_borrowed_ptr_or_opt(module.py(), (*state).value) {
            return Ok(value);
        }
        if (*state).initializing {
            return Err(PyRuntimeError::new_err("module value is being initialized"));
        }
        (*state).initializing = true;
    }
    let result = factory.call0();
    // SAFETY: we hold the GIL again. A nested call could not publish a value.
    unsafe {
        (*state).initializing = false;
        let value = result?;
        (*state).value = value.clone().into_ptr();
        Ok(value)
    }
}

unsafe extern "C" fn exec(module: *mut ffi::PyObject) -> c_int {
    // SAFETY: CPython supplies the current module with its interpreter attached.
    unsafe {
        pyo3::impl_::trampoline::module_exec(module, |m| {
            m.add_function(wrap_pyfunction!(get_or_init, m)?)
        })
    }
}

unsafe extern "C" fn traverse(
    module: *mut ffi::PyObject,
    visit: ffi::visitproc,
    arg: *mut c_void,
) -> c_int {
    // SAFETY: visit the owned reference only after state and value exist.
    unsafe {
        let state = ffi::PyModule_GetState(module).cast::<State>();
        if state.is_null() || (*state).value.is_null() {
            return 0;
        }
        visit((*state).value, arg)
    }
}

unsafe extern "C" fn clear(module: *mut ffi::PyObject) -> c_int {
    // SAFETY: Py_CLEAR resets the pointer before releasing the reference. Safe
    // on an empty slot and on a second call during module destruction.
    unsafe {
        let state = ffi::PyModule_GetState(module).cast::<State>();
        if !state.is_null() {
            ffi::Py_CLEAR(&raw mut (*state).value);
        }
    }
    0
}

unsafe extern "C" fn free(module: *mut c_void) {
    // SAFETY: CPython invokes m_free with this definition's module.
    unsafe { clear(module.cast()) };
    FREED_MODULES.fetch_add(1, Ordering::Relaxed);
}

// Only this test module declares own-GIL support. Its callbacks use the module
// supplied by CPython. No Python objects are kept in Rust statics or sent to workers.
static mut SLOTS: [ffi::PyModuleDef_Slot; 3] = [
    ffi::PyModuleDef_Slot {
        slot: ffi::Py_mod_exec,
        value: exec as *mut c_void,
    },
    ffi::PyModuleDef_Slot {
        slot: ffi::Py_mod_multiple_interpreters,
        value: ffi::Py_MOD_PER_INTERPRETER_GIL_SUPPORTED,
    },
    ffi::PyModuleDef_Slot {
        slot: 0,
        value: ptr::null_mut(),
    },
];

static mut DEFINITION: ffi::PyModuleDef = ffi::PyModuleDef {
    m_base: ffi::PyModuleDef_HEAD_INIT,
    m_name: c"owned_state".as_ptr(),
    m_doc: ptr::null(),
    m_size: mem::size_of::<State>() as ffi::Py_ssize_t,
    m_methods: ptr::null_mut(),
    m_slots: (&raw mut SLOTS).cast(),
    m_traverse: Some(traverse),
    m_clear: Some(clear),
    m_free: Some(free),
};

unsafe extern "C" fn init() -> *mut ffi::PyObject {
    // SAFETY: the definition and its slots outlive every module in this process.
    unsafe { ffi::PyModuleDef_Init(&raw mut DEFINITION) }
}

#[test]
fn restarting_one_interpreter_preserves_the_other_modules_state() -> Result<(), String> {
    // SAFETY: this is the only test in this executable, before Py_Initialize.
    assert_eq!(
        unsafe { ffi::PyImport_AppendInittab(c"owned_state".as_ptr(), Some(init)) },
        0
    );
    let runtime = subinterpreters::Runtime::initialize();
    let setup = ffi::c_str!(include_str!("test_utils/subinterpreter_state.py"));
    let first = runtime.new_interpreter(ffi::_PyInterpreterConfig_INIT)?;
    let survivor = runtime.new_interpreter(ffi::_PyInterpreterConfig_INIT)?;
    first.run(setup)?;
    first.run(c"remember('first')")?;
    survivor.run(setup)?;
    survivor.run(c"remember('survivor')")?;
    first.run(c"check('first')")?;
    survivor.run(c"check('survivor')")?;
    assert_eq!(FREED_MODULES.load(Ordering::Relaxed), 0);
    drop(first);
    assert_eq!(
        FREED_MODULES.load(Ordering::Relaxed),
        1,
        "ending the first interpreter must free its module"
    );

    survivor.run(c"check('survivor')")?;
    for _ in 0..2 {
        let replacement = runtime.new_interpreter(ffi::_PyInterpreterConfig_INIT)?;
        replacement.run(setup)?;
        replacement.run(c"remember('replacement'); check('replacement')")?;
        replacement.run(c"check_collection(); check('replacement')")?;
        survivor.run(c"check('survivor')")?;
    }
    survivor.run(c"check('survivor')")?;
    runtime.run(c"import sys; assert 'owned_state' not in sys.modules")
}

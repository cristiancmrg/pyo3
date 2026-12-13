use core::ffi::{c_int, c_void};

use crate::exceptions::{PyRuntimeError, PyTypeError};
use crate::impl_::pymodule::ModuleDef;
use crate::types::PyModule;
use crate::{Bound, PyAny, PyResult, ffi};

// CPython allocates and zeroes one of these per instance of an opted-in
// module. All accesses require the owning interpreter's GIL.
#[repr(C)]
pub(crate) struct State {
    value: *mut ffi::PyObject,
    initializing: bool,
    cleared: bool,
}

// The factory can run Python, detach, return an error, or unwind. Clearing
// this flag in Drop leaves a failed attempt retryable on every exit path.
struct Initializing(*mut State);

impl Drop for Initializing {
    fn drop(&mut self) {
        // SAFETY: the module remains alive and the caller holds its GIL again.
        unsafe { (*self.0).initializing = false }
    }
}

impl ModuleDef {
    /// Implementation of [`pymodule_state!`][crate::pymodule_state].
    #[doc(hidden)]
    pub fn get_or_try_init_state<'py>(
        &self,
        module: &Bound<'py, PyModule>,
        factory: impl FnOnce() -> PyResult<Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        if !self.owns_state(module) {
            return Err(PyTypeError::new_err(
                "module state requires an instance of the specified own-GIL module",
            ));
        }
        // SAFETY: the exact definition above supplies the size and layout.
        let state = unsafe { ffi::PyModule_GetState(module.as_ptr()).cast::<State>() };
        if state.is_null() {
            return Err(PyRuntimeError::new_err("module state is unavailable"));
        }
        // SAFETY: the caller owns a module reference. The GIL protects each
        // access. No borrow of native storage survives a call into Python.
        unsafe {
            if (*state).cleared {
                return Err(PyRuntimeError::new_err("module state has been cleared"));
            }
            if let Some(value) = Bound::from_borrowed_ptr_or_opt(module.py(), (*state).value) {
                return Ok(value);
            }
            if (*state).initializing {
                return Err(PyRuntimeError::new_err("module value is being initialized"));
            }
            (*state).initializing = true;
        }
        let _initializing = Initializing(state);
        let value = factory()?;
        // SAFETY: the module is alive and the initialization guard prevented
        // competing calls from publishing a second value while the factory ran.
        unsafe { (*state).value = value.clone().into_ptr() };
        Ok(value)
    }
}

pub(crate) unsafe extern "C" fn traverse(
    module: *mut ffi::PyObject,
    visit: ffi::visitproc,
    arg: *mut c_void,
) -> c_int {
    // SAFETY: CPython calls these slots only for modules with this layout.
    // Traversal can happen before state allocation or after the slot is clear.
    unsafe {
        let state = ffi::PyModule_GetState(module).cast::<State>();
        if state.is_null() || (*state).value.is_null() {
            return 0;
        }
        visit((*state).value, arg)
    }
}

pub(crate) unsafe extern "C" fn clear(module: *mut ffi::PyObject) -> c_int {
    // SAFETY: CPython provides this definition's module. Disable new
    // initializations before releasing the value, which can run Python.
    unsafe {
        let state = ffi::PyModule_GetState(module).cast::<State>();
        if !state.is_null() {
            (*state).cleared = true;
            ffi::Py_CLEAR(&raw mut (*state).value);
        }
    }
    0
}

pub(crate) unsafe extern "C" fn free(module: *mut c_void) {
    // SAFETY: m_free receives the module; clear also handles a repeated call.
    unsafe { clear(module.cast()) };
}

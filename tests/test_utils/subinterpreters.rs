use std::ffi::CStr;

use pyo3::ffi;

/// Owns CPython for one test in a standalone integration-test executable.
/// Register built-in modules before initialization. All states stay on the creating thread.
pub struct Runtime(*mut ffi::PyThreadState);

impl Runtime {
    pub fn initialize() -> Self {
        // SAFETY: This executable initializes CPython once, on this thread.
        unsafe {
            assert_eq!(ffi::Py_IsInitialized(), 0, "CPython already initialized");
            ffi::Py_InitializeEx(0);
            let check = ffi::PyRun_SimpleString(
                c"if not __debug__: raise RuntimeError('unset PYTHONOPTIMIZE to run these tests')"
                    .as_ptr(),
            );
            let runtime = Self(ffi::PyEval_SaveThread());
            assert_eq!(check, 0, "tests require Python assertions");
            runtime
        }
    }

    pub fn run(&self, code: &CStr) -> Result<(), String> {
        run(self.0, code)
    }

    #[cfg(Py_3_12)]
    pub fn new_interpreter(
        &self,
        config: ffi::PyInterpreterConfig,
    ) -> Result<Interpreter<'_>, String> {
        let mut state = std::ptr::null_mut();
        // SAFETY: The saved main state is detached. On success CPython attaches
        // the new state. Leave this thread detached between operations.
        unsafe {
            ffi::PyEval_RestoreThread(self.0);
            let status = ffi::Py_NewInterpreterFromConfig(&mut state, &config);
            if ffi::PyStatus_Exception(status) != 0 {
                if !ffi::compat::PyThreadState_GetUnchecked().is_null() {
                    ffi::PyEval_SaveThread();
                }
                let reason = if status.err_msg.is_null() {
                    "unknown CPython error".into()
                } else {
                    CStr::from_ptr(status.err_msg).to_string_lossy()
                };
                return Err(format!("could not create subinterpreter: {reason}"));
            }
            ffi::PyEval_SaveThread();
        }
        Ok(Interpreter {
            state,
            _runtime: self,
        })
    }

    #[cfg(not(Py_3_12))]
    pub fn new_legacy_interpreter(&self) -> Result<Interpreter<'_>, String> {
        // SAFETY: Before Python 3.12 all interpreters share one GIL, which
        // Py_NewInterpreter leaves held even when creation fails.
        unsafe {
            ffi::PyEval_RestoreThread(self.0);
            let state = ffi::Py_NewInterpreter();
            if state.is_null() {
                ffi::PyThreadState_Swap(self.0);
                ffi::PyEval_SaveThread();
                return Err("could not create subinterpreter".into());
            }
            ffi::PyEval_SaveThread();
            Ok(Interpreter {
                state,
                _runtime: self,
            })
        }
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        // SAFETY: All borrowed subinterpreters have already been destroyed.
        let result = unsafe {
            ffi::PyEval_RestoreThread(self.0);
            ffi::Py_FinalizeEx()
        };
        if !std::thread::panicking() {
            assert_eq!(result, 0, "could not finalize CPython");
        }
    }
}

pub struct Interpreter<'runtime> {
    state: *mut ffi::PyThreadState,
    _runtime: &'runtime Runtime,
}

impl Interpreter<'_> {
    pub fn run(&self, code: &CStr) -> Result<(), String> {
        run(self.state, code)
    }

    #[cfg(Py_3_12)]
    #[allow(dead_code, reason = "used by the module-state test executable")]
    pub fn id(&self) -> i64 {
        with_current(self.state, || {
            // SAFETY: this interpreter is current throughout the call.
            unsafe { ffi::PyInterpreterState_GetID(ffi::PyInterpreterState_Get()) }
        })
    }

    #[cfg(Py_3_12)]
    #[allow(dead_code, reason = "used by the module-state test executable")]
    pub fn call_integer(&self, name: &CStr, value: Option<i64>) -> Result<i64, String> {
        with_current(self.state, || {
            // SAFETY: __main__ is borrowed from the current interpreter. The
            // call creates a new reference. Copy its value and release it here.
            let number = unsafe {
                let main = ffi::PyImport_AddModule(c"__main__".as_ptr());
                let object = if main.is_null() {
                    std::ptr::null_mut()
                } else if let Some(value) = value {
                    ffi::PyObject_CallMethod(main, name.as_ptr(), c"L".as_ptr(), value)
                } else {
                    ffi::PyObject_CallMethod(main, name.as_ptr(), std::ptr::null())
                };
                if object.is_null() {
                    ffi::PyErr_Print();
                    return Err("Python handoff failed; see the traceback".into());
                }
                let result = ffi::PyLong_AsLongLong(object);
                ffi::Py_DECREF(object);
                if !ffi::PyErr_Occurred().is_null() {
                    ffi::PyErr_Print();
                    return Err("handoff reply was not a signed 64-bit integer".into());
                }
                result
            };
            Ok(number)
        })
    }
}

impl Drop for Interpreter<'_> {
    fn drop(&mut self) {
        // SAFETY: End the interpreter with its own thread state attached.
        unsafe {
            ffi::PyEval_RestoreThread(self.state);
            ffi::Py_EndInterpreter(self.state);
            // Older CPython leaves the shared GIL held without a current state.
            #[cfg(not(Py_3_12))]
            {
                ffi::PyThreadState_Swap(self._runtime.0);
                ffi::PyEval_SaveThread();
            }
        }
    }
}

fn run(state: *mut ffi::PyThreadState, code: &CStr) -> Result<(), String> {
    let result = with_current(state, || {
        // SAFETY: code is null-terminated and state is current.
        unsafe { ffi::PyRun_SimpleString(code.as_ptr()) }
    });
    if result == 0 {
        Ok(())
    } else {
        Err("Python code failed; see the traceback".into())
    }
}

fn with_current<T>(state: *mut ffi::PyThreadState, operation: impl FnOnce() -> T) -> T {
    struct Detach;
    impl Drop for Detach {
        fn drop(&mut self) {
            // SAFETY: the owner restored this thread state before the operation.
            unsafe { ffi::PyEval_SaveThread() };
        }
    }
    // SAFETY: each caller owns this detached state on the current OS thread.
    unsafe { ffi::PyEval_RestoreThread(state) };
    let _detach = Detach;
    operation()
}

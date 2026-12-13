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
    // SAFETY: Both callers own this detached state on the current thread.
    // Only a status code leaves the interpreter.
    let result = unsafe {
        ffi::PyEval_RestoreThread(state);
        let result = ffi::PyRun_SimpleString(code.as_ptr());
        ffi::PyEval_SaveThread();
        result
    };
    if result == 0 {
        Ok(())
    } else {
        Err("Python code failed; see the traceback".into())
    }
}

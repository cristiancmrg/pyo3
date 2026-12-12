#![cfg(all(Py_3_12, not(any(Py_3_15, PyPy, GraalPy))))]

use std::ffi::CStr;
use std::ptr;
use std::sync::mpsc::{Sender, channel, sync_channel};
use std::thread;

use pyo3_ffi as ffi;
use sequential::PyInit_sequential;

const INITIALIZE: &CStr = c"
import sequential

if hasattr(sequential, '_queue_fixture'):
    raise AssertionError('a fresh interpreter saw another module instance')

sequential._queue_fixture = object()
module = sequential
marker = sequential._queue_fixture
id_type = sequential.Id
";

const CHECK: &CStr = c"
import sequential

if sequential is not module or sequential._queue_fixture is not marker:
    raise AssertionError('the interpreter lost its module state')

if sequential.Id is not id_type or type(sequential.Id()) is not id_type:
    raise AssertionError('the interpreter lost its native type')
";

struct Runtime(*mut ffi::PyThreadState);

impl Runtime {
    fn initialize() -> Result<Self, String> {
        // This is the only test in this executable. Register the built-in module before
        // initialization, then leave the main thread state detached between operations.
        unsafe {
            if ffi::PyImport_AppendInittab(c"sequential".as_ptr(), Some(PyInit_sequential)) != 0 {
                return Err("could not register the sequential module".into());
            }
            ffi::Py_Initialize();
            Ok(Self(ffi::PyEval_SaveThread()))
        }
    }

    fn new_interpreter(&self) -> Result<Interpreter<'_>, String> {
        let config = ffi::PyInterpreterConfig {
            use_main_obmalloc: 0,
            allow_fork: 0,
            allow_exec: 0,
            allow_threads: 0,
            allow_daemon_threads: 0,
            check_multi_interp_extensions: 1,
            gil: ffi::PyInterpreterConfig_OWN_GIL,
        };
        let mut state = ptr::null_mut();

        // The calling thread owns these states. CPython switches from the main
        // thread state to the new interpreter on success.
        unsafe {
            ffi::PyEval_RestoreThread(self.0);
            let status = ffi::Py_NewInterpreterFromConfig(&mut state, &config);
            if ffi::PyStatus_Exception(status) != 0 {
                if !ffi::compat::PyThreadState_GetUnchecked().is_null() {
                    ffi::PyEval_SaveThread();
                }
                let message = if status.err_msg.is_null() {
                    "unknown CPython error".into()
                } else {
                    CStr::from_ptr(status.err_msg).to_string_lossy()
                };
                return Err(format!(
                    "could not create an own-GIL interpreter: {message}"
                ));
            }
            ffi::PyEval_SaveThread();
        }

        Ok(Interpreter {
            state,
            _runtime: self,
        })
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        // Interpreter guards borrow this runtime and have already been dropped.
        unsafe {
            ffi::PyEval_RestoreThread(self.0);
            ffi::Py_FinalizeEx();
        }
    }
}

struct Interpreter<'runtime> {
    state: *mut ffi::PyThreadState,
    _runtime: &'runtime Runtime,
}

impl Interpreter<'_> {
    fn run(&self, code: &CStr) -> Result<(), String> {
        // These operations run while this interpreter is attached. No Python
        // data is returned in the reply.
        unsafe {
            ffi::PyEval_RestoreThread(self.state);
            let result = if ffi::PyRun_SimpleString(code.as_ptr()) == 0 {
                check_type_owner()
            } else {
                Err("Python assertion failed; see the traceback".into())
            };
            ffi::PyEval_SaveThread();
            result
        }
    }
}

// The Python snippet has already imported the module. Compare the module
// bound to the native type with the module in the current interpreter.
unsafe fn check_type_owner() -> Result<(), String> {
    let module = unsafe { ffi::PyImport_AddModule(c"sequential".as_ptr()) };
    if module.is_null() {
        unsafe { ffi::PyErr_Print() };
        return Err("could not find the sequential module".into());
    }
    let id_type = unsafe { ffi::PyObject_GetAttrString(module, c"Id".as_ptr()) };
    if id_type.is_null() {
        unsafe { ffi::PyErr_Print() };
        return Err("could not find the native Id type".into());
    }
    let owns_type = unsafe {
        let owns_type =
            ffi::PyType_Check(id_type) != 0 && ffi::PyType_GetModule(id_type.cast()) == module;
        ffi::Py_DECREF(id_type);
        if !ffi::PyErr_Occurred().is_null() {
            ffi::PyErr_Print();
        }
        owns_type
    };
    if owns_type {
        Ok(())
    } else {
        Err("the native Id type belongs to another module or has no module".into())
    }
}

impl Drop for Interpreter<'_> {
    fn drop(&mut self) {
        // The interpreter's only thread state must be current at shutdown.
        unsafe {
            ffi::PyEval_RestoreThread(self.state);
            ffi::Py_EndInterpreter(self.state);
        }
    }
}

enum Operation {
    Run(&'static CStr),
    Restart,
}

struct Request {
    interpreter: usize,
    operation: Operation,
    reply: Sender<Result<(), String>>,
}

#[test]
fn queued_tasks_keep_module_state_through_interpreter_restart() -> Result<(), String> {
    let runtime = Runtime::initialize()?;
    let mut interpreters = [
        Some(runtime.new_interpreter()?),
        Some(runtime.new_interpreter()?),
    ];

    // The producer queues jobs and gets one reply per job. Python thread states
    // and objects stay on the thread that owns the interpreters.
    let (submit, jobs) = sync_channel::<Request>(2);
    thread::scope(|scope| {
        let producer = scope.spawn(move || {
            let checks = [
                (
                    0,
                    Operation::Run(INITIALIZE),
                    "initialize first interpreter",
                ),
                (
                    1,
                    Operation::Run(INITIALIZE),
                    "initialize second interpreter",
                ),
                (0, Operation::Run(CHECK), "revisit first module"),
                (0, Operation::Restart, "restart first interpreter"),
                (1, Operation::Run(CHECK), "revisit surviving module"),
                (
                    0,
                    Operation::Run(INITIALIZE),
                    "initialize fresh module after restart",
                ),
                (0, Operation::Run(CHECK), "revisit fresh module"),
                (
                    1,
                    Operation::Run(CHECK),
                    "verify the second module still works",
                ),
            ];
            let mut replies = Vec::with_capacity(checks.len());
            for (interpreter, operation, label) in checks {
                let (reply, result) = channel();
                submit
                    .send(Request {
                        interpreter,
                        operation,
                        reply,
                    })
                    .map_err(|_| format!("{label}: worker closed the queue"))?;
                replies.push((label, result));
            }

            for (label, result) in replies {
                result
                    .recv()
                    .map_err(|_| format!("{label}: worker dropped the reply"))?
                    .map_err(|error| format!("{label}: {error}"))?;
            }
            Ok(())
        });

        for request in jobs {
            let slot = &mut interpreters[request.interpreter];
            let result = match request.operation {
                Operation::Run(code) => slot
                    .as_ref()
                    .ok_or_else(|| "interpreter is not running".to_owned())
                    .and_then(|interpreter| interpreter.run(code)),
                Operation::Restart => {
                    drop(slot.take());
                    runtime
                        .new_interpreter()
                        .map(|interpreter| *slot = Some(interpreter))
                }
            };
            let _ = request.reply.send(result);
        }

        producer.join().expect("request producer panicked")
    })
}

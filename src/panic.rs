//! Helper to convert Rust panics to Python exceptions.
use crate::exceptions::PyBaseException;
use crate::platform::prelude::*;
use crate::{PyErr, Python};
use core::any::Any;

pyo3_exception!(
    "
The exception raised when Rust code called from Python panics.

Like SystemExit, this exception is derived from BaseException so that
it will typically propagate all the way through the stack and cause the
Python interpreter to exit.

In an audited own-GIL subinterpreter, a caught Rust panic raises Python's
built-in BaseException with the panic message.
",
    PanicException,
    PyBaseException
);

impl PanicException {
    /// Translates a caught Rust panic into an exception in the active interpreter.
    ///
    /// Attempts to format the error in the same way panic does.
    #[cold]
    pub(crate) fn from_panic_payload(
        py: Python<'_>,
        payload: Box<dyn Any + Send + 'static>,
    ) -> PyErr {
        let message = if let Some(string) = payload.downcast_ref::<String>() {
            string.clone()
        } else if let Some(s) = payload.downcast_ref::<&str>() {
            s.to_string()
        } else {
            "panic from Rust code".to_string()
        };
        if crate::internal::state::in_subinterpreter(py) {
            PyBaseException::new_err(message)
        } else {
            Self::new_err(message)
        }
    }
}

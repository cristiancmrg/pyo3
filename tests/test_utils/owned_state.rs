//! Source of the own-GIL example library and its built-in registration test.
use pyo3::prelude::*;
use std::sync::atomic::{AtomicI32, Ordering};

// A Rust number may be shared by every module instance of this loaded library.
// No Python objects or other data depend on its ordering.
static SHARED_COUNTER: AtomicI32 = AtomicI32::new(0);

#[pymodule(
    // SAFETY: callbacks use bound references under the owning interpreter's
    // GIL. Only an atomic Rust integer is shared between interpreters.
    unsafe(own_gil)
)]
pub mod owned_state {
    use pyo3::prelude::*;

    /// Add a delta to the shared Rust counter and return its previous value.
    #[pyfunction]
    fn shared_counter(delta: i32) -> i32 {
        super::SHARED_COUNTER.fetch_add(delta, super::Ordering::Relaxed)
    }

    #[pymodule_init]
    fn init(module: &Bound<'_, PyModule>) -> PyResult<()> {
        let state_type = module.py().import("types")?.getattr("SimpleNamespace")?;
        module.add("State", state_type)
    }

    /// Return this module's value, creating it on the first successful call.
    #[pyfunction(pass_module, signature = (factory=None))]
    fn get_or_init<'py>(
        module: &Bound<'py, PyModule>,
        factory: Option<&Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        pyo3::pymodule_state!(super::owned_state, module, || match factory {
            Some(make) => make.call0(),
            None => module.getattr("State")?.call0(),
        })
    }
}

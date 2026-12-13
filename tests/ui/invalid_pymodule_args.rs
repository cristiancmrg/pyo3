use pyo3::prelude::*;

#[pymodule(some_arg)]
//~^ ERROR: expected one of: `name`, `crate`, `module`, `submodule`, `gil_used`, `unsafe`
fn module(m: &Bound<'_, PyModule>) -> PyResult<()> {
    Ok(())
}

#[pyo3::pymodule(gil_used = false, gil_used = true, name = "foo", name = "bar")]
//~^ ERROR: `name` may only be specified once
//~| ERROR: `gil_used` may only be specified once
fn module_fn_multiple_errors(m: &Bound<'_, PyModule>) -> PyResult<()> {
    Ok(())
}

#[pyo3::pymodule(gil_used = false, gil_used = true, name = "foo", name = "bar")]
//~^ ERROR: `name` may only be specified once
//~| ERROR: `gil_used` may only be specified once
mod pyo3_module_multiple_errors {}

#[pymodule(own_gil)]
//~^ ERROR: own-GIL support requires an audit; use unsafe(own_gil)
mod missing_audit {}

#[pymodule(unsafe(own_gil), unsafe(own_gil))]
//~^ ERROR: `own_gil` may only be specified once
mod duplicate_audit {}

#[pymodule(submodule, unsafe(own_gil))]
//~^ ERROR: own-GIL modules need their own Python import hook
mod missing_import_hook {}

#[pymodule(unsafe(own_gil))]
mod inline_types {
    use pyo3::prelude::*;

    #[pyclass]
    struct SharedType;
    //~^ ERROR: an own-GIL module cannot export a #[pyclass] type

    #[pyclass]
    enum SharedEnum { Value }
    //~^ ERROR: an own-GIL module cannot export a #[pyclass] type
}

#[pymodule(unsafe(own_gil))]
mod nesting {
    use pyo3::prelude::*;

    #[pymodule]
    mod child {}
    //~^ ERROR: an own-GIL module must import separately registered extensions
}

fn main() {}
